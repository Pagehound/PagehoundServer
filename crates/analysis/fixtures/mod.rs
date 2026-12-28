use anyhow::Result;
use std::io::{Seek, Write};
use zip::{ZipWriter, write::SimpleFileOptions};

pub fn meadow(w: impl Write + Seek) -> Result<()> {
    let mut zip = ZipWriter::new(w);
    let body: String = include_str!("meadow.txt")
        .lines()
        .map(|p| format!("<p>{p}</p>"))
        .collect();
    let story = format!(
        r#"<html xmlns="http://www.w3.org/1999/xhtml"><head><title>Meadow</title></head><body>{body}</body></html>"#
    );
    for (name, text) in [
        ("mimetype", "application/epub+zip"),
        (
            "META-INF/container.xml",
            r#"<container xmlns="urn:oasis:names:tc:opendocument:xmlns:container" version="1.0">
        <rootfiles><rootfile full-path="EPUB/package.opf" media-type="application/oebps-package+xml"/></rootfiles></container>"#,
        ),
        (
            "EPUB/package.opf",
            r#"<package xmlns="http://www.idpf.org/2007/opf" version="3.0" unique-identifier="uid">
        <metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:identifier id="uid">pagehound:meadow</dc:identifier>
        <dc:title>Meadow</dc:title><dc:language>en</dc:language><dc:creator>Ann Author</dc:creator>
        <meta property="dcterms:modified">2026-12-27T00:00:00Z</meta></metadata>
        <manifest><item id="nav" href="nav.xhtml" properties="nav" media-type="application/xhtml+xml"/>
        <item id="text" href="story.xhtml" media-type="application/xhtml+xml"/></manifest>
        <spine><itemref idref="nav" linear="no"/><itemref idref="text"/></spine></package>"#,
        ),
        (
            "EPUB/nav.xhtml",
            r#"<html xmlns="http://www.w3.org/1999/xhtml" xmlns:epub="http://www.idpf.org/2007/ops">
        <head><title>Contents</title></head><body><nav epub:type="toc"><ol><li><a href="story.xhtml">Meadow</a></li></ol></nav></body></html>"#,
        ),
        ("EPUB/story.xhtml", story.as_str()),
    ] {
        zip.start_file(
            name,
            SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored),
        )?;
        zip.write_all(text.as_bytes())?;
    }
    zip.finish()?;
    Ok(())
}
