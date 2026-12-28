//! "Book's own" is a hint to the local font picker. Never serve a publisher
//! stylesheet, @font-face, URL or markup. A missing hint must not affect text.
use super::*;
use roxmltree::Node;

fn names(style: &str) -> Option<String> {
    let list = style
        .split(';')
        .filter_map(|decl| {
            let (k, v) = decl.split_once(':')?;
            k.trim()
                .eq_ignore_ascii_case("font-family")
                .then_some(v.trim())
        })
        .next_back()?;
    let mut families = Vec::new();
    for family in list.trim_end_matches("!important").split(',').take(5) {
        let name = family.trim().trim_matches(['\'', '"']).trim();
        if name.is_empty()
            || name.len() > 80
            || !name
                .chars()
                .all(|c| c.is_alphanumeric() || matches!(c, ' ' | '-' | '_'))
        {
            continue;
        }
        match name.to_ascii_lowercase().as_str() {
            "inherit" | "initial" | "revert" | "unset" => continue,
            "serif" | "sans-serif" | "monospace" | "system-ui" | "cursive" | "fantasy" => {
                families.push(name.to_ascii_lowercase());
                return Some(families.join(", "));
            }
            _ => families.push(format!("\"{name}\"")),
        }
    }
    if families.is_empty() {
        return None;
    }
    families.push("serif".into());
    Some(families.join(", "))
}

fn selector_matches(n: Node<'_, '_>) -> impl Fn(&str) -> bool {
    let tag = n.tag_name().name();
    let classes: Vec<_> = n
        .attribute("class")
        .unwrap_or_default()
        .split_ascii_whitespace()
        .take(12)
        .collect();
    move |selector| match selector.split_once('.') {
        Some((kind, class)) => (kind.is_empty() || kind == tag) && classes.contains(&class),
        None => selector == tag,
    }
}

// Look only at simple body and paragraph rules. This is deliberately not
// a stylesheet interpreter. Limit expanded work independently of the EPUB.
pub(super) fn family(
    doc: &Document<'_>,
    body: Node<'_, '_>,
    file: &str,
    zip: &mut ZipArchive<File>,
) -> Option<String> {
    let para = body.descendants().find(|n| n.has_tag_name("p"));
    if let Some(name) = para.and_then(|p| p.attribute("style")).and_then(names) {
        return Some(name);
    }
    let paragraph_rule = para.map(selector_matches);
    let body_rule = selector_matches(body);
    let mut paragraph = None;
    let mut page = None;
    for node in doc
        .descendants()
        .filter(|n| n.has_tag_name("style") || n.has_tag_name("link"))
        .take(4)
    {
        let bytes;
        let css = if node.has_tag_name("style") {
            node.text().unwrap_or_default()
        } else {
            if !node
                .attribute("rel")
                .is_some_and(|v| v.eq_ignore_ascii_case("stylesheet"))
            {
                continue;
            }
            let Some(path) = node.attribute("href").and_then(|name| link(file, name)) else {
                continue;
            };
            if !path.to_ascii_lowercase().ends_with(".css") {
                continue;
            }
            let Ok(data) = entry(zip, &path, 128 * 1024) else {
                continue;
            };
            bytes = data;
            std::str::from_utf8(&bytes).unwrap_or_default()
        };
        for rule in css.split('}').take(1024) {
            let Some((selectors, style)) = rule.split_once('{') else {
                continue;
            };
            let Some(face) = names(style) else { continue };
            for part in selectors
                .rsplit("*/")
                .next()
                .unwrap_or("")
                .split(',')
                .take(16)
            {
                let selector = part.trim();
                if paragraph_rule.as_ref().is_some_and(|rule| rule(selector)) {
                    paragraph = Some(face.clone());
                } else if body_rule(selector) || selector == "html" {
                    page = Some(face.clone());
                }
            }
        }
    }
    paragraph
        .or_else(|| body.attribute("style").and_then(names))
        .or(page)
}

#[test]
fn only_plain_font_names_and_generic_fallbacks_cross_into_the_reader() {
    assert_eq!(
        names("color:red; font-family: 'Atkinson Hyperlegible Next', sans-serif !important;")
            .as_deref(),
        Some("\"Atkinson Hyperlegible Next\", sans-serif")
    );
    assert_eq!(
        names("font-family:Georgia").as_deref(),
        Some("\"Georgia\", serif")
    );
    for rejected in [
        "src:url(other)",
        "font-family:url(//host)",
        "font-family:var(--color)",
        "font-family:inherit",
        "font-family:'</style>'",
    ] {
        assert_eq!(names(rejected), None);
    }
}

#[test]
fn a_chapter_may_prefer_an_installed_family_from_a_local_sheet() {
    use std::io::Write;
    let mut f = tempfile::tempfile().unwrap();
    let mut out = zip::ZipWriter::new(&mut f);
    out.start_file("text.css", zip::write::SimpleFileOptions::default())
        .unwrap();
    out.write_all(b"@font-face{font-family:Unknown;src:url(https://example.org/font)} body{font-family:Arial} p.body{font-family:Literata,serif} p.other{font-family:Other}").unwrap();
    out.finish().unwrap();
    let doc=xml(r#"<html><head><link rel="stylesheet" href="../text.css"/><link rel="stylesheet" href="https://example.org/a.css"/></head><body><p class="body">One.</p></body></html>"#).unwrap();
    let body = doc.descendants().find(|n| n.has_tag_name("body")).unwrap();
    assert_eq!(
        family(
            &doc,
            body,
            "chapter/one.xhtml",
            &mut ZipArchive::new(f).unwrap()
        )
        .as_deref(),
        Some("\"Literata\", serif")
    );
}
