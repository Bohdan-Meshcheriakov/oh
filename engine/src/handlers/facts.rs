use crate::config::cache_dir;
use crate::trace;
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
use tantivy::query::{BooleanQuery, FuzzyTermQuery, Occur, Query, QueryParser, TermQuery};
use tantivy::schema::{FAST, Field, INDEXED, IndexRecordOption, STORED, STRING, Schema, TEXT, Value};
use tantivy::{Index, IndexReader, ReloadPolicy, TantivyDocument, Term, doc};

pub const ASPECTS: [&str; 16] = [
    "who", "what", "capital", "population", "born", "died", "built", "founded", "location", "height", "area", "author",
    "language", "currency", "leader", "date",
];
const MAX_TOPIC_WORDS: usize = 7;
const MAX_ANSWER: usize = 320;
const CONTEXTS: usize = 3;
const CONTEXT_CHARS: usize = 900;
const REST_TTL: u64 = 30 * 24 * 3600;
const DEFAULT_URL: &str = "https://huggingface.co/datasets/bohdan-mesh/oh-facts/resolve/main/leads.jsonl.zst";

static CANON: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^fact\((.{1,80}); ([a-z][a-z -]{0,29})\)$").unwrap());

static RULES: LazyLock<Vec<(Regex, &'static str)>> = LazyLock::new(|| {
    let what = r"(?:what is |what's |whats |what are |tell me )?(?:the )?";
    [
        (format!(r"^{what}(?:latitude|longitude|coordinates|gps coordinates|lat long|lat and long|latitude and longitude) (?:of|for) (.+)$"), "coordinates"),
        (r"^(.+?)(?:'s)? (?:coordinates|latitude|longitude|gps coordinates)$".into(), "coordinates"),
        (r"^who (?:is|was|'s) (?:the )?(.+?) married to$".into(), "spouse"),
        (format!(r"^(?:who (?:is|was|'s) )?{what}(?:wife|husband|spouse) of (.+)$"), "spouse"),
        (format!(r"^{what}(?:elevation|altitude) of (.+)$"), "elevation"),
        (format!(r"^{what}gdp of (.+)$"), "gdp"),
        (r"^who directed (?:the )?(.+)$".into(), "director"),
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
    "bro ",
    "yo ",
    "hey ",
    "hi ",
    "ok ",
    "okay ",
    "quick ",
    "quick: ",
    "pls ",
    "please ",
    "so ",
    "do you know ",
    "can you tell me ",
    "tell me ",
];
const TRAIL: [&str; 8] = [
    " pls", " please", " bro", " thx", " thanks", " again", " exactly", " now",
];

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
    let aspect = super::aspects::canon(&c[2]);
    if topic.is_empty() || aspect.is_empty() {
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

fn is_disambiguation(lead: &str) -> bool {
    let first = lead.lines().next().unwrap_or("").trim_end();
    first.ends_with("refers to:") || first.ends_with("refer to:") || first.contains("may refer to")
}

fn is_primary(title: &str, key: &str) -> bool {
    let full = fold(title);
    full == key || full.strip_prefix("the ") == Some(key)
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
    let lead = b.add_text_field("lead", TEXT | STORED);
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
        let text = |fld| {
            d.get_first(fld)
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string()
        };
        let rank = d
            .get_first(self.f.rank)
            .and_then(|v| v.as_u64())
            .unwrap_or(u64::MAX);
        let data = serde_json::from_str(&text(self.f.data)).unwrap_or_default();
        Ok(Lead { title: text(self.f.title), lead: text(self.f.lead), rank, data })
    }

    pub fn find(&self, topic: &str) -> Result<Option<Lead>> {
        Ok(self.exact(topic)?.into_iter().next())
    }

    fn exact(&self, topic: &str) -> Result<Vec<Lead>> {
        let s = self.reader.searcher();
        let t = fold(topic);
        let mut tries = vec![t.clone()];
        if let Some(r) = t.strip_prefix("the ") {
            tries.push(r.to_string());
        }
        for k in &tries {
            let q = TermQuery::new(Term::from_field_text(self.f.key, k), IndexRecordOption::Basic);
            let hits = s.search(&q, &TopDocs::with_limit(20).order_by_score())?;
            let mut leads = hits.into_iter().map(|(_, a)| self.lead_at(&s, a)).collect::<Result<Vec<_>>>()?;
            leads.retain(|l| !is_disambiguation(&l.lead));
            if !leads.is_empty() {
                leads.sort_by_key(|l| (!is_primary(&l.title, k), l.rank));
                return Ok(leads);
            }
        }
        Ok(Vec::new())
    }

    fn by_title(&self, topic: &str) -> Result<Vec<Lead>> {
        let s = self.reader.searcher();
        let want: Vec<String> = words(topic);
        if want.is_empty() {
            return Ok(Vec::new());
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
        cands.sort_by_key(|l| l.rank);
        Ok(cands)
    }

    fn fuzzy(&self, topic: &str) -> Result<Vec<Lead>> {
        let s = self.reader.searcher();
        let want = words(topic);
        if want.is_empty() {
            return Ok(Vec::new());
        }
        for dist in [1u8, 2] {
            let parts: Vec<(Occur, Box<dyn Query>)> = want
                .iter()
                .map(|w| {
                    let term = Term::from_field_text(self.f.title, w);
                    let max = match w.chars().count() {
                        0..=3 => 0,
                        4..=7 => 1,
                        _ => dist,
                    };
                    let q: Box<dyn Query> = if max == 0 {
                        Box::new(TermQuery::new(term, IndexRecordOption::Basic))
                    } else {
                        Box::new(FuzzyTermQuery::new(term, max, true))
                    };
                    (Occur::Must, q)
                })
                .collect();
            let hits = s.search(&BooleanQuery::new(parts), &TopDocs::with_limit(2000).order_by_score())?;
            let mut cands = Vec::new();
            for (_, a) in hits {
                let l = self.lead_at(&s, a)?;
                let extra = words(&l.title).len().saturating_sub(want.len());
                if extra <= 1 {
                    cands.push((extra, l));
                }
            }
            if !cands.is_empty() {
                cands.sort_by_key(|(e, l)| (*e, l.rank));
                return Ok(cands.into_iter().map(|(_, l)| l).collect());
            }
            if want.iter().all(|w| w.chars().count() < 8) {
                break;
            }
        }
        Ok(Vec::new())
    }

    fn bm25(&self, topic: &str, aspect: &str, n: usize) -> Result<Vec<(Lead, f32)>> {
        let s = self.reader.searcher();
        let want = words(topic);
        if want.is_empty() {
            return Ok(Vec::new());
        }
        let mut q: Vec<String> = want.iter().map(|w| format!("+{w}")).collect();
        if let Some(c) = cue_list(aspect).into_iter().find(|c| !c.contains(' ')) {
            q.extend(words(&c));
        }
        let mut qp = QueryParser::for_index(&self.index, vec![self.f.title, self.f.lead]);
        qp.set_field_boost(self.f.title, 3.0);
        let q = qp.parse_query_lenient(&q.join(" ")).0;
        s.search(&q, &TopDocs::with_limit(n).order_by_score())?
            .into_iter()
            .map(|(score, a)| Ok((self.lead_at(&s, a)?, score)))
            .collect()
    }
}

pub struct Hit {
    pub lead: Lead,
    pub how: String,
    pub strong: bool,
}

impl Hit {
    fn sure(&self, topic: &str) -> bool {
        self.strong
            && (self.how != "wikipedia api"
                || fold(base_title(&self.lead.title)) == fold(topic)
                || fold(&self.lead.title) == fold(topic))
    }
}

const PROSE_FIRST: [&str; 6] = ["who", "what", "built", "height", "area", "location"];

pub fn direct(hits: &[Hit], topic: &str, aspect: &str) -> Option<(String, &'static str, String)> {
    if !super::aspects::is_fixed(aspect) {
        return direct_open(hits, topic, aspect);
    }
    for h in hits.iter().filter(|h| h.sure(topic)) {
        let (sent, ok) = sentence(&h.lead, aspect);
        if ok && !sent.is_empty() && PROSE_FIRST.contains(&aspect) {
            return Some((sent, "Wikipedia", h.lead.title.clone()));
        }
        if let Some(s) = structured(&h.lead, aspect) {
            return Some((s, "Wikidata", h.lead.title.clone()));
        }
        if ok && !sent.is_empty() {
            return Some((sent, "Wikipedia", h.lead.title.clone()));
        }
    }
    None
}

fn push(out: &mut Vec<Hit>, lead: Lead, how: String, strong: bool) {
    if !out.iter().any(|h| h.lead.title == lead.title) {
        out.push(Hit { lead, how, strong });
    }
}

const HOP_ASPECTS: [&str; 6] = ["capital", "currency", "leader", "language", "population", "location"];

fn hop(store: &Store, hits: &mut Vec<Hit>, aspect: &str) -> Result<()> {
    let Some(top) = hits.first() else {
        return Ok(());
    };
    if !HOP_ASPECTS.contains(&aspect) || structured(&top.lead, aspect).is_some() {
        return Ok(());
    }
    let from = top.lead.title.clone();
    for key in ["country", "admin"] {
        let Some(name) = top
            .lead
            .data
            .get(key)
            .and_then(|v| v.split("; ").next())
            .map(str::to_string)
        else {
            continue;
        };
        if name == from {
            continue;
        }
        if let Some(l) = store.find(&name)? {
            trace!("linked: {from} --{key}--> {}", l.title);
            if !hits.iter().any(|h| h.lead.title == l.title) {
                hits.insert(1, Hit { lead: l, how: format!("linked from {from} ({key})"), strong: true });
            }
            return Ok(());
        }
    }
    Ok(())
}

pub fn candidates(output: &str) -> Result<Vec<(String, String)>> {
    let (topic, _) = parse(output)?;
    let Some(s) = store() else {
        return Ok(Vec::new());
    };
    let found = s.exact(&topic)?;
    if found.len() < 2 {
        return Ok(Vec::new());
    }
    Ok(found
        .into_iter()
        .take(8)
        .map(|l| {
            let first = sentences(&l.lead).into_iter().next().unwrap_or_default();
            let desc: String = first.chars().take(200).collect();
            (l.title, desc)
        })
        .collect())
}

fn is_caps(s: &str) -> bool {
    s.chars().any(|c| c.is_alphabetic()) && !s.chars().any(|c| c.is_lowercase())
}

pub fn gather(topic: &str, aspect: &str, hints: &crate::Hints) -> Result<Vec<Hit>> {
    let prefer = hints.prefer.as_deref();
    let mut hits = Vec::new();
    let mut exact = false;
    let t = std::time::Instant::now();
    match store() {
        Some(s) => {
            trace!("local index open ({})", trace::human(t.elapsed()));
            let t = std::time::Instant::now();
            let mut found = s.exact(topic)?;
            if hints.exact {
                let before = found.len();
                found.retain(|l| {
                    fold(base_title(&l.title)) != fold(topic) || is_caps(base_title(&l.title))
                });
                if found.len() < before {
                    trace!(
                        "dropped {} title(s) that spell {topic:?} as a word, not an abbreviation",
                        before - found.len()
                    );
                }
            }
            if let Some(p) = prefer
                && let Some(i) = found.iter().position(|l| l.title == p)
            {
                let l = found.remove(i);
                found.insert(0, l);
            }
            for l in found.into_iter().take(CONTEXTS) {
                exact = true;
                let how = format!("exact title, rank {}", l.rank);
                push(&mut hits, l, how, true);
            }
            if !exact {
                for l in s.by_title(topic)?.into_iter().take(CONTEXTS) {
                    let how = format!("title words, rank {}", l.rank);
                    push(&mut hits, l, how, true);
                }
            }
            hop(&s, &mut hits, aspect)?;
            for (l, score) in s.bm25(topic, aspect, CONTEXTS * 2)? {
                push(&mut hits, l, format!("bm25 {score:.1}"), false);
            }
            trace!("local search: {} candidate(s) ({})", hits.len(), trace::human(t.elapsed()));
        }
        None => {
            trace!("local index not ready");
            prepare_in_background();
        }
    }
    if !exact {
        if rest_enabled() {
            trace!("no exact local title: asking the Wikipedia API");
            let t = std::time::Instant::now();
            let r = rest(topic, aspect, hints.exact);
            trace!("wikipedia api done ({})", trace::human(t.elapsed()));
            match r {
                Ok(v) => {
                    let local = std::mem::take(&mut hits);
                    for l in v {
                        push(&mut hits, l, "wikipedia api".into(), true);
                    }
                    for h in local {
                        push(&mut hits, h.lead, h.how, h.strong);
                    }
                }
                Err(e) => trace!("wikipedia api failed: {e:#}"),
            }
        } else {
            trace!("no exact local title, Wikipedia API off (OH_FACTS_REST=0)");
        }
        if !hints.exact
            && !hits.iter().any(|h| h.how == "wikipedia api")
            && let Some(s) = store()
        {
            let local = std::mem::take(&mut hits);
            for l in s.fuzzy(topic)?.into_iter().take(1) {
                let how = format!("fuzzy title (typo), rank {}", l.rank);
                push(&mut hits, l, how, true);
            }
            for h in local {
                push(&mut hits, h.lead, h.how, h.strong);
            }
        }
    }
    let hits = budget(hits, aspect);
    for (i, h) in hits.iter().enumerate() {
        trace!("context {}: {} ({})", i + 1, h.lead.title, h.how);
    }
    Ok(hits)
}

pub fn answers(l: &Lead, aspect: &str) -> bool {
    matches!(aspect, "who" | "what") || structured(l, aspect).is_some() || sentence(l, aspect).1
}

pub fn budget(hits: Vec<Hit>, aspect: &str) -> Vec<Hit> {
    let found = hits.len();
    let mut out = Vec::new();
    for h in hits.into_iter().take(CONTEXTS) {
        let enough = h.strong && answers(&h.lead, aspect);
        out.push(h);
        if enough {
            break;
        }
    }
    if out.len() < found {
        trace!("context budget: {} of {found} source(s), stopped at the first that answers {aspect}", out.len());
    }
    out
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

const INDEX_VERSION: &str = "v3";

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

fn direct_open(hits: &[Hit], topic: &str, aspect: &str) -> Option<(String, &'static str, String)> {
    let h = hits.iter().find(|h| h.sure(topic))?;
    let title = h.lead.title.clone();
    let name = base_title(&title).to_string();
    if aspect == "coordinates"
        && let Some(c) = city_coordinates(&h.lead)
    {
        return Some((format!("{name}: {c}."), "GeoNames", title));
    }
    if let Some(o) = super::aspects::find(aspect) {
        if rest_enabled() {
            match wikidata_prop(&title, o.pid) {
                Ok(v) if !v.is_empty() => {
                    return Some((format!("{name} — {}: {}.", o.name, list(&v.join("; "))), "Wikidata", title));
                }
                Ok(_) => trace!("wikidata {} ({}) for {title}: no value", o.pid, o.name),
                Err(e) => trace!("wikidata {} for {title} failed: {e:#}", o.pid),
            }
        } else {
            trace!("open aspect {aspect}: Wikidata off (OH_FACTS_REST=0)");
        }
    } else {
        trace!("open aspect {aspect:?}: no known Wikidata property, using sentences");
    }
    let (sent, ok) = sentence(&h.lead, aspect);
    (ok && !sent.is_empty()).then_some((sent, "Wikipedia", title))
}

fn lat_lon(lat: f64, lon: f64) -> String {
    format!(
        "{:.2}° {}, {:.2}° {}",
        lat.abs(),
        if lat >= 0.0 { "N" } else { "S" },
        lon.abs(),
        if lon >= 0.0 { "E" } else { "W" }
    )
}

fn city_coordinates(l: &Lead) -> Option<String> {
    if !crate::geo::ready() || l.data.contains_key("currency") || l.data.contains_key("head_of_state") {
        return None;
    }
    let name = fold(base_title(&l.title));
    let key = name.split(',').next().unwrap_or(&name).trim().to_string();
    let idx = crate::geo::index().ok()?;
    let p = idx.exact(&key).into_iter().filter(|p| p.pop >= 1000).max_by_key(|p| p.pop)?;
    trace!("coordinates from the offline city list: {}, {}", p.name, p.country);
    Some(lat_lon(p.lat, p.lon))
}

#[derive(Serialize, Deserialize)]
struct CachedProp {
    at: u64,
    values: Vec<String>,
}

const UNITS: [(&str, &str); 16] = [
    ("metre", "m"), ("kilometre", "km"), ("square kilometre", "km²"), ("centimetre", "cm"), ("foot", "ft"),
    ("mile", "mi"), ("minute", "min"), ("second", "s"), ("hour", "h"), ("kilogram", "kg"), ("tonne", "t"),
    ("United States dollar", "USD"), ("euro", "EUR"), ("pound sterling", "GBP"), ("Japanese yen", "JPY"),
    ("hectare", "ha"),
];

fn unit(u: &str) -> &str {
    UNITS.iter().find(|(l, _)| *l == u).map(|(_, s)| *s).unwrap_or(u)
}

fn number(raw: &str) -> Option<String> {
    let n: f64 = raw.trim_start_matches('+').parse().ok()?;
    for (div, word) in [(1e12, "trillion"), (1e9, "billion"), (1e6, "million")] {
        if n.abs() >= div {
            let s = format!("{:.2}", n / div);
            return Some(format!("{} {word}", s.trim_end_matches('0').trim_end_matches('.')));
        }
    }
    if n.fract().abs() < 1e-9 {
        return Some(thousands(n.round() as i64));
    }
    let s = format!("{n:.2}");
    Some(s.trim_end_matches('0').trim_end_matches('.').to_string())
}

fn prop_value(b: &serde_json::Value) -> Option<String> {
    let v = &b["val"];
    let dt = v["datatype"].as_str().unwrap_or("");
    let raw = v["value"].as_str()?;
    if dt.ends_with("#wktLiteral") {
        let inner = raw.split_once('(')?.1.trim_end_matches(')');
        let mut it = inner.split_whitespace();
        let lon: f64 = it.next()?.parse().ok()?;
        let lat: f64 = it.next()?.parse().ok()?;
        return Some(lat_lon(lat, lon));
    }
    if dt.ends_with("#decimal") || dt.ends_with("#integer") || dt.ends_with("#double") {
        let n = number(raw)?;
        let unit = b["unitLabel"]["value"].as_str().filter(|u| *u != "1" && !u.starts_with('Q'));
        return Some(match unit {
            Some(u) => format!("{n} {}", self::unit(u)),
            None => n,
        });
    }
    wd_value(b)
}

fn wikidata_prop(title: &str, pid: &str) -> Result<Vec<String>> {
    let key: String = fold(title).chars().map(|c| if c.is_alphanumeric() { c } else { '_' }).take(80).collect();
    let path = dir().join("rest").join(format!("wd_{key}_{pid}.json"));
    if let Ok(src) = std::fs::read_to_string(&path)
        && let Ok(c) = serde_json::from_str::<CachedProp>(&src)
        && now_secs().saturating_sub(c.at) < REST_TTL
    {
        trace!("wikidata {pid} for {title}: cached");
        return Ok(c.values);
    }
    let t = std::time::Instant::now();
    let esc = title.replace('\\', "\\\\").replace('"', "\\\"");
    let q = format!(
        "SELECT ?val ?valLabel ?unitLabel ?rank WHERE {{ ?a schema:about ?item; schema:isPartOf <https://en.wikipedia.org/>; schema:name \"{esc}\"@en . ?item p:{pid} ?st . ?st ps:{pid} ?val . ?st wikibase:rank ?rank . FILTER(?rank != wikibase:DeprecatedRank) OPTIONAL {{ ?st psv:{pid} ?node . ?node wikibase:quantityUnit ?unit . }} SERVICE wikibase:label {{ bd:serviceParam wikibase:language \"en,mul\". }} }} LIMIT 20"
    );
    let resp = ureq::get(&sparql_url())
        .query("query", &q)
        .header("User-Agent", user_agent())
        .header("Accept", "application/sparql-results+json")
        .config()
        .timeout_global(Some(Duration::from_secs(4)))
        .build()
        .call()
        .context("Wikidata lookup failed")?;
    let body = resp.into_body().read_to_string()?;
    let v: serde_json::Value = serde_json::from_str(&body)?;
    let mut rows: Vec<(bool, String)> = Vec::new();
    for b in v["results"]["bindings"].as_array().into_iter().flatten() {
        let preferred = b["rank"]["value"].as_str().is_some_and(|r| r.ends_with("PreferredRank"));
        if let Some(val) = prop_value(b)
            && !rows.iter().any(|(_, v)| *v == val)
        {
            rows.push((preferred, val));
        }
    }
    if rows.iter().any(|(p, _)| *p) {
        rows.retain(|(p, _)| *p);
    }
    let values: Vec<String> = rows.into_iter().map(|(_, v)| v).take(5).collect();
    trace!("wikidata {pid} for {title}: {} value(s) ({})", values.len(), trace::human(t.elapsed()));
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
        let _ = std::fs::write(&path, serde_json::to_string(&CachedProp { at: now_secs(), values: values.clone() })?);
    }
    Ok(values)
}

#[derive(Serialize, Deserialize)]
struct Cached {
    at: u64,
    leads: Vec<Lead>,
}

fn rest_cache(topic: &str, aspect: &str, exact: bool) -> PathBuf {
    let key: String = fold(&format!(
        "{topic} {}{}",
        if matches!(aspect, "who" | "what") {
            "text"
        } else {
            "data"
        },
        if exact { " exact" } else { "" }
    ))
    .chars()
    .map(|c| if c.is_alphanumeric() { c } else { '_' })
    .take(80)
    .collect();
    dir().join("rest").join(format!("{key}.v3.json"))
}

fn search(topic: &str) -> Result<(Vec<Lead>, Option<String>)> {
    match search_once(topic) {
        Err(e) if !matches!(e.downcast_ref::<ureq::Error>(), Some(ureq::Error::StatusCode(_))) => {
            trace!("wikipedia api: {e:#}, retrying once");
            search_once(topic)
        }
        r => r,
    }
}

fn search_once(topic: &str) -> Result<(Vec<Lead>, Option<String>)> {
    let limit = CONTEXTS.to_string();
    let resp = ureq::get(&api_url())
        .query_pairs([
            ("action", "query"),
            ("format", "json"),
            ("formatversion", "2"),
            ("generator", "search"),
            ("gsrsearch", topic),
            ("gsrlimit", limit.as_str()),
            ("gsrnamespace", "0"),
            ("list", "search"),
            ("srsearch", topic),
            ("srinfo", "suggestion"),
            ("srprop", ""),
            ("srlimit", "1"),
            ("prop", "extracts"),
            ("exintro", "1"),
            ("explaintext", "1"),
            ("exlimit", limit.as_str()),
            ("redirects", "1"),
        ])
        .header("User-Agent", user_agent())
        .config()
        .timeout_global(Some(Duration::from_secs(4)))
        .build()
        .call()?;
    let body = resp.into_body().read_to_string()?;
    let v: serde_json::Value = serde_json::from_str(&body).context("Wikipedia answer unreadable")?;
    let suggestion = v["query"]["searchinfo"]["suggestion"].as_str().map(str::to_string);
    let mut pages: Vec<&serde_json::Value> = v["query"]["pages"].as_array().into_iter().flatten().collect();
    pages.sort_by_key(|p| p["index"].as_u64().unwrap_or(u64::MAX));
    let leads = pages
        .into_iter()
        .filter_map(|p| {
            let title = p["title"].as_str()?.to_string();
            let lead = p["extract"].as_str()?.trim().to_string();
            (lead.len() > 20 && !lead[..lead.floor_char_boundary(300)].contains("may refer to"))
                .then_some(Lead { title, lead, ..Default::default() })
        })
        .collect();
    Ok((leads, suggestion))
}

fn about(l: &Lead, topic: &str) -> bool {
    let want = words(topic);
    let have: HashSet<String> = words(&format!("{} {}", l.title, l.lead)).into_iter().collect();
    want.iter().filter(|w| have.contains(*w)).count() * 2 >= want.len().max(1)
}

fn rest(topic: &str, aspect: &str, exact: bool) -> Result<Vec<Lead>> {
    let path = rest_cache(topic, aspect, exact);
    if let Ok(src) = std::fs::read_to_string(&path)
        && let Ok(c) = serde_json::from_str::<Cached>(&src)
        && now_secs().saturating_sub(c.at) < REST_TTL
    {
        trace!("wikipedia api: cached {} result(s)", c.leads.len());
        return Ok(c.leads);
    }
    let t = std::time::Instant::now();
    let (mut leads, suggestion) = search(topic)?;
    let mut query = topic.to_string();
    trace!("wikipedia search: {} page(s) ({})", leads.len(), trace::human(t.elapsed()));
    if let Some(sug) = suggestion.filter(|s| fold(s) != fold(topic)) {
        if exact {
            trace!("wikipedia suggests {sug:?}: ignored, an abbreviation must match exactly");
        } else {
            let t = std::time::Instant::now();
            leads = search(&sug)?.0;
            trace!(
                "wikipedia suggests {sug:?}: {} page(s) ({})",
                leads.len(),
                trace::human(t.elapsed())
            );
            query = sug;
        }
    }
    let before = leads.len();
    leads.retain(|l| about(l, &query));
    if leads.len() < before {
        trace!("dropped {} page(s) not about {query:?}", before - leads.len());
    }
    if let Some(l) = leads.first_mut().filter(|_| !matches!(aspect, "who" | "what")) {
        let t = std::time::Instant::now();
        match wikidata(&l.title) {
            Ok(d) => l.data = d,
            Err(e) => eprintln!("oh: wikidata for {}: {e:#}", l.title),
        }
        trace!("wikidata for {} ({})", l.title, trace::human(t.elapsed()));
    }
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
        let _ = std::fs::write(&path, serde_json::to_string(&Cached { at: now_secs(), leads: leads.clone() })?);
    }
    Ok(leads)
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
        "SELECT ?p ?val ?valLabel WHERE {{ ?a schema:about ?item; schema:isPartOf <https://en.wikipedia.org/>; schema:name \"{esc}\"@en . VALUES ?p {{ {} }} ?item ?p ?val . SERVICE wikibase:label {{ bd:serviceParam wikibase:language \"en,mul\". }} }}",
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
        let pid = b["p"]["value"]
            .as_str()
            .unwrap_or("")
            .rsplit('/')
            .next()
            .unwrap_or("");
        let Some((_, key)) = PROPS.iter().find(|(p, _)| *p == pid) else {
            continue;
        };
        if let Some(val) = wd_value(b) {
            let e = out.entry(key.to_string()).or_default();
            if !e.contains(&val) && e.len() < 3 {
                e.push(val);
            }
        }
    }
    Ok(out
        .into_iter()
        .map(|(k, v)| {
            if k == "population" {
                (k, v[0].clone())
            } else {
                (k, v.join("; "))
            }
        })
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
    out.into_iter()
        .map(|s| {
            SPACES
                .replace_all(&s, |c: &regex::Captures| {
                    c.get(1).map_or(" ", |m| m.as_str()).to_string()
                })
                .into_owned()
        })
        .collect()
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

fn cue_list(aspect: &str) -> Vec<String> {
    if super::aspects::is_fixed(aspect) {
        cues(aspect).iter().map(|c| c.to_string()).collect()
    } else {
        super::aspects::open_cues(aspect)
    }
}

fn score(s: &str, aspect: &str) -> usize {
    let l = s.to_lowercase();
    let mut n = cue_list(aspect).iter().filter(|c| l.contains(String::as_str(c))).count() * 2;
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
            (None, Some(a), Some(b)) if a != b => format!(
                "{t}: head of state {}, head of government {}.",
                list(a),
                list(b)
            ),
            (None, Some(a), _) | (None, None, Some(a)) => {
                format!("The head of {t} is {}.", list(a))
            }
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
                (Some(a), Some(c)) if !a.contains(c) && a != t && c != t => {
                    format!("{t} is in {}, {c}.", list(a))
                }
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

fn context(i: usize, l: &Lead) -> String {
    let mut s = format!("[{}] {}\n", i + 1, l.title);
    if !l.data.is_empty() {
        let facts: Vec<String> = l.data.iter().map(|(k, v)| format!("{}: {}", k.replace('_', " "), list(v))).collect();
        s.push_str(&format!("Facts: {}\n", facts.join("; ")));
    }
    let mut text = String::new();
    for sent in sentences(&l.lead).iter().take(6) {
        let sent = declutter(sent);
        if !text.is_empty() && text.len() + sent.len() > CONTEXT_CHARS {
            break;
        }
        if !text.is_empty() {
            text.push(' ');
        }
        text.push_str(&sent);
    }
    s.push_str(&text);
    s
}

pub fn prompt(question: &str, topic: &str, aspect: &str, hits: &[Hit]) -> String {
    let ctx: Vec<String> = hits.iter().enumerate().map(|(i, h)| context(i, &h.lead)).collect();
    format!("Sources:\n{}\n\nQuestion: {}\nLooking for: {}", ctx.join("\n\n"), question.trim(), wanted(topic, aspect))
}

fn wanted(topic: &str, aspect: &str) -> String {
    match aspect {
        "who" => format!("who {topic} is or was"),
        "what" => format!("what {topic} is"),
        "born" => format!("when and where {topic} was born"),
        "died" => format!("when {topic} died"),
        "built" => format!("when {topic} was built"),
        "founded" => format!("when and by whom {topic} was founded"),
        "location" => format!("where {topic} is"),
        "author" => format!("who wrote or made {topic}"),
        "date" => format!("when {topic} happened"),
        "leader" => format!("who leads {topic}"),
        a => format!("the {a} of {topic}"),
    }
}

static ANSWER_JUNK: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(?i:answer:\s*)|\s*\[\d+\]").unwrap());
static NUM: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\d[\d,.]*\d|\d").unwrap());

const NOT_NAMES: [&str; 22] = [
    "The", "A", "An", "It", "Its", "In", "On", "At", "He", "She", "They", "His", "Her", "Their", "This", "That", "There",
    "Yes", "No", "According", "Wikipedia", "Source",
];

pub fn terms(answer: &str) -> (Vec<String>, Vec<String>) {
    let nums: Vec<String> = NUM
        .find_iter(answer)
        .map(|m| {
            m.as_str()
                .replace(',', "")
                .trim_end_matches('.')
                .to_string()
        })
        .collect();
    let names: Vec<String> = answer
        .split(|c: char| !c.is_alphanumeric() && c != '\'' && c != '-')
        .filter(|w| w.chars().next().is_some_and(char::is_uppercase) && !NOT_NAMES.contains(w))
        .map(fold)
        .collect();
    (nums, names)
}

pub fn grounded(answer: &str, sources: &str) -> (bool, String) {
    let (nums, names) = terms(answer);
    let hay = fold(sources).replace(',', "");
    let hay_words: HashSet<&str> = hay.split(|c: char| !c.is_alphanumeric() && c != '\'' && c != '-').collect();
    let num_hit = nums.iter().filter(|n| hay.contains(String::as_str(n))).count();
    let name_hit = names.iter().filter(|n| hay_words.contains(String::as_str(n))).count();
    let total = nums.len() + names.len();
    let hit = num_hit + name_hit;
    let ok = total == 0 || (hit * 2 >= total && (nums.is_empty() || num_hit > 0) && (names.is_empty() || name_hit > 0));
    (ok, format!("{hit}/{total} names and numbers found in sources ({num_hit}/{} numbers)", nums.len()))
}

pub fn echoes(answer: &str, topic: &str, hits: &[Hit]) -> bool {
    let a = fold(answer.trim_end_matches(['.', '!']));
    a == fold(topic) || hits.iter().any(|h| a == fold(&h.lead.title) || a == fold(base_title(&h.lead.title)))
}

fn clean_answer(out: &str) -> String {
    let line = out.trim().lines().find(|l| !l.trim().is_empty()).unwrap_or("").trim();
    shorten(&ANSWER_JUNK.replace_all(line, ""))
}

fn source_of<'a>(answer: &str, hits: &'a [Hit]) -> &'a Lead {
    let (nums, names) = terms(answer);
    hits.iter()
        .enumerate()
        .max_by_key(|(i, h)| {
            let hay = fold(&context(*i, &h.lead)).replace(',', "");
            let n = nums.iter().chain(names.iter()).filter(|t| hay.contains(String::as_str(t))).count();
            (n, std::cmp::Reverse(*i))
        })
        .map(|(_, h)| &h.lead)
        .unwrap_or(&hits[0].lead)
}

fn rules_answer(hits: &[Hit], aspect: &str) -> Result<String> {
    let h = hits.iter().find(|h| h.strong).ok_or_else(|| anyhow!("No Wikipedia article found"))?;
    let (a, src) = answer(&h.lead, aspect);
    trace!("answered by rules from {} ({src})", h.lead.title);
    if a.is_empty() {
        bail!("Wikipedia article {:?} has no summary", h.lead.title);
    }
    Ok(format!("{a} ({src}: {})", h.lead.title))
}

static SOURCE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\((?:Wikipedia|Wikidata|GeoNames): ([^()]*(?:\([^()]*\))?)\)$").unwrap()
});

pub fn url(title: &str) -> String {
    let mut out = String::from("https://en.wikipedia.org/wiki/");
    for b in title.replace(' ', "_").bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~(),'!*:".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

pub fn display(result: &str) -> String {
    match SOURCE.captures(result.trim_end()) {
        Some(c) => format!("{result}\n{}", url(&c[1])),
        None => result.to_string(),
    }
}

pub fn finish(
    output: &str,
    question: &str,
    generate: super::Gen,
    hints: &crate::Hints,
) -> Result<String> {
    let (topic, aspect) = parse(output)?;
    trace!("query: topic {topic:?}, aspect {aspect}");
    let hits = gather(&topic, &aspect, hints)?;
    if hits.is_empty() {
        bail!("No Wikipedia article for {topic:?}");
    }
    if let Some((a, src, title)) = direct(&hits, &topic, &aspect) {
        trace!("tier {}: {src} answer from {title}, model skipped", if src == "Wikipedia" { 2 } else { 1 });
        return Ok(format!("{a} ({src}: {title})"));
    }
    trace!("tier 3: no sure article answers {aspect} directly, asking the answer model");
    let t = std::time::Instant::now();
    let user = prompt(if question.trim().is_empty() { &topic } else { question }, &topic, &aspect, &hits);
    trace!("prompt built: {} chars ({})", user.len(), trace::human(t.elapsed()));
    let out = match generate(&user) {
        Ok(o) => o,
        Err(e) => {
            trace!("answer model unavailable ({e:#}): falling back to rules");
            return rules_answer(&hits, &aspect);
        }
    };
    let a = clean_answer(&out);
    if a.is_empty() || fold(&a).trim_end_matches('.').starts_with("unknown") {
        trace!("answer model: sources don't answer it");
        bail!("Wikipedia doesn't answer that directly. Ask your assistant instead");
    }
    if echoes(&a, &topic, &hits) {
        trace!("answer only repeats a title or the topic → reject");
        bail!("Couldn't find a clear answer on Wikipedia. Ask your assistant instead");
    }
    let (ok, why) = grounded(&a, &user);
    trace!("grounding: {why} → {}", if ok { "pass" } else { "reject" });
    if !ok {
        bail!("Couldn't back that answer with Wikipedia. Ask your assistant instead");
    }
    let src = source_of(&a, &hits);
    Ok(format!("{a} (Wikipedia: {})", src.title))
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
        assert_eq!(fp("latitude of tokyo"), "fact(tokyo; coordinates)");
        assert_eq!(fp("who was marie curie married to"), "fact(marie curie; spouse)");
        assert_eq!(fp("who is the wife of barack obama"), "fact(barack obama; spouse)");
        assert_eq!(fp("elevation of denver"), "fact(denver; elevation)");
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
        assert_eq!(parse("fact(Tokyo; latitude)").unwrap(), ("Tokyo".into(), "coordinates".into()));
        assert_eq!(parse("fact(Marie Curie; date of birth)").unwrap(), ("Marie Curie".into(), "born".into()));
        assert_eq!(parse("fact(x; favourite colour)").unwrap().1, "favourite colour");
        assert!(parse("fact(x; Weird!)").is_err());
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
            Lead { title: "Dracula (2025 French film)".into(), lead: "Dracula is a 2025 film.".into(), rank: 40, ..Default::default() },
            Lead { title: "Dracula".into(), lead: "Dracula is an 1897 novel.".into(), rank: 60, ..Default::default() },
            Lead { title: "Mercury".into(), lead: "Mercury most commonly refers to:\nMercury (planet), the closest planet to the Sun".into(), rank: 1, ..Default::default() },
        ];
        let (s, n) = Store::build(&d, leads.into_iter()).unwrap();
        assert_eq!(n, 10);
        assert_eq!(s.find("dracula").unwrap().map(|l| l.title).unwrap_or_default(), "Dracula");
        let t = |q: &str| s.find(q).unwrap().map(|l| l.title).unwrap_or_default();
        assert_eq!(t("australia"), "Australia");
        assert_eq!(t("Mercury"), "Mercury (planet)");
        assert_eq!(t("beatles"), "The Beatles");
        assert_eq!(t("the beatles"), "The Beatles");
        assert_eq!(t("zanzibar"), "");
        let titles = |v: Vec<Lead>| v.into_iter().map(|l| l.title).collect::<Vec<_>>();
        assert_eq!(titles(s.exact("mercury").unwrap()), vec!["Mercury (planet)", "Mercury (element)"]);
        assert_eq!(titles(s.by_title("einstein").unwrap()), vec!["Albert Einstein"]);
        assert!(s.by_title("war and peace").unwrap().is_empty());
        assert_eq!(titles(s.fuzzy("austrlia").unwrap()), vec!["Australia"]);
        assert_eq!(titles(s.fuzzy("beatels").unwrap()), vec!["The Beatles"]);
        assert!(s.fuzzy("zanzibar").unwrap().is_empty());
        let b = s.bm25("sydney", "capital", 3).unwrap();
        assert_eq!(b.first().map(|(l, _)| l.title.as_str()), Some("Australia"));
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn grounding_needs_half_and_a_number() {
        let src = "[1] Australia\nFacts: capital: Canberra; population: 27,614,411\nAustralia is a country.";
        assert!(grounded("The capital of Australia is Canberra.", src).0);
        assert!(grounded("Australia has 27,614,411 people.", src).0);
        assert!(!grounded("Australia has 31,000,000 people.", src).0);
        assert!(!grounded("The capital is Sydney, founded by James Cook.", src).0);
        assert!(grounded("It is a country.", src).0);
        assert!(!grounded("Einstein had 2 children.", "[1] Tito Topin\nTopin wrote 2 novels.").0);
    }

    #[test]
    fn budget_stops_at_first_answering_source() {
        let h = |t: &str, lead: &str, data: &[(&str, &str)], strong: bool| Hit {
            lead: Lead { title: t.into(), lead: lead.into(), data: data.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(), ..Default::default() },
            how: String::new(),
            strong,
        };
        let titles = |v: Vec<Hit>| v.into_iter().map(|h| h.lead.title).collect::<Vec<_>>();
        let pele = vec![h("Pelé", "Pelé was a Brazilian footballer.", &[], true), h("Abedi Pele", "Abedi Pele is a Ghanaian footballer.", &[], false)];
        assert_eq!(titles(budget(pele, "who")), vec!["Pelé"]);
        let gb = vec![
            h("Great Britain", "Great Britain is an island.", &[("country", "United Kingdom")], true),
            h("United Kingdom", "The UK is a country.", &[("capital", "London")], true),
            h("SS Great Britain", "A ship.", &[], false),
        ];
        assert_eq!(titles(budget(gb, "capital")), vec!["Great Britain", "United Kingdom"]);
        let weak = vec![h("A", "Nothing here.", &[], false), h("B", "Its capital is X.", &[], false), h("C", "c", &[], false)];
        assert_eq!(budget(weak, "capital").len(), 3);
    }

    #[test]
    fn tiers_answer_without_the_model() {
        let h = |t: &str, lead: &str, data: &[(&str, &str)], how: &str, strong: bool| Hit {
            lead: Lead { title: t.into(), lead: lead.into(), data: data.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(), ..Default::default() },
            how: how.into(),
            strong,
        };
        let gb = vec![
            h("Great Britain", "Great Britain is an island.", &[("country", "United Kingdom")], "exact title", true),
            h("United Kingdom", "The UK is a country.", &[("capital", "London")], "linked", true),
        ];
        assert_eq!(direct(&gb, "great britain", "capital").map(|d| (d.0, d.1)), Some(("The capital of United Kingdom is London.".into(), "Wikidata")));
        let godiva = vec![h("Lady Godiva", "Lady Godiva was an English noblewoman. She rode naked.", &[], "exact title", true)];
        assert_eq!(direct(&godiva, "lady godiva", "who").map(|d| d.0), Some("Lady Godiva was an English noblewoman.".into()));
        let eiffel = vec![h("Eiffel Tower", "The Eiffel Tower is a tower. It was constructed from 1887 to 1889.", &[], "exact title", true)];
        assert_eq!(direct(&eiffel, "eiffel tower", "built").map(|d| d.0), Some("It was constructed from 1887 to 1889.".into()));
        let api = vec![h("Wardenclyffe Tower", "Wardenclyffe Tower was a station.", &[], "wikipedia api", true)];
        assert!(direct(&api, "nikola tesla the inventor", "who").is_none());
        let noise = vec![h("Abedi Pele", "Abedi Pele is a footballer.", &[], "bm25 40.0", false)];
        assert!(direct(&noise, "pele", "who").is_none());
        let nothing = vec![h("Great Britain", "Great Britain is an island.", &[], "exact title", true)];
        assert!(direct(&nothing, "great britain", "capital").is_none());
    }

    #[test]
    fn formats_open_wikidata_values() {
        let b = |dt: &str, v: &str, unit: Option<&str>| {
            let mut j = serde_json::json!({ "val": { "type": "literal", "datatype": dt, "value": v } });
            if let Some(u) = unit {
                j["unitLabel"] = serde_json::json!({ "value": u });
            }
            j
        };
        assert_eq!(prop_value(&b("http://www.opengis.net/ont/geosparql#wktLiteral", "Point(139.6917 35.6895)", None)).as_deref(), Some("35.69° N, 139.69° E"));
        assert_eq!(prop_value(&b("http://www.opengis.net/ont/geosparql#wktLiteral", "Point(-74.006 -40.7)", None)).as_deref(), Some("40.70° S, 74.01° W"));
        assert_eq!(prop_value(&b("http://www.w3.org/2001/XMLSchema#decimal", "+8848.86", Some("metre"))).as_deref(), Some("8848.86 m"));
        assert_eq!(prop_value(&b("http://www.w3.org/2001/XMLSchema#decimal", "+161000", Some("1"))).as_deref(), Some("161,000"));
        assert_eq!(prop_value(&b("http://www.w3.org/2001/XMLSchema#decimal", "+4121200000000", Some("euro"))).as_deref(), Some("4.12 trillion EUR"));
        assert_eq!(prop_value(&b("http://www.w3.org/2001/XMLSchema#decimal", "+1609", Some("metre"))).as_deref(), Some("1,609 m"));
    }

    #[test]
    fn open_aspects_use_their_own_cue_words() {
        let l = Lead { title: "Marie Curie".into(), lead: "Marie Curie was a physicist. She married Pierre Curie in 1895.".into(), ..Default::default() };
        assert_eq!(sentence(&l, "spouse"), ("She married Pierre Curie in 1895.".into(), true));
    }

    #[test]
    fn links_the_source_article() {
        assert_eq!(url("Pelé"), "https://en.wikipedia.org/wiki/Pel%C3%A9");
        assert_eq!(url("Mercury (planet)"), "https://en.wikipedia.org/wiki/Mercury_(planet)");
        assert_eq!(url("AT&T"), "https://en.wikipedia.org/wiki/AT%26T");
        assert_eq!(
            display("It is red. (Wikipedia: Mars (planet))"),
            "It is red. (Wikipedia: Mars (planet))\nhttps://en.wikipedia.org/wiki/Mars_(planet)"
        );
        assert_eq!(display("The capital is London. (Wikidata: United Kingdom)").lines().nth(1), Some("https://en.wikipedia.org/wiki/United_Kingdom"));
        assert_eq!(display("no source"), "no source");
    }

    #[test]
    fn rejects_bare_title_echo() {
        let h = |t: &str| Hit { lead: Lead { title: t.into(), ..Default::default() }, how: String::new(), strong: true };
        let hits = vec![h("Ayun Stream"), h("Hypatia")];
        assert!(echoes("Ayun Stream", "waterfal", &hits));
        assert!(echoes("Hypatia of Alexandria.", "hypatia of alexandria", &hits));
        assert!(!echoes("A Brazilian footballer.", "pele", &hits));
        assert!(!echoes("London", "great britain", &hits));
    }

    #[test]
    fn keeps_pages_about_the_topic() {
        let l = |t: &str, d: &str| Lead { title: t.into(), lead: d.into(), ..Default::default() };
        assert!(about(&l("Waterfall", "A waterfall is a point in a river."), "waterfall"));
        assert!(!about(&l("High Sheriff of Lancashire", "An office in Lancashire."), "waterfall"));
        assert!(about(&l("Zaha Hadid", "Partner Patrik Schumacher led the firm."), "zaha hadid's partner patrik schumacher"));
    }

    #[test]
    fn cleans_model_answers() {
        assert_eq!(clean_answer("Answer: London is the capital [2].\nmore"), "London is the capital.");
        assert_eq!(clean_answer("  \nunknown"), "unknown");
    }
}
