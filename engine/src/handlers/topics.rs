use serde::{Deserialize, Deserializer, Serialize};
use std::collections::HashMap;
use std::sync::LazyLock;

const DATA: &[u8] = include_bytes!("../../data/topics.tsv.zst");
const MAX_WORDS: usize = 6;
const STOP: [&str; 34] = [
    "and",
    "or",
    "the",
    "a",
    "an",
    "of",
    "in",
    "on",
    "about",
    "news",
    "latest",
    "any",
    "also",
    "plus",
    "with",
    "from",
    "for",
    "my",
    "me",
    "i",
    "like",
    "interested",
    "topics",
    "topic",
    "places",
    "place",
    "&",
    "+",
    "-",
    "it",
    "to",
    "is",
    "are",
    "all",
];

pub struct Entry {
    pub id: String,
    pub place: bool,
    pub name: String,
    pub section: Option<String>,
    pub aliases: Vec<String>,
    labels: Vec<(String, String)>,
}

impl Entry {
    pub fn label(&self, lang: &str) -> String {
        let l = self
            .labels
            .iter()
            .find(|(k, _)| k == lang)
            .map(|(_, v)| v.as_str())
            .unwrap_or(&self.name);
        let mut c = l.chars();
        c.next()
            .map(|f| f.to_uppercase().collect::<String>() + c.as_str())
            .unwrap_or_default()
    }
}

struct Table {
    rows: Vec<Entry>,
    keys: HashMap<String, Vec<(usize, u8)>>,
}

pub fn fold(s: &str) -> String {
    s.to_lowercase()
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '+' || c == '&' {
                c
            } else {
                ' '
            }
        })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

static TABLE: LazyLock<Table> = LazyLock::new(|| {
    let raw = zstd::decode_all(DATA).unwrap_or_default();
    let src = String::from_utf8_lossy(&raw);
    let mut rows = Vec::new();
    let mut keys: HashMap<String, Vec<(usize, u8)>> = HashMap::new();
    for line in src.lines() {
        let f: Vec<&str> = line.split('\t').collect();
        if f.len() < 6 {
            continue;
        }
        let labels: Vec<(String, String)> = f[5]
            .split('|')
            .filter_map(|kv| kv.split_once('='))
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        let i = rows.len();
        let mut add = |k: &str, rank: u8| {
            let k = fold(k);
            if k.is_empty() || STOP.contains(&k.as_str()) {
                return;
            }
            let v = keys.entry(k).or_default();
            match v.iter_mut().find(|(r, _)| *r == i) {
                Some(e) => e.1 = e.1.min(rank),
                None => v.push((i, rank)),
            }
        };
        add(f[2], 0);
        let mut aliases = Vec::new();
        for a in f[4].split('|').filter(|a| !a.is_empty()) {
            match a.strip_prefix('*') {
                Some(mine) => {
                    add(mine, 1);
                    if mine.split_whitespace().count() <= 3 {
                        aliases.push(mine.to_string());
                    }
                }
                None => add(a, 3),
            }
        }
        for (_, v) in &labels {
            add(v, 2);
        }
        rows.push(Entry {
            id: f[0].to_string(),
            place: f[1] == "place",
            name: f[2].to_string(),
            section: Some(f[3].to_string()).filter(|s| !s.is_empty()),
            aliases,
            labels,
        });
    }
    for v in keys.values_mut() {
        v.sort_by_key(|&(i, r)| (r, i));
        let best = v.first().map(|x| x.1).unwrap_or(0);
        v.retain(|x| x.1 == best);
    }
    Table { rows, keys }
});

pub fn entry(id: &str) -> Option<&'static Entry> {
    TABLE.rows.iter().find(|e| e.id == id)
}

pub fn lookup(text: &str) -> Vec<&'static Entry> {
    TABLE
        .keys
        .get(&fold(text))
        .map(|v| v.iter().map(|&(i, _)| &TABLE.rows[i]).collect())
        .unwrap_or_default()
}

pub struct Piece {
    pub text: String,
    pub options: Vec<&'static Entry>,
}

pub fn split(line: &str) -> Vec<Piece> {
    let mut out = Vec::new();
    for chunk in line.split([',', ';', '/', '\n', '|']) {
        let words: Vec<String> = fold(chunk).split_whitespace().map(String::from).collect();
        let mut pending: Vec<String> = Vec::new();
        let mut i = 0;
        while i < words.len() {
            let found = (1..=MAX_WORDS.min(words.len() - i)).rev().find_map(|n| {
                let key = words[i..i + n].join(" ");
                TABLE
                    .keys
                    .get(&key)
                    .filter(|_| !STOP.contains(&key.as_str()))
                    .map(|v| (n, v))
            });
            match found {
                Some((n, v)) => {
                    flush(&mut pending, &mut out);
                    let text =
                        chunk_words(chunk, i, n).unwrap_or_else(|| words[i..i + n].join(" "));
                    out.push(Piece {
                        text,
                        options: v.iter().take(4).map(|&(r, _)| &TABLE.rows[r]).collect(),
                    });
                    i += n;
                }
                None => {
                    if !STOP.contains(&words[i].as_str()) {
                        pending.push(words[i].clone());
                    } else {
                        flush(&mut pending, &mut out);
                    }
                    i += 1;
                }
            }
        }
        flush(&mut pending, &mut out);
    }
    out
}

fn chunk_words(chunk: &str, i: usize, n: usize) -> Option<String> {
    let w: Vec<&str> = chunk.split_whitespace().collect();
    (w.len() >= i + n).then(|| w[i..i + n].join(" "))
}

fn flush(pending: &mut Vec<String>, out: &mut Vec<Piece>) {
    if !pending.is_empty() {
        out.push(Piece {
            text: pending.join(" "),
            options: Vec::new(),
        });
        pending.clear();
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Topic {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub place: bool,
}

impl Topic {
    pub fn known(e: &Entry) -> Self {
        Topic {
            name: e.name.clone(),
            id: Some(e.id.clone()),
            query: None,
            place: e.place,
        }
    }

    pub fn custom(name: &str, query: Option<String>, place: bool) -> Self {
        Topic {
            name: name.trim().to_string(),
            id: None,
            query: query.filter(|q| !q.trim().is_empty()),
            place,
        }
    }

    pub fn entry(&self) -> Option<&'static Entry> {
        self.id.as_deref().and_then(entry)
    }

    pub fn same(&self, o: &Topic) -> bool {
        match (&self.id, &o.id) {
            (Some(a), Some(b)) => a == b,
            _ => self.name.eq_ignore_ascii_case(&o.name),
        }
    }
}

pub fn plain(line: &str) -> Vec<Topic> {
    split(line)
        .into_iter()
        .map(|p| match p.options.first() {
            Some(e) => Topic::known(e),
            None => Topic::custom(&p.text, None, false),
        })
        .collect()
}

pub fn merge(list: &mut Vec<Topic>, add: Vec<Topic>) {
    for t in add {
        if !t.name.is_empty() && !list.iter().any(|x| x.same(&t)) {
            list.push(t);
        }
    }
}

pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<Topic>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Item {
        Old(String),
        New(Topic),
    }
    let items: Vec<Item> = Vec::deserialize(d)?;
    let mut out = Vec::new();
    for it in items {
        match it {
            Item::Old(s) => merge(&mut out, plain(&s)),
            Item::New(t) => merge(&mut out, vec![t]),
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(v: Vec<Topic>) -> Vec<String> {
        v.into_iter().map(|t| t.name).collect()
    }

    #[test]
    fn table_loads() {
        assert!(TABLE.rows.len() > 1000);
        assert_eq!(lookup("ai")[0].name, "Artificial intelligence");
        assert_eq!(lookup("EU")[0].name, "European Union");
        assert_eq!(lookup("Японія")[0].name, "Japan");
        assert_eq!(
            entry("sec:TECHNOLOGY")
                .and_then(|e| e.section.clone())
                .as_deref(),
            Some("TECHNOLOGY")
        );
        assert_eq!(lookup("tech")[0].label("de"), "Technologie");
    }

    #[test]
    fn splits_a_line_into_topics() {
        assert_eq!(
            names(plain("ai devops ukraine war chess technology")),
            vec![
                "Artificial intelligence",
                "DevOps",
                "Russian invasion of Ukraine",
                "Chess",
                "Technology"
            ]
        );
        assert_eq!(
            names(plain("EU, Japan and F1")),
            vec!["European Union", "Japan", "Formula One"]
        );
        assert_eq!(
            names(plain("news about rust and my cat zorro")),
            vec!["Rust", "cat zorro"]
        );
        assert!(plain("and the").is_empty());
    }

    #[test]
    fn reads_old_string_topics() {
        let p: Vec<Topic> = deserialize(&mut serde_json::Deserializer::from_str(
            r#"["ai devops", {"name": "Chess", "id": "wd:Q718"}, "chess"]"#,
        ))
        .unwrap();
        assert_eq!(names(p), vec!["Artificial intelligence", "DevOps", "Chess"]);
    }
}
