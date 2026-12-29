//! A link to a footnote doesn't make its entire chapter end matter.
//! Require independent evidence from the file and reject conflicting navigation.
use super::*;
use roxmltree::Node;

const TYPE: (&str, &str) = ("http://www.idpf.org/2007/ops", "type");

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Reference,
    Continuation,
    Ancillary,
    Other,
}

fn label(s: &str) -> Kind {
    let normalized = s
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase();
    match normalized.as_str() {
        "notes" | "endnotes" | "end notes" | "textual notes" | "appendix" | "appendices"
        | "glossary" | "bibliography" | "index" => Kind::Reference,
        "genealogies" => Kind::Continuation,
        "acknowledgments"
        | "acknowledgements"
        | "copyright"
        | "colophon"
        | "about the author"
        | "about the translator" => Kind::Ancillary,
        s if s.starts_with("other books by ") || s.starts_with("also by ") => Kind::Ancillary,
        _ => Kind::Other,
    }
}

fn text(n: Node<'_, '_>) -> String {
    n.descendants()
        .filter(Node::is_text)
        .filter_map(|v| v.text())
        .collect()
}

fn navigation(labels: &mut HashMap<String, Kind>, file: &str, doc: &Document<'_>) {
    for n in doc.descendants() {
        let pair = if n.has_tag_name("content") && n.ancestors().any(|p| p.has_tag_name("navMap")) {
            n.attribute("src").zip(
                n.parent()
                    .and_then(|p| p.children().find(|v| v.has_tag_name("navLabel"))),
            )
        } else if n.has_tag_name("a")
            && n.ancestors().any(|p| {
                p.has_tag_name("nav")
                    && p.attribute(TYPE)
                        .unwrap_or("")
                        .split_whitespace()
                        .any(|v| matches!(v, "toc" | "landmarks"))
            })
        {
            n.attribute("href").map(|href| (href, n))
        } else {
            None
        };
        if let Some((href, title)) = pair
            && let Some(path) = link(file, href)
        {
            let kind = label(&text(title));
            labels
                .entry(path)
                .and_modify(|old| {
                    if *old != kind {
                        *old = Kind::Other;
                    }
                })
                .or_insert(kind);
        }
    }
}

fn classify(doc: &Document<'_>) -> Option<Kind> {
    let body = doc.descendants().find(|n| n.has_tag_name("body"))?;
    let mut children = body
        .children()
        .filter(|n| n.is_element() || n.is_text() && !n.text().unwrap_or("").trim().is_empty());
    let first = children.next()?;
    let wrapper = if first.has_tag_name("section") && children.next().is_none() {
        first
    } else {
        body
    };
    // A whole-file title must agree with the leading heading, when present.
    if body.descendants().any(|n| {
        (n != wrapper && matches!(n.tag_name().name(), "section" | "article" | "main"))
            || n.attribute("role").is_some_and(|s| {
                s.split_whitespace()
                    .any(|v| matches!(v, "doc-chapter" | "doc-epilogue" | "doc-afterword"))
            })
            || n.attribute(TYPE).is_some_and(|s| {
                s.split_whitespace()
                    .any(|v| matches!(v, "bodymatter" | "chapter" | "epilogue"))
            })
    }) {
        return None;
    }
    if body.has_attribute("hidden") || wrapper.has_attribute("hidden") {
        return None;
    }
    let mut heads = wrapper
        .descendants()
        .filter(|n| matches!(n.tag_name().name(), "h1" | "h2" | "h3" | "h4" | "h5" | "h6"));
    let heading = heads.next();
    if heads.next().is_some()
        || heading.is_some_and(|h| {
            h.descendants().any(|n| n.has_attribute("hidden"))
                || h.parent() != Some(wrapper)
                || h.prev_siblings().skip(1).any(|n| {
                    n.is_element() || n.is_text() && !n.text().unwrap_or("").trim().is_empty()
                })
        })
    {
        return None;
    }
    let title = wrapper.attribute("title").map(label);
    let heading = heading.map(|h| label(&text(h)));
    let kind = title.or(heading)?;
    if kind == Kind::Other || heading.is_some_and(|h| h != kind) {
        return None;
    }
    let types = wrapper
        .attribute(TYPE)
        .unwrap_or("")
        .split_whitespace()
        .collect::<Vec<_>>();
    if types.is_empty()
        || types.iter().any(|t| {
            !matches!(
                *t,
                "backmatter"
                    | "endnotes"
                    | "rearnotes"
                    | "glossary"
                    | "bibliography"
                    | "index"
                    | "appendix"
            ) && !(kind == Kind::Ancillary
                && matches!(
                    *t,
                    "copyright-page" | "frontmatter" | "acknowledgments" | "colophon"
                ))
        })
    {
        return None;
    }
    Some(kind)
}

impl Package {
    // Use the alignment index, including non-linear files. Never trim the EPUB
    // or renumber any words, spine entries or paragraphs.
    pub(in crate::http) fn reference_prefix(&mut self, ends: &[usize]) -> Option<usize> {
        let total = *ends.last()?;
        let mut labels = HashMap::new();
        for file in self.navigation.iter().flatten() {
            let bytes = entry(&mut self.zip, file, 1048576).ok()?;
            navigation(
                &mut labels,
                file,
                &xml(std::str::from_utf8(&bytes).ok()?).ok()?,
            );
        }
        let mut prefix = total;
        let mut opener = false;
        for index in (0..ends.len()).rev() {
            let start = index.checked_sub(1).map_or(0, |i| ends[i]);
            if start == prefix {
                continue;
            }
            if (total - start) * 100 > total * 35 || start < 10_000 {
                break;
            }
            let source = self.chapter_source(index).ok()?;
            let mut repaired = String::new();
            let doc = chapter_xml(&source, &mut repaired).ok()?;
            let Some(kind) = classify(&doc) else { break };
            if labels.get(&self.spine[index]).is_some_and(|k| *k != kind) {
                break;
            }
            match kind {
                Kind::Reference => opener = true,
                Kind::Continuation => opener = false,
                Kind::Ancillary if prefix - start <= 3000.min(total / 50) => opener = false,
                _ => break,
            }
            prefix = start;
        }
        (opener && (total - prefix) * 100 >= total * 18).then_some(prefix)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn only_whole_reference_sections_can_change_timing() -> Result<()> {
        for (inner, kind) in [
            (
                "<section e:type='backmatter'><h2>NOTES</h2><p>1</p></section>",
                Some(Kind::Reference),
            ),
            (
                "<section e:type='backmatter' title='Glossary'><p>A</p></section>",
                Some(Kind::Reference),
            ),
            (
                "<p>Prose</p><section e:type='backmatter' title='Notes'/>",
                None,
            ),
            (
                "<section e:type='backmatter'><p>Prose</p><h2>Notes</h2></section>",
                None,
            ),
            (
                "<section e:type='backmatter' title='Notes'><div><h2>Chapter 1</h2></div></section>",
                None,
            ),
            ("<section e:type='chapter' title='Notes'/>", None),
            (
                "<section e:type='backmatter'><h2 hidden=''>Notes</h2><p>Story</p></section>",
                None,
            ),
            (
                "<section e:type='backmatter'><h2><span hidden=''>Glossary</span></h2></section>",
                None,
            ),
            ("<section e:type='backmatter' title='Epilogue'/>", None),
            (
                "<section e:type='backmatter'><p>Unlabelled</p></section>",
                None,
            ),
        ] {
            let s = format!("<body xmlns:e='{}'>{inner}</body>", TYPE.0);
            assert_eq!(classify(&xml(&s)?), kind);
        }
        Ok(())
    }

    #[test]
    fn require_a_contiguous_bounded_suffix_and_check_both_contents_lists() -> Result<()> {
        let mut zip = zip::ZipWriter::new(tempfile::tempfile()?);
        let mut spine = Vec::new();
        for (i, (name, ty)) in [
            ("Story", "bodymatter"),
            ("Notes", "backmatter"),
            ("Genealogies", "backmatter"),
            ("Glossary", "backmatter"),
            ("Acknowledgments", "backmatter"),
            ("Other books by A", "frontmatter"),
            ("Copyright", "copyright-page"),
        ]
        .iter()
        .enumerate()
        {
            let file = format!("{i}.xhtml");
            zip.start_file(&file, zip::write::SimpleFileOptions::default())?;
            write!(
                zip,
                "<body xmlns:e='{}'><section title='{name}' e:type='{ty}'><p>Text</p></section></body>",
                TYPE.0
            )?;
            spine.push(file);
        }
        zip.start_file("contents", zip::write::SimpleFileOptions::default())?;
        write!(
            zip,
            "<navMap><navPoint><navLabel><text>Notes</text></navLabel><content src='1.xhtml#notes'/></navPoint></navMap>"
        )?;
        for (file, ty) in [("pages", "page-list"), ("conflict", "toc")] {
            zip.start_file(file, zip::write::SimpleFileOptions::default())?;
            write!(
                zip,
                "<nav xmlns:e='{}' e:type='{ty}'><a href='1.xhtml#prose'><span>Book One</span></a></nav>",
                TYPE.0
            )?;
        }
        let mut p = Package {
            zip: ZipArchive::new(zip.finish()?)?,
            spine,
            linear: vec![0],
            navigation: [Some("contents".into()), Some("pages".into())],
            cover: None,
            toc: vec![],
            description: String::new(),
            language: None,
        };
        let ends = [188386, 246132, 246133, 264678, 266738, 266779, 266921];
        assert_eq!(p.reference_prefix(&ends), Some(188386));
        // Genealogies may sit between Notes and Glossary. A genealogy
        // alone can be the subject of the book and cannot open a suffix.
        assert_eq!(
            p.reference_prefix(&[14000, 14000, 20000, 20000, 20000, 20000, 20000]),
            None
        );
        assert_eq!(
            p.reference_prefix(&[188386, 246132, 246133, 264678, 266738, 270000, 270100]),
            None
        );
        assert_eq!(
            p.reference_prefix(&[100000, 246132, 246133, 264678, 266738, 266779, 266921]),
            None
        );
        assert_eq!(
            p.reference_prefix(&[238000, 246132, 246133, 264678, 266738, 266779, 266921]),
            None
        );
        p.navigation[1] = Some("conflict".into());
        assert_eq!(p.reference_prefix(&ends), None);
        Ok(())
    }
}
