//! Keep only edition evidence used by the pair resolver. It must see the
//! same metadata before publication as it will see during reconciliation.
use super::*;
use std::{collections::BTreeSet, io::Read, path::Path};

pub(in crate::http::web::uploads) fn evidence(root: &Path, tracks: &[Track]) -> Api<Value> {
    let first = tracks.first().ok_or(INVALID)?;
    let mut data = if first.mime == "application/epub+zip" {
        epub(catalog::open(root, &first.rel).map_err(|_| INVALID)?).map_err(|_| INVALID)?
    } else {
        audio(root, tracks).map_err(|_| INVALID)?
    };
    if tracks
        .iter()
        .any(|t| [&t.album, &t.title].iter().any(|v| abridged(v)))
        || data["subtitle"].as_str().is_some_and(abridged)
    {
        data["abridged"] = json!(true);
    }
    Ok(data)
}

fn abridged(s: &str) -> bool {
    s.split(|c: char| !c.is_alphabetic())
        .any(|part| part.eq_ignore_ascii_case("abridged"))
}

// Preserve contradictory language tags. A bilingual book must not
// become a confident match merely because one tag happened to come last.
fn language(data: &mut Value, languages: BTreeSet<String>) {
    if languages.len() > 1 {
        data["language"] = json!("mul");
        data["languages"] = json!(languages);
    } else if let Some(single) = languages.first() {
        data["language"] = json!(single);
    }
}

fn audio(root: &Path, tracks: &[Track]) -> anyhow::Result<Value> {
    use lofty::{
        config::ParseOptions,
        file::{FileType, TaggedFileExt},
        probe::Probe,
        tag::ItemKey,
    };
    let mut data = json!({});
    let mut languages = BTreeSet::new();
    for t in tracks {
        let ty = if t.mime == "audio/mpeg" {
            FileType::Mpeg
        } else {
            FileType::Mp4
        };
        let tagged = Probe::with_file_type(catalog::open(root, &t.rel)?, ty)
            .options(
                ParseOptions::new()
                    .read_cover_art(false)
                    .read_properties(false),
            )
            .read()?;
        if let Some(tag) = tagged.primary_tag().or_else(|| tagged.first_tag()) {
            if let Some(value) = tag
                .get_string(ItemKey::Language)
                .map(str::trim)
                .filter(|x| !x.is_empty())
            {
                languages.insert(value.chars().take(512).collect::<String>().to_lowercase());
            }
            if let Some(value) = tag
                .get_string(ItemKey::TrackSubtitle)
                .map(str::trim)
                .filter(|x| !x.is_empty())
                && (data["subtitle"].is_null() || abridged(value))
            {
                data["subtitle"] = json!(value.chars().take(512).collect::<String>());
            }
        }
    }
    language(&mut data, languages);
    Ok(data)
}

fn epub(file: File) -> anyhow::Result<Value> {
    let mut zip = zip::ZipArchive::new(file)?;
    let mut read = |name: &str| -> anyhow::Result<String> {
        let mut text = String::new();
        zip.by_name(name)?
            .take(2_097_153)
            .read_to_string(&mut text)?;
        anyhow::ensure!(text.len() <= 2_097_152, "oversize metadata");
        Ok(text)
    };
    let container = read("META-INF/container.xml")?;
    let xml = roxmltree::Document::parse(&container)?;
    let path = xml
        .descendants()
        .find(|n| n.has_tag_name("rootfile"))
        .and_then(|n| n.attribute("full-path"))
        .ok_or_else(|| anyhow::anyhow!("missing package"))?;
    let package = read(path)?;
    let doc = roxmltree::Document::parse(&package)?;
    let mut data = json!({});
    let mut series = None;
    let mut sequence = None;
    let Some(meta) = doc.descendants().find(|n| n.has_tag_name("metadata")) else {
        return Ok(data);
    };
    let field = |s: &str| s.trim().chars().take(512).collect::<String>();
    let mut languages = BTreeSet::new();
    let mut translator_names = BTreeSet::new();
    let mut translators = HashSet::new();
    let mut subtitles = HashSet::new();
    for n in meta.children().filter(|n| n.has_tag_name("meta")) {
        let value = n
            .attribute("content")
            .or_else(|| n.text())
            .map(str::trim)
            .unwrap_or_default();
        let target = n.attribute("refines").and_then(|v| v.strip_prefix('#'));
        match n.attribute("property").or_else(|| n.attribute("name")) {
            Some("belongs-to-collection" | "calibre:series") => series = Some(field(value)),
            Some("group-position" | "calibre:series_index") => sequence = Some(field(value)),
            Some("role") if value == "trl" => translators.extend(target),
            Some("title-type") if value == "subtitle" => subtitles.extend(target),
            _ => {}
        }
    }
    for n in meta.children().filter(|n| n.is_element()) {
        let Some(value) = n.text().map(str::trim).filter(|s| !s.is_empty()) else {
            continue;
        };
        if n.has_tag_name("language") {
            languages.insert(field(value).to_lowercase());
        }
        if n.has_tag_name("title") {
            if abridged(value) {
                data["abridged"] = json!(true)
            }
            if n.attribute("id").is_some_and(|id| subtitles.contains(id)) {
                data["subtitle"] = json!(field(value));
            }
        }
        if (n.has_tag_name("contributor") || n.has_tag_name("creator"))
            && (n
                .attributes()
                .any(|a| a.name() == "role" && a.value() == "trl")
                || n.attribute("id").is_some_and(|id| translators.contains(id)))
        {
            translator_names.insert(field(value));
        }
    }
    language(&mut data, languages);
    if !translator_names.is_empty() {
        data["translator"] = json!(field(
            &translator_names.into_iter().collect::<Vec<_>>().join(", ")
        ));
    }
    if let Some(name) = series {
        data["series"] = json!([{"name":name,"sequence":sequence}]);
    }
    Ok(data)
}
