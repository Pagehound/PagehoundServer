//! A small strict XHTML subset for trusted test fixtures. No HTML repair.
use anyhow::{Context, Result, ensure};
use roxmltree::{Document, Node};
use sha2::{Digest, Sha256};
use std::{collections::HashMap, fs::File, io::Read, path::Path};
use unicode_normalization::{UnicodeNormalization, char::is_combining_mark};
use zip::ZipArchive;

pub fn tokenize(text: &str) -> Vec<String> {
    words_for_index(text, false)
}

/// Pre-multilingual checkpoint positions count only ASCII words after normalization.
pub fn words_for_index(text: &str, legacy: bool) -> Vec<String> {
    let clean: String = text
        .chars()
        .map(|c| match c {
            '’' => '\'',
            c if legacy && c as u32 > 0xffff => ' ',
            _ => c,
        })
        .nfkd()
        .flat_map(char::to_lowercase)
        .filter(|c| !is_combining_mark(*c))
        .collect();
    let mut words = Vec::new();
    let mut word = String::new();
    let mut input = clean.chars().peekable();
    while let Some(c) = input.next() {
        let apostrophe = c == '\''
            && !word.is_empty()
            && !word.contains('\'')
            && input.peek().is_some_and(char::is_ascii_lowercase);
        if !legacy && unspaced(c) {
            if !word.is_empty() {
                words.push(std::mem::take(&mut word));
            }
            words.push(c.to_string());
        } else if c.is_ascii_lowercase()
            || (!legacy && c.is_alphabetic())
            || apostrophe
            || (c.is_ascii_digit() && !word.contains('\''))
        {
            word.push(c);
        } else {
            if !word.is_empty() {
                words.push(std::mem::take(&mut word));
            }
            if c.is_ascii_digit() {
                word.push(c)
            }
        }
    }
    if !word.is_empty() {
        words.push(word)
    }
    words
}

pub(crate) fn unspaced(c: char) -> bool {
    matches!(c as u32,0x3400..=0x9fff|0x20000..=0x323af|0x3040..=0x30ff|0x0e00..=0x0e7f)
}

fn collect(node: Node, depth: u8, out: &mut String) -> Result<()> {
    ensure!(depth <= 80, "XHTML nesting limit");
    if node.is_text() {
        out.push_str(node.text().unwrap_or_default());
        return Ok(());
    }
    if !node.is_element() {
        return Ok(());
    }
    let tag = node.tag_name().name();
    if matches!(tag, "script" | "style" | "template") {
        return Ok(());
    }
    let separates = !matches!(
        tag,
        "a" | "abbr"
            | "acronym"
            | "b"
            | "bdi"
            | "bdo"
            | "big"
            | "cite"
            | "code"
            | "data"
            | "del"
            | "dfn"
            | "em"
            | "font"
            | "i"
            | "ins"
            | "kbd"
            | "label"
            | "mark"
            | "q"
            | "ruby"
            | "s"
            | "samp"
            | "small"
            | "span"
            | "strike"
            | "strong"
            | "sub"
            | "time"
            | "tt"
            | "u"
            | "var"
            | "wbr"
    );
    if separates {
        out.push(' ')
    }
    for child in node.children() {
        collect(child, depth + 1, out)?;
    }
    if separates {
        out.push(' ')
    }
    Ok(())
}

fn chapter(src: &str) -> Result<Vec<String>> {
    let doc = Document::parse(src)?;
    let body = doc
        .descendants()
        .find(|n| n.has_tag_name("body"))
        .context("missing body")?;
    let mut s = String::new();
    collect(body, 0, &mut s)?;
    Ok(tokenize(&s))
}

pub fn epub(path: &Path) -> Result<Vec<Vec<String>>> {
    let f = File::open(path)?;
    ensure!(f.metadata()?.len() <= 16 << 20, "oversized trial EPUB");
    let mut zip = ZipArchive::new(f)?;
    ensure!(zip.len() <= 1024, "too many entries");
    let mut left = 8 << 20;
    let mut read = |name: &str| -> Result<String> {
        ensure!(
            !name.contains(['\\', ':', '#', '?', '%'])
                && name.split('/').all(|c| !matches!(c, "" | "." | "..")),
            "unsupported EPUB path"
        );
        let mut s = String::new();
        let count = zip.by_name(name)?.take(left + 1).read_to_string(&mut s)? as u64;
        ensure!(count <= left, "EPUB decompression limit");
        left -= count;
        Ok(s)
    };
    let container = read("META-INF/container.xml")?;
    let doc = Document::parse(&container)?;
    let opf = doc
        .descendants()
        .find(|n| n.has_tag_name("rootfile"))
        .and_then(|n| n.attribute("full-path"))
        .context("missing package")?;
    let base = opf
        .rsplit_once('/')
        .map(|(dir, _)| &opf[..=dir.len()])
        .unwrap_or_default();
    let package = read(opf)?;
    let doc = Document::parse(&package)?;
    let mut manifest = HashMap::new();
    for n in doc.descendants().filter(|n| n.has_tag_name("item")) {
        let id = n.attribute("id").context("missing item id")?;
        ensure!(manifest.insert(id, n).is_none(), "duplicate id");
    }
    let spine = doc
        .root_element()
        .children()
        .find(|n| n.has_tag_name("spine"))
        .context("missing spine")?;
    let mut book = Vec::new();
    let mut count = 0;
    for n in spine
        .children()
        .filter(|n| n.has_tag_name("itemref") && n.attribute("linear") != Some("no"))
    {
        let id = n.attribute("idref").context("bad itemref")?;
        let item = manifest.get(id).context("missing spine item")?;
        ensure!(
            item.attribute("media-type") == Some("application/xhtml+xml"),
            "expected XHTML"
        );
        let href = item.attribute("href").context("missing href")?;
        let words = chapter(&read(&format!("{base}{href}"))?)?;
        count += words.len();
        ensure!(count <= 100_000 && book.len() < 512, "trial text limit");
        book.push(words);
    }
    ensure!(count > 0, "empty text");
    Ok(book)
}

pub fn fingerprint(book: &[Vec<String>]) -> String {
    let mut hash = Sha256::new();
    hash.update((book.len() as u32).to_be_bytes());
    for chapter in book {
        hash.update((chapter.len() as u32).to_be_bytes());
        for token in chapter {
            hash.update((token.len() as u32).to_be_bytes());
            hash.update(token);
        }
    }
    format!("{:x}", hash.finalize())
}

#[cfg(test)]
#[path = "../fixtures/mod.rs"]
mod fixture;

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn generated_epub_matches_public_vector() {
        let mut file = tempfile::NamedTempFile::new().unwrap();
        fixture::meadow(file.as_file_mut()).unwrap();
        let book = epub(file.path()).unwrap();
        assert_eq!(
            fingerprint(&book),
            "0155ab7f5e3afe49a508c6c415c0b15293f18b5aa21b7c02840599386a757036"
        );
        assert_eq!(book, vec![tokenize(include_str!("../fixtures/meadow.txt"))]);
    }

    #[test]
    fn rejects_traversal_before_lookup() {
        use std::io::Write;
        let mut file = tempfile::NamedTempFile::new().unwrap();
        let mut archive = zip::ZipWriter::new(file.as_file_mut());
        archive
            .start_file(
                "META-INF/container.xml",
                zip::write::SimpleFileOptions::default(),
            )
            .unwrap();
        archive
            .write_all(br#"<container><rootfile full-path="../other.opf"/></container>"#)
            .unwrap();
        archive.finish().unwrap();
        assert_eq!(
            epub(file.path()).unwrap_err().to_string(),
            "unsupported EPUB path"
        );
    }

    #[test]
    fn public_vector() {
        let chapter = tokenize(include_str!("../fixtures/meadow.txt"));
        assert_eq!(chapter.len(), 1170);
        assert_eq!(
            fingerprint(&[chapter]),
            "0155ab7f5e3afe49a508c6c415c0b15293f18b5aa21b7c02840599386a757036"
        );
    }

    #[test]
    fn text_vectors() {
        assert_eq!(
            tokenize("Élaine’s coﬀee 27, don't! a’b’c."),
            ["elaine's", "coffee", "27", "don't", "a'b", "c"]
        );
        assert_eq!(chapter("<html><head><title>Ignore</title></head><body><p>Mo<em>on</em></p><p>rise<br/>now<script>ignore</script></p></body></html>").unwrap(),["moon","rise","now"]);
        assert!(chapter("<body><p>broken</body>").is_err());
        assert_ne!(
            fingerprint(&[tokenize("a b")]),
            fingerprint(&[tokenize("a"), tokenize("b")])
        );
        assert_ne!(
            fingerprint(&[tokenize("a")]),
            fingerprint(&[vec![], tokenize("a")])
        );
    }
}

#[test]
fn multilingual_passages_keep_their_script() {
    assert_eq!(tokenize("КНИГА 世界！"), ["книга", "世", "界"]);
    assert_ne!(tokenize("كتاب"), tokenize("قلم"));
}
