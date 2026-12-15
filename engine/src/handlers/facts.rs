use crate::config::cache_dir;
use anyhow::{Context, Result, anyhow, bail};
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tantivy::collector::TopDocs;
use tantivy::query::{QueryParser, TermQuery};
use tantivy::schema::{FAST, Field, INDEXED, IndexRecordOption, STORED, STRING, Schema, TEXT, Value};
use tantivy::{Index, IndexReader, ReloadPolicy, TantivyDocument, Term, doc};

pub const ASPECTS: [&str; 16] = [
    "who", "what", "capital", "population", "born", "died", "built", "founded", "location", "height", "area", "author",
    "language", "currency", "leader", "date",
];
const MAX_TOPIC_WORDS: usize = 7;
const MAX_ANSWER: usize = 320;
const REST_TTL: u64 = 30 * 24 * 3600;
const DEFAULT_URL: &str = "https://huggingface.co/datasets/bohdan-mesh/oh-facts/resolve/main/leads.jsonl.zst";

static CANON: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^fact\((.{1,80}); ([a-z]+)\)$").unwrap());

static RULES: LazyLock<Vec<(Regex, &'static str)>> = LazyLock::new(|| {
    let what = r"(?:what is |what's |whats |what are |tell me )?(?:the )?";
    [
        (format!(r"^{what}capital(?: city)? of (.+)$"), "capital"),
        (r"^(.+?)(?:'s|s')? capital(?: city)?$".into(), "capital"),
        (format!(r"^{what}population of (.+)$"), "population"),
        (r"^how many people (?:live|are there|are) in (.+)$".into(), "population"),
        (r"^(.+?)(?:'s)? population$".into(), "population"),
        (r"^(?:when|where) (?:was|were|is) (.+?) born$".into(), "born"),
        (r"^when did (.+?) (?:die|pass away)$".into(), "died"),
        (r"^(?:when|how) did (.+?) die$".into(), "died"),
        (r"^when (?:was|were) (?:the )?(.+?) (?:built|constructed|completed|erected)$".into(), "built"),
        (r"^when (?:was|were|did) (?:the )?(.+?) (?:founded|established|formed|start|started|created)$".into(), "founded"),
        (r"^who (?:founded|started|created) (.+)$".into(), "founded"),
        (r"^how (?:tall|high|big) is (?:the )?(.+)$".into(), "height"),
        (r"^where (?:is|are) (?:the )?(.+?)(?: located)?$".into(), "location"),
        (r"^who (?:wrote|is the author of|was the author of|authored) (.+)$".into(), "author"),
        (r"^what languages? (?:is |are )?(?:spoken|do (?:they|people) speak) in (.+)$".into(), "language"),
        (format!(r"^{what}currency (?:of|in) (.+)$"), "currency"),
        (r"^(.+?)(?:'s)? currency$".into(), "currency"),
        (r"^what currency (?:does|do|is used in) (.+?)(?: use| have)?$".into(), "currency"),
        (r"^when did (?:the )?(.+?) (?:fall|end|begin|happen|occur|take place|collapse|sink)$".into(), "date"),
        (
            r"^who (?:is|was|'s) (?:the )?(?:current )?(?:president|prime minister|pm|king|queen|ceo|leader|chancellor|head|ruler|monarch|mayor) of (.+)$"
                .into(),
            "leader",
        ),
        (r"^when (?:was|did|is|were) (?:the )?(.+?)(?: happen| take place| held)?$".into(), "date"),
        (r"^(?:who is|who was|who were|who are|who's|whos) (.+)$".into(), "who"),
        (r"^(?:what is|what was|what are|what were|what's|whats|define|definition of|meaning of) (?:a |an |the )?(.+)$".into(), "what"),
        (r"^(?:tell me about|info on|information about|wiki|wikipedia) (?:the )?(.+)$".into(), "what"),
    ]
    .into_iter()
    .map(|(p, a)| (Regex::new(&p).unwrap(), a))
    .collect()
});

const LEAD_IN: [&str; 14] = [
    "bro ", "yo ", "hey ", "hi ", "ok ", "okay ", "quick ", "quick: ", "pls ", "please ", "so ", "do you know ",
    "can you tell me ", "tell me ",
];
const TRAIL: [&str; 8] = [" pls", " please", " bro", " thx", " thanks", " again", " exactly", " now"];

fn clean(text: &str) -> String {
    let mut t = text.to_lowercase().replace(['’', '`'], "'");
    t = t.trim().trim_end_matches(['?', '!', '.', ' ']).trim().to_string();
    loop {
        let before = t.clone();
        for p in LEAD_IN {
            if let Some(r) = t.strip_prefix(p) {
                t = r.trim().to_string();
            }
        }
        for s in TRAIL {
            if let Some(r) = t.strip_suffix(s) {
                t = r.trim().to_string();
            }
        }
        t = t.trim_end_matches(['?', '!', '.', ',', ' ']).to_string();
        if t == before {
            return t.split_whitespace().collect::<Vec<_>>().join(" ");
        }
    }
}

fn good_topic(t: &str) -> bool {
    let n = t.split_whitespace().count();
    (1..=MAX_TOPIC_WORDS).contains(&n)
        && t.chars().any(|c| c.is_alphabetic())
        && !t.chars().any(|c| matches!(c, ';' | '(' | ')' | '+' | '*' | '/' | '=' | '^'))
        && !matches!(t, "it" | "this" | "that" | "time" | "the time" | "today" | "my" | "you" | "your name" | "up" | "new")
        && !t.starts_with("my ")
        && !t.starts_with("your ")
        && !t.starts_with("the weather")
        && !t.contains("weather")
}

pub fn fast_path(text: &str) -> Option<String> {
    let t = clean(text);
    for (re, aspect) in RULES.iter() {
        if let Some(c) = re.captures(&t) {
            let topic = c.get(1)?.as_str().trim().trim_start_matches("the ").trim();
            if good_topic(topic) {
                return Some(format!("fact({topic}; {aspect})"));
            }
            return None;
        }
    }
    None
}

pub fn parse(output: &str) -> Result<(String, String)> {
    let c = CANON
        .captures(output.trim())
        .ok_or_else(|| anyhow!("expected fact(topic; aspect), got {output:?}"))?;
    let topic = c[1].trim().to_string();
    let aspect = c[2].to_string();
    if topic.is_empty() || !ASPECTS.contains(&aspect.as_str()) {
        bail!("expected fact(topic; aspect), got {output:?}");
    }
    Ok((topic, aspect))
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Lead {
    pub title: String,
    pub lead: String,
    #[serde(default)]
    pub rank: u64,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub data: BTreeMap<String, String>,
}

pub fn fold(s: &str) -> String {
    s.to_lowercase()
        .replace(['’', '`'], "'")
        .chars()
        .map(|c| match c {
            'á' | 'à' | 'â' | 'ä' | 'ã' | 'å' | 'ā' => 'a',
            'é' | 'è' | 'ê' | 'ë' | 'ē' => 'e',
            'í' | 'ì' | 'î' | 'ï' => 'i',
            'ó' | 'ò' | 'ô' | 'ö' | 'õ' | 'ø' | 'ō' => 'o',
            'ú' | 'ù' | 'û' | 'ü' | 'ū' => 'u',
            'ñ' => 'n',
            'ç' => 'c',
            'ş' | 'š' => 's',
            'ž' => 'z',
            'č' | 'ć' => 'c',
            'ł' => 'l',
            '–' | '—' | '_' => ' ',
            c => c,
        })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn words(s: &str) -> Vec<String> {
    fold(s)
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty() && !matches!(*w, "the" | "of" | "a" | "an" | "and" | "in" | "s"))
        .map(String::from)
        .collect()
}

fn keys(title: &str) -> Vec<String> {
    let full = fold(title);
    let mut out = vec![full.clone()];
    if let Some(i) = full.find(" (")
        && full.ends_with(')')
    {
        out.push(full[..i].to_string());
    }
    if let Some(r) = full.strip_prefix("the ") {
        out.push(r.to_string());
    }
    out.dedup();
    out
}

struct Fields {
    title: Field,
    key: Field,
    lead: Field,
    rank: Field,
    data: Field,
}

fn schema() -> (Schema, Fields) {
    let mut b = Schema::builder();
    let title = b.add_text_field("title", TEXT | STORED);
    let key = b.add_text_field("key", STRING);
    let lead = b.add_text_field("lead", STORED);
    let rank = b.add_u64_field("rank", INDEXED | STORED | FAST);
    let data = b.add_text_field("data", STORED);
    (b.build(), Fields { title, key, lead, rank, data })
}

pub struct Store {
    index: Index,
    reader: IndexReader,
    f: Fields,
}

impl Store {
    pub fn build(dir: &Path, leads: impl Iterator<Item = Lead>) -> Result<(Self, usize)> {
        let (schema, f) = schema();
        if dir.exists() {
            std::fs::remove_dir_all(dir)?;
        }
        std::fs::create_dir_all(dir)?;
        let index = Index::create_in_dir(dir, schema)?;
        let mut w = index.writer_with_num_threads::<TantivyDocument>(2, 120_000_000)?;
        let mut n = 0;
        for l in leads {
            let data = if l.data.is_empty() { String::new() } else { serde_json::to_string(&l.data)? };
            let mut d = doc!(f.title => l.title.clone(), f.lead => l.lead, f.rank => l.rank, f.data => data);
            for k in keys(&l.title) {
                d.add_text(f.key, k);
            }
            w.add_document(d)?;
            n += 1;
        }
        w.commit()?;
        w.wait_merging_threads()?;
        Ok((Self::open_index(index, f)?, n))
    }

    pub fn open(dir: &Path) -> Result<Self> {
        let (_, f) = schema();
        Self::open_index(Index::open_in_dir(dir)?, f)
    }

    fn open_index(index: Index, f: Fields) -> Result<Self> {
        let reader = index.reader_builder().reload_policy(ReloadPolicy::Manual).try_into()?;
        Ok(Self { index, reader, f })
    }

    fn lead_at(&self, s: &tantivy::Searcher, a: tantivy::DocAddress) -> Result<Lead> {
        let d: TantivyDocument = s.doc(a)?;
        let text = |fld| d.get_first(fld).and_then(|v| v.as_str()).unwrap_or("").to_string();
        let rank = d.get_first(self.f.rank).and_then(|v| v.as_u64()).unwrap_or(u64::MAX);
        let data = serde_json::from_str(&text(self.f.data)).unwrap_or_default();
        Ok(Lead { title: text(self.f.title), lead: text(self.f.lead), rank, data })
    }

    pub fn find(&self, topic: &str) -> Result<Option<Lead>> {
        let s = self.reader.searcher();
        let t = fold(topic);
        let mut tries = vec![t.clone()];
        if let Some(r) = t.strip_prefix("the ") {
            tries.push(r.to_string());
        }
        for k in &tries {
            let q = TermQuery::new(Term::from_field_text(self.f.key, k), IndexRecordOption::Basic);
            let hits = s.search(&q, &TopDocs::with_limit(20).order_by_score())?;
            let best = hits
                .into_iter()
                .map(|(_, a)| self.lead_at(&s, a))
                .collect::<Result<Vec<_>>>()?
                .into_iter()
                .min_by_key(|l| l.rank);
            if best.is_some() {
                return Ok(best);
            }
        }
        let want: Vec<String> = words(topic);
        if want.is_empty() {
            return Ok(None);
        }
        let mut qp = QueryParser::for_index(&self.index, vec![self.f.title]);
        qp.set_conjunction_by_default();
        let q = qp.parse_query_lenient(&want.join(" ")).0;
        let hits = s.search(&q, &TopDocs::with_limit(50).order_by_score())?;
        let mut cands = Vec::new();
        for (_, a) in hits {
            let l = self.lead_at(&s, a)?;
            let tw: HashSet<String> = words(&l.title).into_iter().collect();
            let extra = tw.iter().filter(|w| !want.contains(w)).count();
            if want.iter().all(|w| tw.contains(w)) && extra <= 1 {
                cands.push(l);
            }
        }
        Ok(cands.into_iter().min_by_key(|l| l.rank))
    }
}

pub fn dir() -> PathBuf {
    cache_dir().join("facts")
}

fn index_dir() -> PathBuf {
    dir().join("index")
}

fn ready_mark() -> PathBuf {
    index_dir().join("ready")
}

pub fn source_path() -> PathBuf {
    dir().join("leads.jsonl.zst")
}

const INDEX_VERSION: &str = "v2";

fn mark() -> Option<u64> {
    let src = std::fs::read_to_string(ready_mark()).ok()?;
    let (v, n) = src.trim().split_once(' ')?;
    (v == INDEX_VERSION).then(|| n.parse().ok()).flatten()
}

pub fn ready() -> bool {
    mark().is_some()
}

static STORE: Mutex<Option<(SystemTime, std::sync::Arc<Store>)>> = Mutex::new(None);
static PREPARING: AtomicBool = AtomicBool::new(false);

fn mark_time() -> Option<SystemTime> {
    std::fs::metadata(ready_mark()).and_then(|m| m.modified()).ok()
}

fn store() -> Option<std::sync::Arc<Store>> {
    if !ready() {
        return None;
    }
    let at = mark_time()?;
    let mut g = STORE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((t, s)) = g.as_ref()
        && *t == at
    {
        return Some(s.clone());
    }
    match Store::open(&index_dir()) {
        Ok(s) => {
            let s = std::sync::Arc::new(s);
            *g = Some((at, s.clone()));
            Some(s)
        }
        Err(e) => {
            eprintln!("oh: facts index unreadable: {e:#}");
            None
        }
    }
}

pub fn status() -> Option<(u64, u64)> {
    let n = mark()?;
    let size = std::fs::read_dir(index_dir()).ok()?.filter_map(|e| e.ok()?.metadata().ok()).map(|m| m.len()).sum();
    Some((n, size))
}

pub fn read_leads(path: &Path) -> Result<Box<dyn Iterator<Item = Lead>>> {
    let f = std::fs::File::open(path).with_context(|| format!("open {}", path.display()))?;
    let r: Box<dyn Read> = if path.extension().is_some_and(|e| e == "zst") {
        Box::new(zstd::stream::read::Decoder::new(f)?)
    } else {
        Box::new(f)
    };
    Ok(Box::new(
        BufReader::new(r).lines().map_while(|l| l.ok()).filter_map(|l| serde_json::from_str::<Lead>(&l).ok()),
    ))
}

pub fn build_from(path: &Path) -> Result<usize> {
    let src = source_path();
    std::fs::create_dir_all(dir())?;
    if path != src {
        let ctx = || format!("copy {} to {}", path.display(), src.display());
        if path.extension().is_some_and(|e| e == "zst") {
            std::fs::copy(path, &src).with_context(ctx)?;
        } else {
            let input = std::fs::File::open(path).with_context(ctx)?;
            let out = std::fs::File::create(&src).with_context(ctx)?;
            zstd::stream::copy_encode(input, out, 9).with_context(ctx)?;
        }
    }
    let tmp = dir().join("index.tmp");
    let (_, n) = Store::build(&tmp, read_leads(&src)?)?;
    if n == 0 {
        bail!("no articles in {}", path.display());
    }
    std::fs::write(tmp.join("ready"), format!("{INDEX_VERSION} {n}\n"))?;
    let _ = std::fs::remove_dir_all(index_dir());
    std::fs::rename(&tmp, index_dir())?;
    Ok(n)
}

fn data_url() -> String {
    std::env::var("OH_FACTS_URL").unwrap_or_else(|_| DEFAULT_URL.into())
}

fn download() -> Result<()> {
    let url = data_url();
    if let Some(p) = url.strip_prefix("file://") {
        build_from(Path::new(p))?;
        return Ok(());
    }
    eprintln!("oh: downloading Wikipedia leads for facts from {url}");
    let resp = ureq::get(&url)
        .header("User-Agent", user_agent())
        .config()
        .timeout_global(Some(Duration::from_secs(600)))
        .build()
        .call()
        .with_context(|| format!("download {url}"))?;
    std::fs::create_dir_all(dir())?;
    let part = dir().join("leads.jsonl.zst.part");
    let mut out = std::fs::File::create(&part)?;
    std::io::copy(&mut resp.into_body().into_reader(), &mut out).with_context(|| format!("download {url}"))?;
    std::fs::rename(&part, source_path())?;
    build_from(&source_path())?;
    Ok(())
}

pub fn prepare() -> Result<()> {
    if ready() || PREPARING.swap(true, Ordering::SeqCst) {
        return Ok(());
    }
    let r = if source_path().exists() { build_from(&source_path()).map(|_| ()) } else { download() };
    PREPARING.store(false, Ordering::SeqCst);
    r
}

pub fn prefetch() {
    if let Err(e) = prepare() {
        eprintln!("oh: facts data not ready: {e:#}");
    }
}

fn prepare_in_background() {
    if !ready() && !PREPARING.load(Ordering::SeqCst) {
        std::thread::spawn(prefetch);
    }
}

fn user_agent() -> String {
    format!("oh/{} (https://github.com/Bohdan-Meshcheriakov/oh)", env!("CARGO_PKG_VERSION"))
}

fn rest_enabled() -> bool {
    std::env::var("OH_FACTS_REST").map(|v| v != "0").unwrap_or(true)
}

fn api_url() -> String {
    std::env::var("OH_WIKI_API").unwrap_or_else(|_| "https://en.wikipedia.org/w/api.php".into())
}

fn now_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

#[derive(Serialize, Deserialize)]
struct Cached {
    at: u64,
    lead: Option<Lead>,
}

fn rest_cache(topic: &str) -> PathBuf {
    let key: String = fold(topic).chars().map(|c| if c.is_alphanumeric() { c } else { '_' }).take(80).collect();
    dir().join("rest").join(format!("{key}.json"))
}

fn rest(topic: &str) -> Result<Option<Lead>> {
    let path = rest_cache(topic);
    if let Ok(src) = std::fs::read_to_string(&path)
        && let Ok(c) = serde_json::from_str::<Cached>(&src)
        && now_secs().saturating_sub(c.at) < REST_TTL
    {
        return Ok(c.lead);
    }
    let resp = ureq::get(&api_url())
        .query_pairs([
            ("action", "query"),
            ("format", "json"),
            ("formatversion", "2"),
            ("generator", "search"),
            ("gsrsearch", topic),
            ("gsrlimit", "1"),
            ("gsrnamespace", "0"),
            ("prop", "extracts"),
            ("exintro", "1"),
            ("explaintext", "1"),
            ("redirects", "1"),
        ])
        .header("User-Agent", user_agent())
        .config()
        .timeout_global(Some(Duration::from_secs(3)))
        .build()
        .call()
        .context("Wikipedia lookup failed")?;
    let body = resp.into_body().read_to_string().context("Wikipedia answer unreadable")?;
    let v: serde_json::Value = serde_json::from_str(&body).context("Wikipedia answer unreadable")?;
    let lead = v["query"]["pages"].as_array().and_then(|p| p.first()).and_then(|p| {
        let title = p["title"].as_str()?.to_string();
        let lead = p["extract"].as_str()?.trim().to_string();
        (lead.len() > 20 && !lead[..lead.len().min(300)].contains("may refer to")).then_some(Lead { title, lead, ..Default::default() })
    });
    let lead = lead.map(|mut l| {
        match wikidata(&l.title) {
            Ok(d) => l.data = d,
            Err(e) => eprintln!("oh: wikidata for {}: {e:#}", l.title),
        }
        l
    });
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
        let _ = std::fs::write(&path, serde_json::to_string(&Cached { at: now_secs(), lead: lead.clone() })?);
    }
    Ok(lead)
}

const PROPS: [(&str, &str); 22] = [
    ("P36", "capital"), ("P38", "currency"), ("P35", "head_of_state"), ("P6", "head_of_government"), ("P169", "ceo"),
    ("P1082", "population"), ("P37", "language"), ("P569", "born"), ("P19", "birthplace"), ("P570", "died"),
    ("P20", "deathplace"), ("P571", "inception"), ("P112", "founders"), ("P50", "author"), ("P57", "director"),
    ("P577", "published"), ("P585", "date"), ("P580", "start"), ("P582", "end"), ("P131", "admin"), ("P17", "country"),
    ("P1619", "opened"),
];
const MONTH_NAMES: [&str; 12] = [
    "January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December",
];

pub fn wd_date(v: &str) -> Option<String> {
    let v = v.trim_start_matches('+');
    let (bc, v) = match v.strip_prefix('-') {
        Some(r) => (" BC", r),
        None => ("", v),
    };
    let mut it = v.splitn(3, '-');
    let y: i64 = it.next()?.parse().ok()?;
    let m: usize = it.next()?.parse().ok()?;
    let d: u32 = it.next()?.get(..2)?.parse().ok()?;
    if m == 1 && d == 1 {
        return Some(format!("{y}{bc}"));
    }
    Some(format!("{d} {} {y}{bc}", MONTH_NAMES.get(m.checked_sub(1)?)?))
}

fn wd_value(b: &serde_json::Value) -> Option<String> {
    let v = &b["val"];
    let dt = v["datatype"].as_str().unwrap_or("");
    let raw = v["value"].as_str()?;
    if dt.ends_with("#dateTime") {
        return wd_date(raw);
    }
    if dt.ends_with("#decimal") || dt.ends_with("#integer") {
        let n: f64 = raw.parse().ok()?;
        return Some(thousands(n as i64));
    }
    let label = b["valLabel"]["value"].as_str().unwrap_or("");
    if v["type"] == "uri" {
        let is_id = label.strip_prefix('Q').is_some_and(|r| !r.is_empty() && r.chars().all(|c| c.is_ascii_digit()));
        return (!label.is_empty() && !is_id).then(|| label.to_string());
    }
    Some(if label.is_empty() { raw.to_string() } else { label.to_string() })
}

fn thousands(n: i64) -> String {
    let s = n.unsigned_abs().to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    if n < 0 { format!("-{out}") } else { out }
}

fn sparql_url() -> String {
    std::env::var("OH_WIKIDATA_SPARQL").unwrap_or_else(|_| "https://query.wikidata.org/sparql".into())
}

fn wikidata(title: &str) -> Result<BTreeMap<String, String>> {
    let esc = title.replace('\\', "\\\\").replace('"', "\\\"");
    let props: Vec<String> = PROPS.iter().map(|(p, _)| format!("wdt:{p}")).collect();
    let q = format!(
        "SELECT ?p ?val ?valLabel WHERE {{ ?a schema:about ?item; schema:isPartOf <https://en.wikipedia.org/>; schema:name \"{esc}\"@en . VALUES ?p {{ {} }} ?item ?p ?val . SERVICE wikibase:label {{ bd:serviceParam wikibase:language \"en\". }} }}",
        props.join(" ")
    );
    let resp = ureq::get(&sparql_url())
        .query("query", &q)
        .header("User-Agent", user_agent())
        .header("Accept", "application/sparql-results+json")
        .config()
        .timeout_global(Some(Duration::from_millis(2500)))
        .build()
        .call()
        .context("Wikidata lookup failed")?;
    let body = resp.into_body().read_to_string()?;
    let v: serde_json::Value = serde_json::from_str(&body)?;
    let mut out: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for b in v["results"]["bindings"].as_array().into_iter().flatten() {
        let pid = b["p"]["value"].as_str().unwrap_or("").rsplit('/').next().unwrap_or("");
        let Some((_, key)) = PROPS.iter().find(|(p, _)| *p == pid) else { continue };
        if let Some(val) = wd_value(b) {
            let e = out.entry(key.to_string()).or_default();
            if !e.contains(&val) && e.len() < 3 {
                e.push(val);
            }
        }
    }
    Ok(out
        .into_iter()
        .map(|(k, v)| if k == "population" { (k, v[0].clone()) } else { (k, v.join("; ")) })
        .collect())
}

static SENT_END: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"[.!?]["')\]]?\s+|\n+"#).unwrap());
static EMPTY_PARENS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\(\s*[;,]?\s*\)|\(\s*[;,]\s*").unwrap());
static SPACES: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\s{2,}|\s+([,.;])").unwrap());
static YEAR: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\b1[0-9]{3}\b|\b20[0-9]{2}\b|\bBC\b").unwrap());

const STARTERS: [&str; 16] =
    ["It", "Its", "The", "He", "She", "They", "In", "This", "These", "His", "Her", "Their", "As", "After", "A", "An"];

fn abbrev(before: &str) -> bool {
    let w = before.rsplit(|c: char| c.is_whitespace() || c == '(').next().unwrap_or("");
    let w = w.trim_end_matches('.');
    (w.chars().count() == 1 && w.chars().all(|c| c.is_uppercase()))
        || w.contains('.')
        || matches!(
            w,
            "St" | "Mr" | "Mrs" | "Ms" | "Dr" | "Jr" | "Sr" | "Inc" | "Ltd" | "Co" | "No" | "vs" | "Mt" | "Gen" | "Lt" | "Col"
                | "Capt" | "Prof" | "c" | "ca" | "approx" | "e.g" | "i.e" | "etc" | "Corp" | "Bros" | "Ft" | "Rev"
        )
}

pub fn sentences(text: &str) -> Vec<String> {
    let text = EMPTY_PARENS.replace_all(text, |c: &regex::Captures| if c[0].ends_with(')') { "" } else { "(" });
    let mut out = Vec::new();
    let mut start = 0;
    for m in SENT_END.find_iter(&text) {
        let piece = &text[start..m.start() + 1];
        let next = text[m.end()..].chars().next();
        let newline = m.as_str().contains('\n');
        let starter = text[m.end()..].split_whitespace().next().is_some_and(|w| STARTERS.contains(&w));
        let dotted = text[start..m.start()].rsplit(char::is_whitespace).next().is_some_and(|w| w.len() > 2 && w.contains('.'));
        let held = abbrev(&text[start..m.start()]) && !(dotted && starter);
        if !newline && (held || next.is_some_and(|c| c.is_lowercase())) {
            continue;
        }
        let s = if m.as_str().starts_with('\n') { text[start..m.start()].trim() } else { piece.trim() };
        if !s.is_empty() {
            out.push(s.to_string());
        }
        start = m.end();
    }
    let rest = text[start..].trim();
    if !rest.is_empty() {
        out.push(rest.to_string());
    }
    out.into_iter().map(|s| SPACES.replace_all(&s, |c: &regex::Captures| c.get(1).map_or(" ", |m| m.as_str()).to_string()).into_owned()).collect()
}

fn cues(aspect: &str) -> &'static [&'static str] {
    match aspect {
        "capital" => &["capital", "seat of government"],
        "population" => &["population", "inhabitants", "residents", "people", "million", "billion"],
        "born" => &["born", "birth"],
        "died" => &["died", "death", "killed", "executed", "assassinated"],
        "built" => &["built", "constructed", "completed", "opened", "erected", "construction", "designed"],
        "founded" => &["founded", "established", "formed", "incorporated", "co-founded", "created", "founder"],
        "location" => &["located", "situated", "lies", "borders", "bordered", "in the", "north", "south", "east", "west"],
        "height" => &["tall", "height", "metres", "meters", "feet", "ft", "high", "elevation"],
        "area" => &["area", "square", "km2", "km²", "sq mi", "largest", "size"],
        "author" => &["written", "author", "wrote", "novel by", "by"],
        "language" => &["language", "spoken", "official", "speak"],
        "currency" => &["currency", "dollar", "euro", "pound", "franc", "peso", "rupee", "yen"],
        "leader" => &["president", "prime minister", "leader", "chief executive", "ceo", "head of", "led by", "chairman", "monarch", "king", "queen", "chancellor", "mayor"],
        "date" => &["took place", "occurred", "held", "began", "ended", "fought", "signed"],
        _ => &[],
    }
}

fn score(s: &str, aspect: &str) -> usize {
    let l = s.to_lowercase();
    let mut n = cues(aspect).iter().filter(|c| l.contains(*c)).count() * 2;
    if matches!(aspect, "born" | "died" | "built" | "founded" | "date") && YEAR.is_match(s) {
        n += 1;
    }
    if matches!(aspect, "population" | "height" | "area") && s.chars().any(|c| c.is_ascii_digit()) {
        n += 1;
    }
    n
}

static PAREN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\s*\(([^()]*)\)").unwrap());
static RESPELL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\s*[A-Z]{2,}[A-Z-]*(?:[ -][A-Z]+[A-Z-]*)*\b").unwrap());

fn declutter(s: &str) -> String {
    PAREN
        .replace_all(s, |c: &regex::Captures| {
            let inner = &c[1];
            if inner.contains(':') || inner.trim().is_empty() || RESPELL.is_match(inner) || inner.contains("IPA") {
                String::new()
            } else {
                c[0].to_string()
            }
        })
        .into_owned()
}

fn shorten(s: &str) -> String {
    let s = &declutter(s);
    if s.chars().count() <= MAX_ANSWER {
        return s.to_string();
    }
    let cut: String = s.chars().take(MAX_ANSWER).collect();
    let end = cut.rfind([',', ';', ' ']).unwrap_or(cut.len());
    format!("{}…", cut[..end].trim_end_matches([',', ';', ' ']))
}

fn sentence(lead: &Lead, aspect: &str) -> (String, bool) {
    let ss = sentences(&lead.lead);
    let Some(first) = ss.first() else {
        return (String::new(), false);
    };
    let first_dates = matches!(aspect, "born" | "died") && first.contains('(') && YEAR.is_match(first);
    if matches!(aspect, "who" | "what") || first_dates {
        return (shorten(first), true);
    }
    let best = ss.iter().take(12).enumerate().max_by_key(|(i, s)| (score(s, aspect), std::cmp::Reverse(*i)));
    match best {
        Some((_, s)) if score(s, aspect) >= 2 => (shorten(s), true),
        _ => (shorten(first), false),
    }
}

fn on(d: &str) -> String {
    if d.contains(' ') { format!("on {d}") } else { format!("in {d}") }
}

fn list(v: &str) -> String {
    let parts: Vec<&str> = v.split("; ").collect();
    match parts.as_slice() {
        [] => String::new(),
        [one] => one.to_string(),
        [init @ .., last] => format!("{} and {last}", init.join(", ")),
    }
}

pub fn base_title(title: &str) -> &str {
    match title.find(" (") {
        Some(i) if title.ends_with(')') => &title[..i],
        _ => title,
    }
}

pub fn structured(l: &Lead, aspect: &str) -> Option<String> {
    let g = |k: &str| l.data.get(k).map(String::as_str).filter(|v| !v.is_empty());
    let t = base_title(&l.title);
    let s = match aspect {
        "capital" => format!("The capital of {t} is {}.", list(g("capital")?)),
        "population" => format!("{t} has a population of {}.", g("population")?),
        "currency" => format!("The currency of {t} is {}.", list(g("currency")?)),
        "language" => {
            let v = g("language")?;
            if v.contains("; ") {
                format!("The official languages of {t} are {}.", list(v))
            } else {
                format!("The official language of {t} is {v}.")
            }
        }
        "leader" => match (g("ceo"), g("head_of_state"), g("head_of_government")) {
            (Some(c), _, _) => format!("The CEO of {t} is {}.", list(c)),
            (None, Some(a), Some(b)) if a != b => format!("{t}: head of state {}, head of government {}.", list(a), list(b)),
            (None, Some(a), _) | (None, None, Some(a)) => format!("The head of {t} is {}.", list(a)),
            _ => return None,
        },
        "born" => {
            let d = g("born")?;
            let at = g("birthplace").map(|p| format!(" in {}", list(p))).unwrap_or_default();
            format!("{t} was born {}{at}.", on(d))
        }
        "died" => match g("died") {
            Some(d) => {
                let at = g("deathplace").map(|p| format!(" in {}", list(p))).unwrap_or_default();
                format!("{t} died {}{at}.", on(d))
            }
            None => format!("Wikidata has no date of death for {t} (born {}).", g("born")?),
        },
        "founded" => match (g("inception"), g("founders")) {
            (Some(d), Some(f)) => format!("{t} was founded {} by {}.", on(d), list(f)),
            (Some(d), None) => format!("{t} was founded {}.", on(d)),
            (None, Some(f)) => format!("{t} was founded by {}.", list(f)),
            _ => return None,
        },
        "built" => match (g("opened"), g("inception")) {
            (Some(d), _) => format!("{t} opened {}.", on(d)),
            (None, Some(d)) => format!("{t} dates from {}.", d),
            _ => return None,
        },
        "author" => match (g("author"), g("director")) {
            (Some(a), _) => format!("{t} was written by {}.", list(a)),
            (None, Some(d)) => format!("{t} was directed by {}.", list(d)),
            _ => return None,
        },
        "date" => match (g("date"), g("start"), g("end"), g("published")) {
            (Some(d), ..) => format!("{t}: {d}."),
            (None, Some(a), Some(b), _) => format!("{t}: {a} – {b}."),
            (None, Some(a), None, _) => format!("{t} began {}.", on(a)),
            (None, None, _, Some(p)) => format!("{t} was released {}.", on(p)),
            _ => return None,
        },
        "location" => {
            let country = g("country");
            match (g("admin"), country) {
                (Some(a), Some(c)) if !a.contains(c) && a != t && c != t => format!("{t} is in {}, {c}.", list(a)),
                (Some(a), _) if a != t => format!("{t} is in {}.", list(a)),
                (None, Some(c)) if c != t => format!("{t} is in {c}.", ),
                _ => return None,
            }
        }
        _ => return None,
    };
    Some(s)
}

pub fn answer(lead: &Lead, aspect: &str) -> (String, &'static str) {
    let (sent, hit) = sentence(lead, aspect);
    let prose_first = matches!(aspect, "who" | "what" | "built" | "height" | "area" | "location");
    if prose_first && hit {
        return (sent, "Wikipedia");
    }
    if let Some(s) = structured(lead, aspect) {
        return (s, "Wikidata");
    }
    (sent, "Wikipedia")
}

pub fn lookup(topic: &str) -> Result<Lead> {
    let local = match store() {
        Some(s) => s.find(topic)?,
        None => {
            prepare_in_background();
            None
        }
    };
    if let Some(l) = local {
        return Ok(l);
    }
    if !rest_enabled() {
        bail!("No local Wikipedia article for {topic:?}");
    }
    rest(topic)?.ok_or_else(|| anyhow!("Wikipedia has no article for {topic:?}"))
}

pub fn finish(output: &str) -> Result<String> {
    let (topic, aspect) = parse(output)?;
    let lead = lookup(&topic)?;
    let (a, src) = answer(&lead, &aspect);
    if a.is_empty() {
        bail!("Wikipedia article {:?} has no summary", lead.title);
    }
    Ok(format!("{a} ({src}: {})", lead.title))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fp(s: &str) -> String {
        fast_path(s).unwrap_or_else(|| "-".into())
    }

    #[test]
    fn rules_read_common_questions() {
        assert_eq!(fp("what is the capital of Australia?"), "fact(australia; capital)");
        assert_eq!(fp("bro capital of france"), "fact(france; capital)");
        assert_eq!(fp("japan capital"), "fact(japan; capital)");
        assert_eq!(fp("who was ada lovelace"), "fact(ada lovelace; who)");
        assert_eq!(fp("when was the eiffel tower built"), "fact(eiffel tower; built)");
        assert_eq!(fp("population of brazil pls"), "fact(brazil; population)");
        assert_eq!(fp("when was einstein born?"), "fact(einstein; born)");
        assert_eq!(fp("who is the president of france"), "fact(france; leader)");
        assert_eq!(fp("how tall is mount everest"), "fact(mount everest; height)");
        assert_eq!(fp("who wrote war and peace"), "fact(war and peace; author)");
        assert_eq!(fp("what is a quasar"), "fact(quasar; what)");
        assert_eq!(fp("what's the currency of japan"), "fact(japan; currency)");
        assert_eq!(fp("what currency does japan use"), "fact(japan; currency)");
        assert_eq!(fp("when did the berlin wall fall"), "fact(berlin wall; date)");
        assert_eq!(fp("what language do they speak in brazil"), "fact(brazil; language)");
        assert_eq!(fp("where is timbuktu"), "fact(timbuktu; location)");
        assert_eq!(fp("who founded spacex"), "fact(spacex; founded)");
    }

    #[test]
    fn rules_leave_the_rest() {
        assert_eq!(fp("what is 5 + 5"), "-");
        assert_eq!(fp("what is the weather in paris"), "-");
        assert_eq!(fp("who is my manager"), "-");
        assert_eq!(fp("refactor the auth module"), "-");
        assert_eq!(fp("what is the time"), "-");
    }

    #[test]
    fn drops_pronunciation_clutter() {
        assert_eq!(
            declutter("Timbuktu ( TIM-buk-TOO; French: Tombouctou) is a city in Mali."),
            "Timbuktu is a city in Mali."
        );
        assert_eq!(declutter("Albert Einstein (14 March 1879 – 18 April 1955) was a physicist."), "Albert Einstein (14 March 1879 – 18 April 1955) was a physicist.");
        assert_eq!(declutter("A quasar ( KWAY-zar) is bright."), "A quasar is bright.");
    }

    #[test]
    fn formats_wikidata_values() {
        assert_eq!(wd_date("1879-03-14T00:00:00Z").as_deref(), Some("14 March 1879"));
        assert_eq!(wd_date("1901-01-01T00:00:00Z").as_deref(), Some("1901"));
        assert_eq!(wd_date("-0500-01-01T00:00:00Z").as_deref(), Some("500 BC"));
        assert_eq!(thousands(27614411), "27,614,411");
        assert_eq!(thousands(950), "950");
    }

    #[test]
    fn parses_canonical_form() {
        assert_eq!(parse("fact(Eiffel Tower; built)").unwrap(), ("Eiffel Tower".into(), "built".into()));
        assert!(parse("fact(x; weird)").is_err());
        assert!(parse("Eiffel Tower").is_err());
    }

    const AUS: &str = "Australia, officially the Commonwealth of Australia, is a country comprising the mainland of the Australian continent, the island of Tasmania and numerous smaller islands. It has a population of over 27 million. The capital is Canberra, and the most populous city is Sydney.";

    #[test]
    fn splits_sentences_without_breaking_abbreviations() {
        let s = sentences("Washington, D.C. is the capital of the U.S. It was founded in 1790. St. Louis is a city.");
        assert_eq!(s, vec!["Washington, D.C. is the capital of the U.S.", "It was founded in 1790.", "St. Louis is a city."]);
        assert_eq!(sentences("Built from 1887 to 1889.\nIt is tall"), vec!["Built from 1887 to 1889.", "It is tall"]);
        let s = sentences("Ada (; née Byron) was a writer. She lived in London.");
        assert_eq!(s[0], "Ada (née Byron) was a writer.");
    }

    #[test]
    fn picks_sentence_by_aspect() {
        let l = Lead { title: "Australia".into(), lead: AUS.into(), rank: 0, ..Default::default() };
        assert_eq!(answer(&l, "capital").0, "The capital is Canberra, and the most populous city is Sydney.");
        assert_eq!(answer(&l, "population").0, "It has a population of over 27 million.");
        assert!(answer(&l, "what").0.starts_with("Australia, officially"));
        assert!(answer(&l, "leader").0.starts_with("Australia, officially"));
    }

    #[test]
    fn prefers_wikidata_for_exact_fields() {
        let data = [("capital", "Canberra"), ("population", "27,614,411"), ("head_of_state", "Charles III"),
            ("head_of_government", "Anthony Albanese"), ("language", "English"), ("admin", "Oceania"), ("country", "Australia")];
        let l = Lead { title: "Australia".into(), lead: AUS.into(), data: data.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(), ..Default::default() };
        assert_eq!(answer(&l, "capital"), ("The capital of Australia is Canberra.".into(), "Wikidata"));
        assert_eq!(answer(&l, "population").0, "Australia has a population of 27,614,411.");
        assert_eq!(answer(&l, "leader").0, "Australia: head of state Charles III, head of government Anthony Albanese.");
        assert_eq!(answer(&l, "what").1, "Wikipedia");
        let p = Lead { title: "Albert Einstein".into(), lead: "Albert Einstein was a physicist.".into(), data: [("born", "14 March 1879"), ("birthplace", "Ulm")].iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(), ..Default::default() };
        assert_eq!(answer(&p, "born").0, "Albert Einstein was born on 14 March 1879 in Ulm.");
        assert_eq!(answer(&p, "died").0, "Wikidata has no date of death for Albert Einstein (born 14 March 1879).");
    }

    #[test]
    fn index_finds_by_title_and_rank() {
        let d = std::env::temp_dir().join(format!("oh-facts-test-{}", std::process::id()));
        let leads = vec![
            Lead { title: "Australia".into(), lead: AUS.into(), rank: 5, ..Default::default() },
            Lead { title: "Mercury (planet)".into(), lead: "Mercury is the first planet from the Sun.".into(), rank: 10, ..Default::default() },
            Lead { title: "Mercury (element)".into(), lead: "Mercury is a chemical element.".into(), rank: 50, ..Default::default() },
            Lead { title: "Albert Einstein".into(), lead: "Albert Einstein was a physicist.".into(), rank: 3, ..Default::default() },
            Lead { title: "Einstein–Rosen bridge".into(), lead: "A wormhole.".into(), rank: 900, ..Default::default() },
            Lead { title: "The Beatles".into(), lead: "The Beatles were a rock band.".into(), rank: 20, ..Default::default() },
            Lead { title: "Maatrubhumi: May War Rest in Peace".into(), lead: "A film.".into(), rank: 30, ..Default::default() },
        ];
        let (s, n) = Store::build(&d, leads.into_iter()).unwrap();
        assert_eq!(n, 7);
        let t = |q: &str| s.find(q).unwrap().map(|l| l.title).unwrap_or_default();
        assert_eq!(t("australia"), "Australia");
        assert_eq!(t("Mercury"), "Mercury (planet)");
        assert_eq!(t("einstein"), "Albert Einstein");
        assert_eq!(t("beatles"), "The Beatles");
        assert_eq!(t("the beatles"), "The Beatles");
        assert_eq!(t("zanzibar"), "");
        assert_eq!(t("war and peace"), "");
        std::fs::remove_dir_all(&d).ok();
    }
}
