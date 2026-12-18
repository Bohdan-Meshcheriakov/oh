use crate::config::{cache_dir, config_dir};
use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io::Read;
use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::Duration;

const MAX_WORDS: usize = 4;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Place {
    pub id: u32,
    pub name: String,
    pub admin: String,
    pub country: String,
    pub cc: String,
    pub lat: f64,
    pub lon: f64,
    pub pop: u64,
    pub tz: String,
}

impl Place {
    pub fn label(&self) -> String {
        let mut parts = vec![self.name.as_str()];
        if !self.admin.is_empty() && self.admin != self.name {
            parts.push(&self.admin);
        }
        if !self.country.is_empty() {
            parts.push(&self.country);
        }
        parts.join(", ")
    }

    pub fn imperial(&self) -> bool {
        matches!(self.cc.as_str(), "US" | "LR" | "MM")
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Home {
    Set(Place),
    Declined,
}

pub fn home_path() -> PathBuf {
    config_dir().join("location.json")
}

pub fn home() -> Option<Home> {
    let src = std::fs::read_to_string(home_path()).ok()?;
    serde_json::from_str(&src).ok()
}

pub fn home_place() -> Option<Place> {
    match home()? {
        Home::Set(p) => Some(p),
        Home::Declined => None,
    }
}

pub fn save_home(h: &Home) -> Result<()> {
    std::fs::create_dir_all(config_dir())?;
    let p = home_path();
    let tmp = p.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_string_pretty(h)?)?;
    std::fs::rename(&tmp, &p)?;
    Ok(())
}

pub fn forget_home() -> Result<bool> {
    match std::fs::remove_file(home_path()) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

pub fn fold(s: &str) -> String {
    s.to_lowercase()
        .replace(['’', '`'], "'")
        .split(|c: char| c.is_whitespace() || c == ',')
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

pub struct Index {
    places: Vec<Place>,
    by_key: HashMap<String, Vec<usize>>,
}

impl Index {
    pub fn parse(src: &str) -> Self {
        let mut places = Vec::new();
        let mut by_key: HashMap<String, Vec<usize>> = HashMap::new();
        for line in src.lines() {
            let f: Vec<&str> = line.split('\t').collect();
            if f.len() < 10 {
                continue;
            }
            let (Ok(id), Ok(lat), Ok(lon)) = (f[0].parse(), f[5].parse(), f[6].parse()) else {
                continue;
            };
            let i = places.len();
            places.push(Place {
                id,
                name: f[1].into(),
                admin: f[2].into(),
                country: f[3].into(),
                cc: f[4].into(),
                lat,
                lon,
                pop: f[7].parse().unwrap_or(0),
                tz: f[8].into(),
            });
            for k in f[9].split('|').filter(|k| !k.is_empty()) {
                let v = by_key.entry(k.to_string()).or_default();
                if v.last() != Some(&i) {
                    v.push(i);
                }
            }
        }
        for v in by_key.values_mut() {
            v.sort_by(|a, b| places[*b].pop.cmp(&places[*a].pop));
        }
        Self { places, by_key }
    }

    pub fn len(&self) -> usize {
        self.places.len()
    }

    pub fn is_empty(&self) -> bool {
        self.places.is_empty()
    }

    pub fn exact(&self, key: &str) -> Vec<&Place> {
        self.by_key.get(&fold(key)).map(|v| v.iter().map(|i| &self.places[*i]).collect()).unwrap_or_default()
    }

    pub fn search(&self, query: &str) -> Vec<&Place> {
        let q = fold(query);
        let words: Vec<&str> = q.split(' ').filter(|w| !w.is_empty()).collect();
        for k in (1..=words.len().min(MAX_WORDS)).rev() {
            let found = self.exact(&words[..k].join(" "));
            if found.is_empty() {
                continue;
            }
            let rest = &words[k..];
            if rest.is_empty() {
                return found;
            }
            let narrowed: Vec<&Place> = found
                .iter()
                .copied()
                .filter(|p| {
                    let hay = fold(&format!("{} {} {}", p.admin, p.country, p.cc));
                    rest.iter().all(|w| hay.contains(w))
                })
                .collect();
            return if narrowed.is_empty() { found } else { narrowed };
        }
        if q.chars().count() < 3 {
            return Vec::new();
        }
        let mut hits: Vec<usize> = self
            .by_key
            .iter()
            .filter(|(k, _)| k.starts_with(&q))
            .flat_map(|(_, v)| v.iter().copied())
            .collect();
        hits.sort_unstable();
        hits.dedup();
        hits.sort_by(|a, b| self.places[*b].pop.cmp(&self.places[*a].pop));
        hits.into_iter().map(|i| &self.places[i]).collect()
    }

    pub fn country_code(&self, name: &str) -> Option<String> {
        let n = fold(name);
        let n = n.strip_prefix("the ").unwrap_or(&n);
        self.places.iter().find(|p| fold(&p.country) == n).map(|p| p.cc.clone())
    }

    pub fn biggest_in_tz(&self, tz: &str) -> Option<&Place> {
        self.places.iter().filter(|p| p.tz == tz).max_by_key(|p| p.pop)
    }
}

pub fn prefer<'a>(found: &[&'a Place], home: Option<&Place>) -> Option<&'a Place> {
    let top = *found.first()?;
    if let Some(h) = home
        && let Some(local) = found.iter().find(|p| p.cc == h.cc)
        && local.pop * 20 >= top.pop
    {
        return Some(local);
    }
    Some(top)
}

pub fn data_path() -> PathBuf {
    cache_dir().join("geo").join("cities.tsv")
}

pub fn ready() -> bool {
    data_path().exists()
}

static INDEX: OnceLock<Index> = OnceLock::new();

pub fn index() -> Result<&'static Index> {
    if let Some(i) = INDEX.get() {
        return Ok(i);
    }
    let p = data_path();
    if !p.exists() {
        download()?;
    }
    let src = std::fs::read_to_string(&p).with_context(|| format!("read {}", p.display()))?;
    let idx = Index::parse(&src);
    if idx.is_empty() {
        let _ = std::fs::remove_file(&p);
        bail!("city list at {} was empty, removed it; try again", p.display());
    }
    Ok(INDEX.get_or_init(|| idx))
}

fn base_url() -> String {
    std::env::var("OH_GEONAMES_URL")
        .unwrap_or_else(|_| "https://download.geonames.org/export/dump".into())
        .trim_end_matches('/')
        .to_string()
}

fn fetch(name: &str) -> Result<Vec<u8>> {
    let url = format!("{}/{name}", base_url());
    let resp = ureq::get(&url)
        .config()
        .timeout_global(Some(Duration::from_secs(120)))
        .build()
        .call()
        .with_context(|| format!("download {url}"))?;
    let mut buf = Vec::new();
    resp.into_body().into_reader().read_to_end(&mut buf).with_context(|| format!("download {url}"))?;
    Ok(buf)
}

fn countries_path() -> PathBuf {
    cache_dir().join("geo").join("countries.tsv")
}

fn save_countries(info: &str) -> Result<()> {
    let out: String = info
        .lines()
        .filter(|l| !l.starts_with('#'))
        .filter_map(|l| {
            let f: Vec<&str> = l.split('\t').collect();
            (f.len() > 15).then(|| format!("{}\t{}\t{}\t{}\n", f[0], f[4], f[15], f[10]))
        })
        .collect();
    if out.is_empty() {
        bail!("GeoNames country list came back empty");
    }
    let p = countries_path();
    std::fs::create_dir_all(p.parent().unwrap_or(&cache_dir()))?;
    let tmp = p.with_extension("tsv.tmp");
    std::fs::write(&tmp, out)?;
    std::fs::rename(&tmp, &p)?;
    Ok(())
}

fn countries() -> String {
    let p = countries_path();
    let src = std::fs::read_to_string(&p).unwrap_or_default();
    if src.lines().next().is_some_and(|l| l.split('\t').count() >= 4) {
        return src;
    }
    if let Err(e) = fetch("countryInfo.txt").and_then(|b| save_countries(&String::from_utf8_lossy(&b))) {
        eprintln!("oh: country list: {e:#}");
        return src;
    }
    std::fs::read_to_string(&p).unwrap_or_default()
}

pub fn country_currency(cc: &str) -> Option<String> {
    countries().lines().find_map(|l| {
        let f: Vec<&str> = l.split('\t').collect();
        (f.first() == Some(&cc)).then(|| f.get(3).map(|c| c.trim().to_string())).flatten().filter(|c| c.len() == 3)
    })
}

pub fn country_languages(cc: &str) -> Vec<String> {
    countries()
        .lines()
        .find_map(|l| {
            let f: Vec<&str> = l.split('\t').collect();
            (f.first() == Some(&cc) && f.len() > 2).then(|| f[2].split(',').filter(|x| !x.is_empty()).map(String::from).collect())
        })
        .unwrap_or_default()
}

fn download() -> Result<()> {
    eprintln!("oh: downloading the GeoNames city list");
    let countries = String::from_utf8_lossy(&fetch("countryInfo.txt")?).into_owned();
    if let Err(e) = save_countries(&countries) {
        eprintln!("oh: country list: {e:#}");
    }
    let admins = String::from_utf8_lossy(&fetch("admin1CodesASCII.txt")?).into_owned();
    let zipped = fetch("cities15000.zip")?;
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(zipped)).context("open cities15000.zip")?;
    let mut cities = String::new();
    archive
        .by_name("cities15000.txt")
        .context("cities15000.txt missing in the zip")?
        .read_to_string(&mut cities)?;
    let out = build(&cities, &admins, &countries);
    if out.is_empty() {
        return Err(anyhow!("GeoNames city list came back empty"));
    }
    let p = data_path();
    std::fs::create_dir_all(p.parent().unwrap_or(&cache_dir()))?;
    let tmp = p.with_extension("tsv.tmp");
    std::fs::write(&tmp, out)?;
    std::fs::rename(&tmp, &p)?;
    Ok(())
}

fn usable_key(k: &str) -> bool {
    k.chars().count() >= 2 && !k.chars().any(|c| c.is_ascii_digit()) && !k.contains("http") && !k.contains('|')
}

pub fn build(cities: &str, admins: &str, countries: &str) -> String {
    let country: HashMap<&str, &str> = countries
        .lines()
        .filter(|l| !l.starts_with('#'))
        .filter_map(|l| {
            let f: Vec<&str> = l.split('\t').collect();
            (f.len() > 4).then(|| (f[0], f[4]))
        })
        .collect();
    let admin: HashMap<&str, &str> = admins
        .lines()
        .filter_map(|l| {
            let mut f = l.split('\t');
            Some((f.next()?, f.next()?))
        })
        .collect();
    let mut out = String::new();
    for line in cities.lines() {
        let f: Vec<&str> = line.split('\t').collect();
        if f.len() < 18 {
            continue;
        }
        let cc = f[8];
        let mut keys: Vec<String> = [f[1], f[2]]
            .into_iter()
            .chain(f[3].split(','))
            .map(fold)
            .filter(|k| usable_key(k))
            .collect();
        keys.sort();
        keys.dedup();
        let adm = admin.get(format!("{cc}.{}", f[10]).as_str()).copied().unwrap_or("");
        let ctry = country.get(cc).copied().unwrap_or(cc);
        out.push_str(&[f[0], f[1], adm, ctry, cc, f[4], f[5], f[14], f[17], &keys.join("|")].join("\t"));
        out.push('\n');
    }
    out
}

pub fn system_tz() -> Option<String> {
    if let Ok(tz) = std::env::var("TZ")
        && tz.contains('/')
    {
        return Some(tz.trim_start_matches(':').to_string());
    }
    if let Ok(link) = std::fs::read_link("/etc/localtime") {
        let s = link.to_string_lossy().to_string();
        if let Some((_, tz)) = s.split_once("zoneinfo/") {
            return Some(tz.to_string());
        }
    }
    std::fs::read_to_string("/etc/timezone").ok().map(|s| s.trim().to_string()).filter(|s| s.contains('/'))
}

#[cfg(test)]
pub mod tests {
    use super::*;

    pub const CITIES: &str = "703448\tKyiv\tKyiv\tKiev,Kyjiv,Київ,IEV\t50.45466\t30.5238\tP\tPPLC\tUA\t\t12\t\t\t\t2952301\t\t187\tEurope/Kyiv\t2024-01-01
702550\tLviv\tLviv\tLvov,Lwow,Львів\t49.83826\t24.02324\tP\tPPLA\tUA\t\t15\t\t\t\t717273\t\t296\tEurope/Kyiv\t2024-01-01
2988507\tParis\tParis\tParis,Парыж\t48.85341\t2.3488\tP\tPPLC\tFR\t\t11\t\t\t\t2138551\t\t42\tEurope/Paris\t2024-01-01
4717560\tParis\tParis\t\t33.66094\t-95.55551\tP\tPPLA2\tUS\t\tTX\t\t\t\t24782\t\t177\tAmerica/Chicago\t2024-01-01
5128581\tNew York City\tNew York City\tNew York,NYC,Nueva York\t40.71427\t-74.00597\tP\tPPL\tUS\t\tNY\t\t\t\t8804190\t\t10\tAmerica/New_York\t2024-01-01
";
    pub const ADMINS: &str = "UA.12\tKyiv City\tKyiv City\t703447\nUA.15\tLviv\tLviv\t702549\nFR.11\tÎle-de-France\tIle-de-France\t3012874\nUS.TX\tTexas\tTexas\t4736286\nUS.NY\tNew York\tNew York\t5128638\n";
    pub const COUNTRIES: &str = "#ISO\tISO3\tISO-Numeric\tfips\tCountry\nUA\tUKR\t804\tUP\tUkraine\nFR\tFRA\t250\tFR\tFrance\nUS\tUSA\t840\tUS\tUnited States\n";

    pub fn index() -> Index {
        Index::parse(&build(CITIES, ADMINS, COUNTRIES))
    }

    #[test]
    fn builds_and_finds_by_any_name() {
        let i = index();
        assert_eq!(i.len(), 5);
        assert_eq!(i.exact("kiev")[0].name, "Kyiv");
        assert_eq!(i.exact("Київ")[0].admin, "Kyiv City");
        assert_eq!(i.exact("kyiv")[0].country, "Ukraine");
    }

    #[test]
    fn search_orders_by_population_and_narrows_by_country() {
        let i = index();
        let p = i.search("paris");
        assert_eq!(p.len(), 2);
        assert_eq!(p[0].cc, "FR");
        assert_eq!(i.search("paris texas")[0].cc, "US");
        assert_eq!(i.search("Paris, United States")[0].cc, "US");
        assert_eq!(i.search("new york")[0].name, "New York City");
        assert_eq!(i.search("lvi")[0].name, "Lviv");
        assert!(i.search("atlantis").is_empty());
    }

    #[test]
    fn prefers_home_country_unless_tiny() {
        let i = index();
        let found = i.search("paris");
        let us = i.exact("new york")[0].clone();
        assert_eq!(prefer(&found, Some(&us)).unwrap().cc, "FR");
        let fr = found[0].clone();
        assert_eq!(prefer(&found, Some(&fr)).unwrap().cc, "FR");
    }

    #[test]
    fn biggest_city_in_time_zone() {
        assert_eq!(index().biggest_in_tz("Europe/Kyiv").unwrap().name, "Kyiv");
    }

    #[test]
    fn home_roundtrips_as_json() {
        let p = index().exact("lviv")[0].clone();
        let h = Home::Set(p);
        let s = serde_json::to_string(&h).unwrap();
        assert!(s.contains("\"state\":\"set\""));
        assert_eq!(serde_json::from_str::<Home>(&s).unwrap(), h);
        assert_eq!(serde_json::from_str::<Home>("{\"state\":\"declined\"}").unwrap(), Home::Declined);
    }
}
