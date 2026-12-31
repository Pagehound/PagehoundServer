//! The same conservative identity test is used at upload review and during
//! reconciliation. This identifies a candidate for analysis, never a timing map.
use super::*;
use std::collections::{BTreeMap, BTreeSet};

fn normalize(s: &str) -> String {
    s.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
        .replace(['’', '‘'], "'")
        .replace(['–', '—', '‑'], "-")
}

fn text(v: &Value) -> String {
    match v {
        Value::Number(n) => n.to_string(),
        Value::String(s) => normalize(s),
        _ => String::new(),
    }
}

fn compatible(left: &str, right: &str) -> bool {
    left.is_empty() || right.is_empty() || left == right
}

// EPUBs carry language codes and audiobook tags carry names, with or
// without a region: "en", "en-US" and "English" are one language.
fn tongue(language: &str) -> &str {
    match language.split('-').next().unwrap_or_default() {
        "english" | "eng" => "en",
        "french" | "fra" | "fre" => "fr",
        "german" | "deu" | "ger" => "de",
        "spanish" | "spa" => "es",
        "italian" | "ita" => "it",
        "portuguese" | "por" => "pt",
        "dutch" | "nld" | "dut" => "nl",
        "japanese" | "jpn" => "ja",
        "chinese" | "zho" | "chi" => "zh",
        "russian" | "rus" => "ru",
        code => code,
    }
}

fn record(slot: &mut String, evidence: String) -> Option<()> {
    if !compatible(slot, &evidence) {
        return None;
    }
    if !evidence.is_empty() {
        *slot = evidence;
    }
    Some(())
}

fn names(v: &Value, out: &mut BTreeSet<String>) -> Option<()> {
    match v {
        Value::Null => (),
        Value::Array(a) => {
            for n in a {
                names(n, out)?;
            }
        }
        Value::Object(_) => names(v.get("name")?, out)?,
        Value::String(s) if s.trim().is_empty() => (),
        Value::String(s) => {
            out.insert(normalize(s));
        }
        _ => return None,
    }
    Some(())
}

#[derive(Debug)]
pub(super) struct Evidence {
    pub(super) key: (String, String),
    language: String,
    translators: BTreeSet<String>,
    series: String,
    volumes: BTreeMap<String, String>,
    edition: String,
    subtitle: String,
}

impl Evidence {
    pub(super) fn read(title: &str, author: &str, data: &Value) -> Option<Self> {
        let title = normalize(title);
        let author = normalize(author);
        if !title.chars().any(char::is_alphanumeric)
            || !author.chars().any(char::is_alphabetic)
            || matches!(title.as_str(), "unknown" | "unknown title" | "untitled")
            || matches!(
                author.as_str(),
                "unknown"
                    | "unknown author"
                    | "various"
                    | "various authors"
                    | "various artists"
                    | "anonymous"
                    | "n/a"
                    | "none"
            )
        {
            return None;
        }
        let subtitle = text(&data["subtitle"])
            .replace("unabridged", "")
            .trim()
            .to_owned();
        let edition = text(&data["edition"]);
        let description = format!("{title} {subtitle} {edition}").replace("unabridged", "");
        if description.contains("abridg")
            || description.contains("dramatiz")
            || description.contains("dramatis")
            || ["abridged", "isAbridged", "abridgment", "abridgement"]
                .iter()
                .any(|&k| {
                    let v = &data[k];
                    !(v.is_null()
                        || v == false
                        || matches!(text(v).as_str(), "0" | "no" | "false" | "unabridged")
                        || v == "")
                })
        {
            return None;
        }
        let mut translators = BTreeSet::new();
        for k in ["translator", "translators", "translatedBy", "translation"] {
            names(&data[k], &mut translators)?;
        }
        if translators.iter().any(|n| {
            matches!(
                n.as_str(),
                "unknown" | "unknown translator" | "anonymous" | "various" | "n/a" | "yes"
            )
        }) || (description.contains("translat") && translators.is_empty())
        {
            return None;
        }
        let mut languages = BTreeSet::new();
        names(&data["language"], &mut languages)?;
        names(&data["languages"], &mut languages)?;
        if languages.len() > 1 || languages.contains("mul") {
            return None;
        }
        let language = languages
            .into_iter()
            .next()
            .unwrap_or_default()
            .replace('_', "-");
        let mut series = text(&data["seriesName"]);
        let mut volumes = BTreeMap::<String, String>::new();
        let mut volume = String::new();
        for name in ["volume", "seriesSequence", "seriesNumber"] {
            record(&mut volume, text(&data[name]))?;
        }
        let values = &data["series"];
        for (i, s) in values
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or(std::slice::from_ref(values))
            .iter()
            .enumerate()
        {
            let name = if s.is_object() {
                text(&s["name"])
            } else {
                text(s)
            };
            let mut sequence = text(&s["sequence"]);
            record(&mut sequence, text(&s["number"]))?;
            if i == 0 {
                record(&mut series, name.clone())?;
                record(&mut volume, sequence.clone())?;
            }
            if !name.is_empty() {
                record(volumes.entry(name).or_default(), sequence)?;
            }
        }
        volumes.insert(String::new(), volume);
        Some(Self {
            key: (title, author),
            language,
            translators,
            series,
            volumes,
            edition,
            subtitle,
        })
    }

    pub(super) fn agrees(&self, other: &Self) -> bool {
        self.key == other.key
            && compatible(&self.language, &other.language)
            && self.consistent(other)
    }

    // A translated classic may credit its author, its translator or both.
    // Enough to recognize a copy of a joined book, never to join one.
    pub(super) fn copies(&self, other: &Self) -> bool {
        let credit = |e: &Self| {
            let words = e.key.1.split(|c: char| !c.is_alphanumeric() && c != '\'');
            format!(
                " {} ",
                words
                    .filter(|w| !w.is_empty())
                    .collect::<Vec<_>>()
                    .join(" ")
            )
        };
        let (a, b) = (credit(self), credit(other));
        self.key.0 == other.key.0
            && (a.contains(&b) || b.contains(&a))
            && compatible(tongue(&self.language), tongue(&other.language))
            && self.consistent(other)
    }

    fn consistent(&self, other: &Self) -> bool {
        self.translators == other.translators
            && compatible(&self.series, &other.series)
            && compatible(&self.edition, &other.edition)
            && compatible(&self.subtitle, &other.subtitle)
            && self
                .volumes
                .iter()
                .all(|(slot, n)| other.volumes.get(slot).is_none_or(|m| compatible(n, m)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn copies_share_a_credit_but_never_join_on_it() {
        let book = |author, data| Evidence::read("The Iliad", author, &data).unwrap();
        let audio = book(
            "Emily Wilson - translator Homer",
            json!({"language":"English"}),
        );
        for (author, language) in [
            ("Homer", ""),
            ("Emily Wilson", "en"),
            ("emily  wilson", "en-US"),
        ] {
            let e = book(author, json!({"language":language}));
            assert!(e.copies(&audio) && audio.copies(&e), "{author}");
            assert!(!e.agrees(&audio));
        }
        for author in ["Robert Fagles", "Emily Wil", "Emily Homer"] {
            assert!(!book(author, json!({})).copies(&audio), "{author}");
        }
        assert!(!book("Homer", json!({"language":"fr"})).copies(&audio));
        assert!(!book("Homer", json!({"translator":"Robert Fagles"})).copies(&audio));
        let odyssey = Evidence::read("The Odyssey", "Homer", &json!({})).unwrap();
        assert!(!odyssey.copies(&audio));
    }
    #[test]
    fn consistent_metadata_in_both_directions() {
        let clean=Evidence::read("The  River","O’Neill",&json!({"series":[{"name":"North","sequence":"1"},{"name":"Row","sequence":"2"}],"language":"en","subtitle":"Unabridged"})).unwrap();
        let mate = Evidence::read(" the river ", "o'neill", &json!({"volume":1})).unwrap();
        assert!(clean.agrees(&mate) && mate.agrees(&clean));
        assert!(Evidence::read("The River", "O’Neill", &json!({"language":"mul"})).is_none());
        for bad in [
            json!({"language":"fr"}),
            json!({"volume":2}),
            json!({"seriesSequence":"2"}),
            json!({"series":[{"name":"South"}]}),
            json!({"series":[{"name":"North"},{"name":"Row","sequence":"3"}]}),
            json!({"subtitle":"Abridged recording"}),
            json!({"abridged":true}),
            json!({"abridged":1}),
            json!({"subtitle":"A new translation"}),
            json!({"translators":["Someone"]}),
        ] {
            assert!(
                Evidence::read("the river", "o'neill", &bad)
                    .is_none_or(|e| !clean.agrees(&e) && !e.agrees(&clean)),
                "{bad}"
            );
        }
        assert!(Evidence::read("the river", "Unknown Author", &json!({})).is_none());
        let translator =
            |n| Evidence::read("the river", "o'neill", &json!({"translator":n})).unwrap();
        assert!(!translator("First").agrees(&translator("Second")));
        assert!(translator("First").agrees(&translator("FIRST")));
    }
}
