use super::facts::{ASPECTS, fold};

pub struct Open {
    pub name: &'static str,
    pub pid: &'static str,
    pub words: &'static [&'static str],
}

const fn open(name: &'static str, pid: &'static str, words: &'static [&'static str]) -> Open {
    Open { name, pid, words }
}

pub const OPEN: [Open; 33] = [
    open("spouse", "P26", &["spouse", "wife", "husband", "married", "marriage"]),
    open("children", "P40", &["children", "child", "kids", "son", "sons", "daughter", "daughters"]),
    open("father", "P22", &["father", "dad"]),
    open("mother", "P25", &["mother", "mom", "mum"]),
    open("occupation", "P106", &["occupation", "job", "profession", "career"]),
    open("nationality", "P27", &["nationality", "citizenship", "citizen"]),
    open("education", "P69", &["education", "educated", "studied", "alma mater", "university", "graduated"]),
    open("coordinates", "P625", &["coordinates", "latitude", "longitude", "lat", "lon", "gps"]),
    open("timezone", "P421", &["timezone", "time zone", "utc"]),
    open("highest point", "P610", &["highest point", "highest peak", "highest mountain", "tallest mountain"]),
    open("anthem", "P85", &["anthem", "national anthem"]),
    open("calling code", "P474", &["calling code", "dialing code", "phone code", "dial code"]),
    open("gdp", "P2131", &["gdp", "gross domestic product", "economy"]),
    open("elevation", "P2044", &["elevation", "altitude", "above sea level"]),
    open("architect", "P84", &["architect", "designed", "designer"]),
    open("headquarters", "P159", &["headquarters", "headquartered", "hq", "head office", "based in"]),
    open("employees", "P1128", &["employees", "employs", "staff", "workforce", "workers"]),
    open("industry", "P452", &["industry", "sector", "business"]),
    open("revenue", "P2139", &["revenue", "sales", "turnover"]),
    open("director", "P57", &["director", "directed"]),
    open("cast", "P161", &["cast", "starring", "stars", "actors", "starred"]),
    open("genre", "P136", &["genre", "kind of", "style"]),
    open("duration", "P2047", &["duration", "runtime", "running time", "minutes long", "length"]),
    open("publisher", "P123", &["publisher", "published by"]),
    open("conservation status", "P141", &["conservation status", "endangered", "extinct", "least concern", "vulnerable"]),
    open("religion", "P140", &["religion", "religious", "faith"]),
    open("motto", "P1451", &["motto"]),
    open("website", "P856", &["website", "official site", "web site", "url"]),
    open("continent", "P30", &["continent"]),
    open("borders", "P47", &["borders", "bordering", "neighbours", "neighbors", "neighbouring", "neighboring"]),
    open("awards", "P166", &["awards", "award", "prizes", "prize", "won"]),
    open("notable work", "P800", &["notable work", "best known work", "famous work", "known for"]),
    open("death toll", "P1120", &["death toll", "deaths", "casualties", "killed", "died"]),
];

const SAME: [(&str, &[&str]); 16] = [
    ("who", &["bio", "biography", "who is", "person", "identity"]),
    ("what", &["definition", "meaning", "what is", "description", "explanation"]),
    ("capital", &["capital city", "capital"]),
    ("population", &["inhabitants", "people", "population size", "number of people", "residents"]),
    ("born", &["birth", "birthday", "birth date", "date of birth", "birthplace", "place of birth", "age"]),
    ("died", &["death", "date of death", "death date", "place of death"]),
    ("built", &["construction", "constructed", "built date", "construction date", "opened", "completed"]),
    ("founded", &["founder", "founders", "founding", "founding date", "established", "inception", "creation"]),
    ("location", &["where", "place", "located", "country", "region", "situated"]),
    ("height", &["tall", "tallness", "how tall", "height in meters"]),
    ("area", &["size", "surface", "surface area", "square kilometres", "square km", "land area"]),
    ("author", &["writer", "written by", "wrote", "creator"]),
    ("language", &["languages", "official language", "spoken language", "official languages"]),
    ("currency", &["money", "currencies"]),
    ("leader", &["president", "prime minister", "head of state", "head of government", "ceo", "ruler", "king", "queen", "mayor", "chancellor", "chief executive"]),
    ("date", &["when", "year", "release date", "released", "happened", "time"]),
];

pub fn canon(aspect: &str) -> String {
    let a = fold(aspect).trim().to_string();
    if ASPECTS.contains(&a.as_str()) {
        return a;
    }
    for (c, words) in SAME {
        if words.contains(&a.as_str()) {
            return c.to_string();
        }
    }
    if let Some(o) = OPEN.iter().find(|o| o.name == a || o.words.contains(&a.as_str())) {
        return o.name.to_string();
    }
    a
}

pub fn find(aspect: &str) -> Option<&'static Open> {
    OPEN.iter().find(|o| o.name == aspect)
}

pub fn is_fixed(aspect: &str) -> bool {
    ASPECTS.contains(&aspect)
}

pub fn open_cues(aspect: &str) -> Vec<String> {
    let mut out: Vec<String> = find(aspect).map(|o| o.words.iter().map(|w| w.to_string()).collect()).unwrap_or_default();
    for w in aspect.split_whitespace().filter(|w| w.len() >= 3 && !matches!(*w, "the" | "and" | "for" | "how")) {
        if !out.iter().any(|o| o == w) {
            out.push(w.to_string());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folds_synonyms_to_one_name() {
        assert_eq!(canon("date of birth"), "born");
        assert_eq!(canon("Birthday"), "born");
        assert_eq!(canon("president"), "leader");
        assert_eq!(canon("latitude"), "coordinates");
        assert_eq!(canon("wife"), "spouse");
        assert_eq!(canon("capital"), "capital");
        assert_eq!(canon("favourite colour"), "favourite colour");
    }

    #[test]
    fn open_aspects_bring_their_cue_words() {
        assert!(open_cues("spouse").contains(&"married".to_string()));
        assert_eq!(open_cues("favourite colour"), vec!["favourite", "colour"]);
    }
}
