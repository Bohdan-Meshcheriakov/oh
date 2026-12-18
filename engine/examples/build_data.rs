use anyhow::{Context, Result, bail};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::PathBuf;
use std::time::Duration;

const UA: &str = "oh/0.1 (https://github.com/Bohdan-Meshcheriakov/oh)";

const LANGS: &[(&str, &str)] = &[
    ("en", "en"), ("es", "es"), ("fr", "fr"), ("de", "de"), ("it", "it"), ("pt", "pt"), ("nl", "nl"),
    ("sv", "sv"), ("no", "nb"), ("fi", "fi"), ("pl", "pl"), ("cs", "cs"), ("sk", "sk"), ("hu", "hu"),
    ("ro", "ro"), ("bg", "bg"), ("sr", "sr"), ("sl", "sl"), ("lt", "lt"), ("lv", "lv"), ("et", "et"),
    ("el", "el"), ("tr", "tr"), ("uk", "uk"), ("ru", "ru"), ("he", "he"), ("ar", "ar"), ("hi", "hi"),
    ("bn", "bn"), ("ta", "ta"), ("te", "te"), ("ml", "ml"), ("mr", "mr"), ("gu", "gu"), ("ja", "ja"),
    ("ko", "ko"), ("zh-Hans", "zh-hans"), ("zh-Hant", "zh-hant"), ("id", "id"), ("ms", "ms"),
    ("vi", "vi"), ("th", "th"),
];

const SECTIONS: &[(&str, &str, &str, &[&str])] = &[
    ("BUSINESS", "Business", "Q4830453", &["economy, business and finance", "economy", "finance", "markets"]),
    ("TECHNOLOGY", "Technology", "Q11016", &["tech", "science and technology"]),
    ("SCIENCE", "Science", "Q336", &[]),
    ("HEALTH", "Health", "Q12147", &[]),
    ("SPORTS", "Sports", "Q349", &["sport"]),
    ("ENTERTAINMENT", "Entertainment", "Q173799", &["arts, culture, entertainment and media", "showbiz"]),
];

const IPTC_TO_SECTION: &[&str] = &[
    "economy, business and finance",
    "sport",
    "health",
    "arts, culture, entertainment and media",
    "science and technology",
];

const REGIONS: &[(&str, &str, &[&str])] = &[
    ("European Union", "Q458", &["EU"]), ("Europe", "Q46", &[]), ("Asia", "Q48", &[]), ("Africa", "Q15", &[]),
    ("North America", "Q49", &[]), ("South America", "Q18", &[]), ("Latin America", "Q12585", &[]),
    ("Middle East", "Q7204", &["Mideast"]), ("Oceania", "Q538", &[]), ("Arctic", "Q25322", &[]),
    ("Antarctica", "Q51", &[]), ("Balkans", "Q23522", &[]), ("Scandinavia", "Q21195", &[]),
    ("Central Asia", "Q27275", &[]), ("Southeast Asia", "Q11708", &[]), ("Caucasus", "Q18869", &[]),
    ("Baltic states", "Q39731", &["Baltics"]), ("NATO", "Q7184", &[]), ("United Nations", "Q1065", &["UN"]),
    ("G7", "Q1764511", &[]), ("BRICS", "Q243630", &[]),
];

const EXTRAS: &[(&str, &str, &[&str])] = &[
    ("Bitcoin", "Q131723", &["BTC"]), ("Ethereum", "Q16783523", &["ETH"]), ("Apple", "Q312", &[]),
    ("Google", "Q95", &[]), ("Microsoft", "Q2283", &[]), ("Nvidia", "Q182477", &[]), ("OpenAI", "Q21708200", &[]),
    ("Anthropic", "Q116758847", &[]), ("Tesla", "Q478214", &[]), ("SpaceX", "Q193701", &[]),
    ("Amazon", "Q3884", &[]), ("Meta", "Q380", &["Facebook"]), ("Rust", "Q575650", &["Rust programming language"]),
    ("Linux", "Q388", &[]), ("Open source", "Q39162", &["open-source software"]), ("DevOps", "Q3025536", &[]),
    ("Kubernetes", "Q22661306", &[]), ("Startups", "Q129238", &["startup"]), ("Smartphones", "Q22645", &[]),
    ("Video games", "Q7889", &["gaming", "games"]), ("Machine learning", "Q2539", &["ML"]),
    ("Formula One", "Q1968", &["F1", "Formula 1"]), ("Chess", "Q718", &[]), ("NBA", "Q155223", &[]),
    ("Champions League", "Q18756", &["UCL"]), ("Olympics", "Q5389", &["Olympic Games"]),
    ("Elections", "Q40231", &["election"]), ("Stock market", "Q475000", &["stocks"]),
    ("Real estate", "Q684740", &["housing"]), ("Cybersecurity", "Q3510521", &["infosec", "cyber security"]),
    ("Space exploration", "Q180046", &["space"]), ("Climate change", "Q125928", &["climate"]),
    ("Artificial intelligence", "Q11660", &["AI"]), ("Cryptocurrency", "Q13479982", &["crypto"]),
    ("Russian invasion of Ukraine", "Q110999040", &["war in Ukraine", "Ukraine war"]),
];

const CURRENCY_QUERY: &str = "
SELECT ?code ?item ?sym WHERE {
  ?item wdt:P498 ?code .
  ?item wdt:P31/wdt:P279* wd:Q8142 .
  FILTER NOT EXISTS { ?item wdt:P582 ?end }
  OPTIONAL { ?item wdt:P5061 ?sym }
}
";

const CURRENCY_NAMES: &[(&str, &[&str])] = &[
    ("USD", &["dollar", "dollars", "buck", "bucks", "usd", "us dollar", "us dollars", "american dollars", "долар", "долари", "доларів", "доларах", "доллар", "доллары", "долларов", "долларах", "дол"]),
    ("EUR", &["euro", "euros", "eur", "євро", "евро"]),
    ("GBP", &["pound", "pounds", "quid", "sterling", "pound sterling", "british pounds"]),
    ("JPY", &["yen"]),
    ("CNY", &["yuan", "rmb", "renminbi", "chinese yuan"]),
    ("UAH", &["hryvnia", "hryvnias", "hryvnas", "hryvnya", "uah", "грн", "гривня", "гривні", "гривень", "гривнях", "гривен", "гривны"]),
    ("RUB", &["ruble", "rubles", "rouble", "roubles", "руб", "рублей", "рубль"]),
    ("PLN", &["zloty", "zlotys", "zł", "zl"]),
    ("CHF", &["franc", "francs", "swiss francs"]),
    ("INR", &["rupee", "rupees"]),
    ("KRW", &["won"]),
];

const CURRENCY_SYMBOLS: &[(&str, &[&str])] = &[
    ("USD", &["$", "us$"]), ("EUR", &["€"]), ("GBP", &["£"]), ("JPY", &["¥", "円"]), ("CNY", &["元"]),
    ("UAH", &["₴"]), ("INR", &["₹"]), ("KRW", &["₩"]), ("RUB", &["₽"]), ("TRY", &["₺"]), ("ILS", &["₪"]),
    ("NGN", &["₦"]), ("PHP", &["₱"]), ("VND", &["₫"]), ("THB", &["฿"]), ("KZT", &["₸"]), ("GEL", &["₾"]),
    ("BRL", &["r$"]), ("CAD", &["c$", "ca$"]), ("AUD", &["a$", "au$"]), ("NZD", &["nz$"]), ("HKD", &["hk$"]),
    ("SGD", &["s$"]), ("MXN", &["mx$"]),
];

fn data_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("data")
}

fn get(url: &str) -> Result<String> {
    let mut last = None;
    for i in 0..4u64 {
        let r = ureq::get(url)
            .header("User-Agent", UA)
            .header("Accept", "application/json")
            .config()
            .timeout_global(Some(Duration::from_secs(60)))
            .build()
            .call()
            .map_err(anyhow::Error::from)
            .and_then(|r| Ok(r.into_body().with_config().limit(200 << 20).read_to_string()?));
        match r {
            Ok(s) => return Ok(s),
            Err(e) => {
                eprintln!("retry {}: {e:#}", url.chars().take(80).collect::<String>());
                last = Some(e);
                std::thread::sleep(Duration::from_secs(3 * (i + 1)));
            }
        }
    }
    Err(last.unwrap_or_else(|| anyhow::anyhow!("no tries")))
}

fn get_json(url: &str) -> Result<Value> {
    serde_json::from_str(&get(url)?).with_context(|| format!("parse {url}"))
}

fn enc(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn sparql(q: &str) -> Result<Vec<Value>> {
    let v = get_json(&format!("https://query.wikidata.org/sparql?format=json&query={}", enc(q)))?;
    Ok(v["results"]["bindings"].as_array().cloned().unwrap_or_default())
}

fn qid_of(uri: &str) -> String {
    uri.rsplit('/').next().unwrap_or(uri).to_string()
}

fn wiki_langs() -> String {
    LANGS.iter().map(|(_, v)| *v).collect::<BTreeSet<_>>().into_iter().collect::<Vec<_>>().join("|")
}

fn entities(qids: &[String]) -> Result<HashMap<String, Value>> {
    let mut out = HashMap::new();
    let langs = wiki_langs();
    for (n, batch) in qids.chunks(50).enumerate() {
        let url = format!(
            "https://www.wikidata.org/w/api.php?action=wbgetentities&format=json&props=labels|aliases&languages={langs}&ids={}",
            batch.join("|")
        );
        let d = get_json(&url)?;
        if let Some(m) = d["entities"].as_object() {
            out.extend(m.iter().map(|(k, v)| (k.clone(), v.clone())));
        }
        std::thread::sleep(Duration::from_millis(500));
        eprintln!("wikidata {}/{}", (n * 50 + batch.len()), qids.len());
    }
    Ok(out)
}

fn label<'a>(e: &'a Value, lang: &str) -> Option<&'a str> {
    e["labels"][lang]["value"].as_str()
}

fn en_aliases(e: &Value) -> Vec<String> {
    e["aliases"]["en"]
        .as_array()
        .map(|a| a.iter().filter_map(|x| x["value"].as_str().map(String::from)).collect())
        .unwrap_or_default()
}

fn clean(s: &str) -> String {
    s.replace(['\t', '|', '='], " ").split_whitespace().collect::<Vec<_>>().join(" ")
}

fn short_alias(a: &str) -> bool {
    let n = a.trim().chars().count();
    (3..=40).contains(&n) && a.split_whitespace().count() <= 3 && !a.chars().next().is_some_and(|c| c.is_ascii_digit())
}

fn upper_first(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().chain(c).collect(),
        None => String::new(),
    }
}

fn iptc() -> Result<Vec<(String, String, Option<String>)>> {
    let d = get_json("https://cv.iptc.org/newscodes/mediatopic/?lang=en-GB&format=json")?;
    let mut out = Vec::new();
    for c in d["conceptSet"].as_array().cloned().unwrap_or_default() {
        if c.get("retired").is_some_and(|r| !r.is_null() && r != false) {
            continue;
        }
        let name = c["prefLabel"]["en-GB"].as_str().unwrap_or("").trim().to_string();
        if name.is_empty() {
            continue;
        }
        let qid = c["exactMatch"]
            .as_array()
            .and_then(|m| m.iter().filter_map(|x| x.as_str()).find(|x| x.contains("wikidata.org")).map(qid_of));
        let code = c["qcode"].as_str().unwrap_or("").replace("medtop:", "iptc:");
        out.push((code, name, qid));
    }
    Ok(out)
}

fn countries() -> Result<Vec<(String, String, Option<String>)>> {
    let info = get("https://download.geonames.org/export/dump/countryInfo.txt")?;
    let rows: Vec<(String, String)> = info
        .lines()
        .filter(|l| !l.starts_with('#'))
        .filter_map(|l| {
            let f: Vec<&str> = l.split('\t').collect();
            (f.len() > 4).then(|| (f[0].to_string(), f[4].to_string()))
        })
        .collect();
    let mut by_iso: HashMap<String, String> = HashMap::new();
    for b in sparql("SELECT ?item ?iso WHERE { ?item wdt:P297 ?iso . FILTER NOT EXISTS { ?item wdt:P576 [] } }")? {
        let (Some(iso), Some(item)) = (b["iso"]["value"].as_str(), b["item"]["value"].as_str()) else { continue };
        let q = qid_of(item);
        let num = |x: &str| x.trim_start_matches('Q').parse::<u64>().unwrap_or(u64::MAX);
        let e = by_iso.entry(iso.to_string()).or_insert_with(|| q.clone());
        if num(&q) < num(e) {
            *e = q;
        }
    }
    Ok(rows.into_iter().map(|(cc, name)| { let q = by_iso.get(&cc).cloned(); (cc, name, q) }).collect())
}

struct Labels {
    labels: BTreeMap<String, String>,
    aliases: Vec<String>,
}

fn topic_labels(qids: &[String]) -> Result<HashMap<String, Labels>> {
    let ents = entities(qids)?;
    Ok(ents
        .into_iter()
        .map(|(q, e)| {
            let mut labels: BTreeMap<String, String> = LANGS
                .iter()
                .filter_map(|(k, v)| label(&e, v).map(|l| (k.to_string(), l.to_string())))
                .collect();
            if !labels.contains_key("zh-Hans")
                && let Some(z) = label(&e, "zh")
            {
                labels.insert("zh-Hans".into(), z.to_string());
            }
            (q, Labels { labels, aliases: en_aliases(&e) })
        })
        .collect())
}

fn topics() -> Result<()> {
    let topics = iptc()?;
    let ctry = countries()?;
    let mut qids: Vec<String> = topics.iter().filter_map(|t| t.2.clone()).collect();
    qids.extend(ctry.iter().filter_map(|c| c.2.clone()));
    qids.extend(REGIONS.iter().chain(EXTRAS).map(|r| r.1.to_string()));
    qids.extend(SECTIONS.iter().map(|s| s.2.to_string()));
    let qids: Vec<String> = qids.into_iter().collect::<BTreeSet<_>>().into_iter().collect();
    let lab = topic_labels(&qids)?;
    for (name, qid, _) in REGIONS.iter().chain(EXTRAS) {
        let en = lab.get(*qid).and_then(|l| l.labels.get("en")).map(String::as_str).unwrap_or("?");
        eprintln!("check {name:<32} {qid:<12} {en}");
    }
    let mut rows: Vec<String> = Vec::new();
    let mut taken: HashSet<String> = HashSet::new();
    let empty = Labels { labels: BTreeMap::new(), aliases: Vec::new() };
    let mut add = |id: &str, kind: &str, name: &str, section: &str, aliases: &[&str], qid: Option<&str>| {
        let key = name.to_lowercase();
        if !taken.insert(key.clone()) {
            return;
        }
        let l = qid.and_then(|q| lab.get(q)).unwrap_or(&empty);
        let mine: Vec<&str> = aliases.iter().copied().filter(|a| a.to_lowercase() != key).collect();
        let mut al: Vec<String> = mine.iter().map(|a| format!("*{}", clean(a))).collect();
        let mut seen: HashSet<&str> = HashSet::new();
        for a in &l.aliases {
            if short_alias(a) && a.to_lowercase() != key && !mine.contains(&a.as_str()) && seen.insert(a) {
                al.push(clean(a));
            }
        }
        let labs: Vec<String> = l
            .labels
            .iter()
            .filter(|(k, v)| k.as_str() != "en" && !v.is_empty())
            .map(|(k, v)| format!("{k}={}", clean(v)))
            .collect();
        rows.push([id, kind, &clean(name), section, &al.join("|"), &labs.join("|")].join("\t"));
    };
    for (sec, name, qid, al) in SECTIONS {
        add(&format!("sec:{sec}"), "topic", name, sec, al, Some(qid));
    }
    for (name, qid, al) in EXTRAS {
        add(&format!("wd:{qid}"), "topic", name, "", al, Some(qid));
    }
    for (name, qid, al) in REGIONS {
        add(&format!("wd:{qid}"), "place", name, "", al, Some(qid));
    }
    for (cc, name, qid) in &ctry {
        add(&format!("cc:{cc}"), "place", name, "", &[], qid.as_deref());
    }
    for (id, name, qid) in &topics {
        if IPTC_TO_SECTION.contains(&name.as_str()) {
            continue;
        }
        add(id, "topic", &upper_first(name), "", &[], qid.as_deref());
    }
    let tsv = rows.join("\n") + "\n";
    let out = data_dir().join("topics.tsv.zst");
    std::fs::write(&out, zstd::encode_all(tsv.as_bytes(), 19)?)?;
    eprintln!("{} rows -> {}", rows.len(), out.display());
    Ok(())
}

fn currencies() -> Result<()> {
    let mut items: BTreeMap<String, (BTreeSet<String>, BTreeSet<String>)> = BTreeMap::new();
    for r in sparql(CURRENCY_QUERY)? {
        let code = r["code"]["value"].as_str().unwrap_or("").to_uppercase();
        if code.chars().count() != 3 || !code.chars().all(|c| c.is_alphabetic()) {
            continue;
        }
        let qid = qid_of(r["item"]["value"].as_str().unwrap_or(""));
        let e = items.entry(code).or_default();
        e.0.insert(qid);
        if let Some(s) = r["sym"]["value"].as_str() {
            e.1.insert(s.trim().to_lowercase());
        }
    }
    let qids: Vec<String> = items.values().flat_map(|e| e.0.iter().cloned()).collect::<BTreeSet<_>>().into_iter().collect();
    let ents = entities(&qids)?;
    let mut out = Vec::new();
    for (code, (qs, syms)) in &items {
        let mut names: Vec<String> = Vec::new();
        let mut en = String::new();
        for q in qs {
            let Some(e) = ents.get(q) else { continue };
            for (_, v) in LANGS {
                if let Some(l) = label(e, v) {
                    names.push(l.to_lowercase());
                    if *v == "en" && en.is_empty() {
                        en = l.to_string();
                    }
                }
            }
            names.extend(en_aliases(e).iter().map(|a| a.to_lowercase()));
        }
        if let Some((_, extra)) = CURRENCY_NAMES.iter().find(|(c, _)| c == code) {
            names.extend(extra.iter().map(|s| s.to_string()));
        }
        let mut all: BTreeSet<String> = syms.clone();
        if let Some((_, extra)) = CURRENCY_SYMBOLS.iter().find(|(c, _)| c == code) {
            all.extend(extra.iter().map(|s| s.to_string()));
        }
        let syms: Vec<String> = all
            .into_iter()
            .filter(|s| !s.is_empty() && s.chars().count() <= 4 && s.to_lowercase() != code.to_lowercase() && s != "¢")
            .collect();
        let mut seen: HashSet<String> = HashSet::new();
        let uniq: Vec<String> = names
            .into_iter()
            .map(|n| n.trim().to_string())
            .filter(|n| !n.is_empty() && !n.contains(['|', '\t']) && n.chars().count() <= 40 && seen.insert(n.clone()))
            .collect();
        let en = if en.is_empty() { code.clone() } else { en };
        out.push(format!("{code}\t{en}\t{}\t{}", syms.join(","), uniq.join("|")));
    }
    std::fs::write(data_dir().join("currencies.tsv"), out.join("\n") + "\n")?;
    eprintln!("{} currencies", out.len());
    Ok(())
}

fn main() -> Result<()> {
    match std::env::args().nth(1).as_deref() {
        Some("topics") => topics(),
        Some("currencies") => currencies(),
        _ => bail!("usage: cargo run -p oh-engine --example build_data -- topics|currencies"),
    }
}
