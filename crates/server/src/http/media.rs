use super::*;
use anyhow::{Context, Result, ensure};
use roxmltree::Document;
use std::{
    collections::HashMap,
    fs::File,
    io::{Cursor, Read},
};
use zip::ZipArchive;

#[cfg(feature = "speech")]
mod reference;
mod typeface;

const MAX_ART: usize = 16 * 1024 * 1024;
fn entry(zip: &mut ZipArchive<File>, name: &str, cap: usize) -> Result<Vec<u8>> {
    ensure!(
        !name.contains('\\') && name.split('/').all(|s| !matches!(s, "" | "." | "..")),
        "invalid package path"
    );
    let mut buf = vec![];
    zip.by_name(name)?
        .take(cap as u64 + 1)
        .read_to_end(&mut buf)?;
    ensure!(buf.len() <= cap, "entry too large");
    Ok(buf)
}

fn link(parent: &str, name: &str) -> Option<String> {
    let name = percent_encoding::percent_decode_str(name.split('#').next()?)
        .decode_utf8()
        .ok()?;
    if name.starts_with('/') || name.contains([':', '\\']) {
        return None;
    }
    let mut parts: Vec<_> = parent.split('/').collect();
    parts.pop();
    for part in name.split('/') {
        match part {
            "." => {}
            ".." => {
                parts.pop()?;
            }
            "" => return None,
            s => parts.push(s),
        }
    }
    Some(parts.join("/"))
}

pub(super) struct Package {
    zip: ZipArchive<File>,
    #[cfg(feature = "speech")]
    navigation: [Option<String>; 2],
    cover: Option<String>,
    pub(super) spine: Vec<String>,
    pub(super) linear: Vec<usize>,
    toc: Vec<String>,
    pub(super) description: String,
    pub(super) language: Option<String>,
}
fn xml(src: &str) -> Result<Document<'_>> {
    Ok(Document::parse_with_options(
        src,
        roxmltree::ParsingOptions {
            nodes_limit: 125000,
            ..Default::default()
        },
    )?)
}
// Keep strict XML limits for both the original input and the one repair attempt.
fn chapter_xml<'a>(src: &'a str, repaired: &'a mut String) -> Result<Document<'a>> {
    let error = match xml(src) {
        Ok(doc) => return Ok(doc),
        Err(e) => e,
    };
    // Some image-only covers have an extra closing div directly under body.
    // Only remove the exact stray line reported by the parser. Never guess
    // about text or omit a section, since every spine index must stay stable.
    if let Some(roxmltree::Error::UnexpectedCloseTag(expected, actual, pos)) = error.downcast_ref()
        && expected == "body"
        && actual == "div"
    {
        let mut lines = src.split_inclusive('\n');
        let offset: usize = lines
            .by_ref()
            .take(pos.row.saturating_sub(1) as usize)
            .map(str::len)
            .sum();
        if let Some(line) = lines.next().filter(|s| s.trim() == "</div>") {
            repaired.clear();
            repaired.push_str(&src[..offset]);
            repaired.push_str(&src[offset + line.len()..]);
            let doc = xml(repaired)?;
            if let Some(body) = doc
                .root_element()
                .children()
                .find(|n| n.has_tag_name("body"))
                && body.attribute("class") == Some("cover")
                && body.descendants().any(|n| n.has_tag_name("img"))
                && body
                    .descendants()
                    .filter(|n| n.is_text())
                    .all(|n| n.text().unwrap_or("").trim().is_empty())
            {
                return Ok(doc);
            }
        }
        return Err(error);
    }
    // HTML-style charset declarations in otherwise XHTML chapters.
    let Some((head, rest)) = src.split_once("</head>") else {
        return Err(error);
    };
    if head.contains("<body") || !head.contains("<meta charset=") {
        return Err(error);
    }
    *repaired = head
        .replace(r#"<meta charset="utf-8">"#, r#"<meta charset="utf-8"/>"#)
        .replace(r#"<meta charset="UTF-8">"#, r#"<meta charset="UTF-8"/>"#)
        .replace("<meta charset='UTF-8'>", "<meta charset='UTF-8'/>")
        .replace("<meta charset='utf-8'>", "<meta charset='utf-8'/>");
    repaired.push_str("</head>");
    repaired.push_str(rest);
    xml(repaired)
}

#[test]
fn recover_only_an_image_cover_with_one_stray_div() {
    let mut buf = String::new();
    let src = "<html><head><title>Été</title></head>\r\n<body class='cover'><div><img/></div>\r\n</div>\r\n<a id='a'/></body></html>";
    let doc = chapter_xml(src, &mut buf).unwrap();
    assert!(doc.descendants().any(|n| n.has_tag_name("img")));
    for bad in [
        src.replace("<img/>", "<img/>Words"),
        src.replace("cover", "chapter"),
        src.replace("<img/>", ""),
        src.replace("</div>\r\n<a", "</div>\r\n</div>\r\n<a"),
    ] {
        assert!(chapter_xml(&bad, &mut buf).is_err());
    }
}

#[test]
fn tolerate_html_charset_without_changing_valid_xml_or_accepting_broken_body() {
    let mut buf = String::new();
    for tag in [r#"<meta charset="utf-8">"#, "<meta charset='utf-8'>"] {
        let src = format!("<html><head>{tag}</head><body><p>Text</p></body></html>");
        let doc = chapter_xml(&src, &mut buf).unwrap();
        assert_eq!(
            doc.descendants()
                .find(|n| n.has_tag_name("p"))
                .unwrap()
                .text(),
            Some("Text")
        );
        assert!(chapter_xml(&src.replace("</p>", ""), &mut buf).is_err());
    }
    buf.clear();
    chapter_xml(
        "<html><head><meta charset='utf-8'></meta></head><body/></html>",
        &mut buf,
    )
    .unwrap();
    assert!(buf.is_empty());
}

// Web places persist raw OPF offsets. Derive Readium's linear offsets
// from the same sequence, including a slot for each non-linear entry.
fn reading_order(
    doc: &Document<'_>,
    files: &HashMap<&str, String>,
) -> Result<(Vec<String>, Vec<usize>)> {
    let mut lists = doc
        .root_element()
        .children()
        .filter(|n| n.has_tag_name("spine"));
    let list = lists.next().context("missing reading order")?;
    ensure!(lists.next().is_none(), "multiple reading orders");
    let mut spine = Vec::new();
    let mut linear = Vec::new();
    for node in list.children().filter(|n| n.has_tag_name("itemref")) {
        ensure!(spine.len() < 4096, "invalid reading order");
        if node.attribute("linear") != Some("no") {
            linear.push(spine.len());
        }
        spine.push(
            node.attribute("idref")
                .and_then(|id| files.get(id))
                .cloned()
                .unwrap_or_default(),
        );
    }
    ensure!(!spine.is_empty(), "invalid reading order");
    Ok((spine, linear))
}
#[cfg(test)]
#[test]
fn linear_offsets_count_only_items_in_the_opf_spine() {
    let doc = xml(r#"<package><metadata><itemref idref="x"/></metadata><spine>
        <itemref idref="x" linear="no"/><itemref idref="a"/><itemref idref="x" linear="no"/>
        <itemref idref="b" linear="yes"/><itemref idref="b"/></spine></package>"#)
    .unwrap();
    let files = HashMap::from([
        ("x", "extra".to_owned()),
        ("a", "chapter".to_owned()),
        ("b", "end".to_owned()),
    ]);
    let (spine, linear) = reading_order(&doc, &files).unwrap();
    assert_eq!(spine, ["extra", "chapter", "extra", "end", "end"]);
    assert_eq!(linear, [1, 3, 4]);
}

impl Package {
    pub(super) fn open(b: &Book) -> Result<Self> {
        let mut zip = ZipArchive::new(b.tracks[0].file(&b.root)?)?;
        ensure!(zip.len() <= 50000, "large EPUB");
        let container = String::from_utf8(entry(&mut zip, "META-INF/container.xml", 128 * 1024)?)?;
        let doc = xml(&container)?;
        let path = doc
            .descendants()
            .find(|n| n.has_tag_name("rootfile"))
            .and_then(|n| n.attribute("full-path"))
            .context("missing package")?;
        let opf = String::from_utf8(entry(&mut zip, path, 2097152)?)?;
        let doc = xml(&opf)?;
        let mut cover = None;
        let mut ncx = None;
        let mut nav = None;
        let mut files = HashMap::new();
        let cover_id = doc
            .descendants()
            .find(|n| n.attribute("name") == Some("cover"))
            .and_then(|n| n.attribute("content"));
        for n in doc.descendants().filter(|n| n.has_tag_name("item")) {
            let Some(id) = n.attribute("id") else {
                continue;
            };
            let Some(file) = n.attribute("href").and_then(|name| link(path, name)) else {
                continue;
            };
            let prop = n.attribute("properties").unwrap_or("");
            let mime = n.attribute("media-type").unwrap_or("");
            if prop.split_whitespace().any(|s| s == "cover-image")
                || Some(id) == cover_id
                || (cover.is_none()
                    && mime.starts_with("image/")
                    && file.to_lowercase().contains("cover"))
            {
                cover = Some(file.clone());
            }
            if mime == "application/x-dtbncx+xml" {
                ncx = Some(file.clone())
            }
            if prop.split_whitespace().any(|s| s == "nav") {
                nav = Some(file.clone())
            }
            files.insert(id, file);
        }
        let (spine, linear) = reading_order(&doc, &files)?;
        #[cfg(feature = "speech")]
        let navigation = [ncx.clone(), nav.clone()];
        let mut labels = HashMap::new();
        if let Some(nav) = ncx.or(nav)
            && let Ok(bytes) = entry(&mut zip, &nav, 1048576)
            && let Ok(text) = std::str::from_utf8(&bytes)
            && let Ok(tree) = xml(text)
        {
            for n in tree.descendants() {
                let pair = if n.has_tag_name("content") {
                    n.attribute("src").zip(
                        n.parent()
                            .and_then(|p| p.descendants().find(|e| e.has_tag_name("text")))
                            .and_then(|e| e.text()),
                    )
                } else if n.has_tag_name("a") {
                    n.attribute("href").zip(n.text())
                } else {
                    None
                };
                if let Some((src, title)) = pair
                    && let Some(key) = link(&nav, src)
                {
                    labels
                        .entry(key)
                        .or_insert_with(|| title.trim().chars().take(160).collect::<String>());
                }
            }
        }
        let toc = spine
            .iter()
            .enumerate()
            .map(|(i, name)| {
                labels
                    .remove(name)
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| format!("Section {}", i + 1))
            })
            .collect();
        let description = doc
            .descendants()
            .find(|n| n.has_tag_name("description"))
            .and_then(|n| n.text())
            .unwrap_or("")
            .chars()
            .take(1600)
            .collect();
        Ok(Self {
            zip,
            #[cfg(feature = "speech")]
            navigation,
            cover,
            spine,
            linear,
            toc,
            description,
            language: doc
                .descendants()
                .find(|n| n.tag_name().name() == "language")
                .and_then(|n| n.text())
                .map(str::to_owned),
        })
    }
    pub(super) fn paragraphs(&mut self, chapter: usize) -> Result<Vec<String>> {
        self.chapter(chapter, None)
    }
    fn chapter_source(&mut self, chapter: usize) -> Result<String> {
        let file = self.spine.get(chapter).context("no section")?;
        let mut source = String::from_utf8(entry(&mut self.zip, file, 2 * 1024 * 1024)?)?;
        // EPUB 2 often includes an external XHTML doctype. Never load an
        // external subset or expand user-defined entities.
        if let Some(i) = source.find("<!DOCTYPE")
            && let Some(end) = source[i..].find('>')
            && !source[i..i + end].contains('[')
        {
            source.replace_range(i..=i + end, "");
        }
        let mut normalized = String::new();
        for (i, part) in source.split('&').enumerate() {
            if i > 0 {
                if let Some(name) = part
                    .as_bytes()
                    .iter()
                    .take(32)
                    .position(|&ch| ch == b';')
                    .map(|end| &part[..end])
                    && name.bytes().all(|c| c.is_ascii_alphanumeric())
                    && !matches!(name, "amp" | "lt" | "gt" | "quot" | "apos")
                {
                    let encoded = format!("&{name};");
                    let plain = html_escape::decode_html_entities(&encoded);
                    if plain != encoded {
                        normalized.push_str(&plain);
                        normalized.push_str(&part[name.len() + 1..]);
                        continue;
                    }
                }
                normalized.push('&');
            }
            normalized.push_str(part);
        }
        Ok(normalized)
    }
    fn chapter(
        &mut self,
        chapter: usize,
        face: Option<&mut Option<String>>,
    ) -> Result<Vec<String>> {
        let source = self.chapter_source(chapter)?;
        let file = &self.spine[chapter];
        // Text is the only content crossing the trust boundary. Never insert
        // publisher HTML, event handlers, styles or external links.
        let mut repaired = String::new();
        let doc = chapter_xml(&source, &mut repaired)?;
        let body = doc
            .descendants()
            .find(|n| n.has_tag_name("body"))
            .context("no body")?;
        if let Some(face) = face {
            *face = typeface::family(&doc, body, file, &mut self.zip);
        }
        let mut rows = vec![String::new()];
        fn gather(n: roxmltree::Node<'_, '_>, rows: &mut Vec<String>, depth: u8) -> Result<()> {
            ensure!(depth < 80, "deep markup");
            if n.is_text() {
                rows.last_mut().unwrap().push_str(n.text().unwrap_or(""));
                return Ok(());
            }
            let tag = n.tag_name().name();
            if !n.is_element()
                || matches!(
                    tag,
                    "script"
                        | "style"
                        | "svg"
                        | "math"
                        | "template"
                        | "iframe"
                        | "object"
                        | "form"
                        | "audio"
                        | "video"
                        | "noscript"
                )
                || n.has_attribute("hidden")
            {
                return Ok(());
            }
            let block = matches!(
                tag,
                "p" | "div"
                    | "br"
                    | "li"
                    | "section"
                    | "h1"
                    | "h2"
                    | "h3"
                    | "h4"
                    | "h5"
                    | "blockquote"
                    | "tr"
                    | "hr"
            );
            if block && !rows.last().unwrap().is_empty() {
                rows.push(String::new())
            }
            for child in n.children() {
                gather(child, rows, depth + 1)?
            }
            if block && !rows.last().unwrap().is_empty() {
                rows.push(String::new())
            }
            Ok(())
        }
        gather(body, &mut rows, 0)?;
        Ok(rows
            .into_iter()
            .map(|s| s.split_whitespace().collect::<Vec<_>>().join(" "))
            .filter(|s| !s.is_empty())
            .collect())
    }
}

pub(super) struct Section {
    pub toc: Vec<String>,
    pub text: Vec<String>,
    pub publisher: Option<String>,
}
pub(super) fn first_text(b: &Book) -> usize {
    let Ok(mut package) = Package::open(b) else {
        return 0;
    };
    // Image-only front matter can span many sections. Bound total expanded
    // work as well as the existing per-section and spine limits.
    let mut remaining = 128_u64 * 1024 * 1024;
    for i in 0..package.spine.len() {
        let size = package
            .zip
            .by_name(&package.spine[i])
            .map(|f| f.size())
            .unwrap_or(0);
        let Some(rest) = remaining.checked_sub(size.min(2 * 1024 * 1024 + 1)) else {
            break;
        };
        remaining = rest;
        if package.paragraphs(i).is_ok_and(|rows| !rows.is_empty()) {
            return i;
        }
    }
    0
}
pub(super) fn section(b: &Book, index: usize) -> Result<Section> {
    load_section(b, index, false)
}
pub(super) fn reader_section(b: &Book, index: usize) -> Result<Section> {
    load_section(b, index, true)
}
fn load_section(b: &Book, index: usize, for_reader: bool) -> Result<Section> {
    let mut p = Package::open(b)?;
    let mut publisher = None;
    Ok(Section {
        text: p.chapter(index, for_reader.then_some(&mut publisher))?,
        toc: p.toc,
        publisher,
    })
}
pub(super) fn description(b: &Book) -> String {
    Package::open(b).map(|p| p.description).unwrap_or_default()
}

pub(super) fn chapters(b: &Book) -> Vec<(f64, String)> {
    let mut out = Vec::new();
    let mut time = 0.;
    for t in &b.tracks {
        let before = out.len();
        if let Some(list) = &t.chapters {
            out.extend(
                list.iter()
                    .map(|(start, title)| (time + start, title.clone())),
            );
        }
        if out.len() == before {
            out.push((time, t.title.clone()))
        }
        time += t.secs;
    }
    out.sort_by(|a, b| a.0.total_cmp(&b.0));
    out.dedup_by(|a, b| a.0 == b.0);
    out
}

fn embedded(b: &Book) -> Result<Vec<u8>> {
    let track = &b.tracks[0];
    let data = if b.kind == "epub" {
        let mut p = Package::open(b)?;
        entry(&mut p.zip, &p.cover.context("no cover")?, MAX_ART)?
    } else {
        let mut f = track.file(&b.root)?;
        if track.mime == "audio/mp4" {
            let tag = mp4ameta::Tag::read_with(
                &mut f,
                &mp4ameta::ReadConfig {
                    read_meta_items: true,
                    read_image_data: true,
                    ..mp4ameta::ReadConfig::NONE
                },
            )?;
            tag.artwork().context("no artwork")?.data.to_vec()
        } else {
            use lofty::{
                config::ParseOptions,
                file::{AudioFile, TaggedFile, TaggedFileExt},
                mpeg::MpegFile,
            };
            let file: TaggedFile = MpegFile::read_from(&mut f, ParseOptions::new())?.into();
            let tag = file
                .primary_tag()
                .or_else(|| file.first_tag())
                .context("no tag")?;
            tag.pictures()
                .first()
                .context("no artwork")?
                .data()
                .to_vec()
        }
    };
    Ok(data)
}
pub(super) fn sidecar(root: &str, rel: &str) -> Result<Vec<u8>> {
    let (folder, name) = rel.rsplit_once('/').context("no media folder")?;
    let stem = name.rsplit_once('.').map_or(name, |(base, _)| base);
    for name in [
        &format!("{stem}.jpg"),
        &format!("{stem}.png"),
        "cover.jpg",
        "cover.png",
        "cover.jpeg",
        "Cover.jpg",
        "folder.jpg",
    ] {
        if let Ok(file) =
            crate::catalog::open(std::path::Path::new(root), &format!("{folder}/{name}"))
        {
            let mut bytes = vec![];
            file.take(MAX_ART as u64 + 1).read_to_end(&mut bytes)?;
            return Ok(bytes);
        }
    }
    anyhow::bail!("no sidecar")
}
// A moved book can keep its cover, but no longer discovers new files
// beside its tracks. The same rule applies to exported audio.
pub(super) enum ArtSource {
    Mounted,
    Fixed(Option<Vec<u8>>),
}
impl ArtSource {
    pub(super) fn read(c: &Connection, id: &str) -> rusqlite::Result<Self> {
        c.query_row(
            "SELECT p.cover FROM items i
            LEFT JOIN pinned_media p ON p.item=i.id
            WHERE i.id=? AND (p.item IS NOT NULL
             OR EXISTS(SELECT 1 FROM uploaded_books WHERE item=i.id)
             OR EXISTS(SELECT 1 FROM reading_copies WHERE item=i.id))",
            [id],
            |r| Ok(Self::Fixed(r.get(0)?)),
        )
        .optional()
        .map(|v| v.unwrap_or(Self::Mounted))
    }
    pub(super) fn artwork(self, b: &Book) -> Result<Vec<u8>> {
        embedded(b).and_then(thumbnail).or_else(|_| match self {
            Self::Mounted => {
                sidecar(&b.root, &b.tracks.first().context("no tracks")?.rel).and_then(thumbnail)
            }
            Self::Fixed(cover) => cover.context("no cover"),
        })
    }
}
pub(crate) fn thumbnail(data: Vec<u8>) -> Result<Vec<u8>> {
    ensure!(data.len() <= MAX_ART, "large cover");
    let mut src = ::image::ImageReader::new(Cursor::new(data)).with_guessed_format()?;
    let mut limits = ::image::Limits::default();
    limits.max_image_width = Some(6000);
    limits.max_image_height = Some(6000);
    limits.max_alloc = Some(96 * 1024 * 1024);
    src.limits(limits);
    let thumb = src.decode()?.thumbnail(450, 600).into_rgb8();
    let mut data = Vec::new();
    ::image::codecs::jpeg::JpegEncoder::new_with_quality(&mut data, 87).encode_image(&thumb)?;
    Ok(data)
}

pub(super) async fn abs_cover(
    State(s): State<App>,
    h: HeaderMap,
    Path(item): Path<String>,
    uri: axum::extract::OriginalUri,
) -> Api<Response> {
    let h = compat::media_headers(h, &uri)?;
    let _slot = s.image_slot().await?;
    let b = s
        .listener(&h, false, move |c, u| cover_request(c, u, &item))
        .await?;
    render_cover(&s, b).await
}

// The item ID survives a move. Pin the authorized audience and metadata
// together in the caller's transaction, before any blocking image work.
pub(super) struct CoverRequest {
    book: Book,
    guard: CoverGuard,
    override_image: Option<Vec<u8>>,
    art: ArtSource,
}
struct CoverGuard {
    user: String,
    login: String,
    item: String,
    library: String,
    version: CoverVersion,
}
#[derive(PartialEq)]
struct CoverVersion {
    generation: String,
    audience: i64,
    metadata: i64,
    capable: bool,
}
impl CoverVersion {
    fn read(c: &Connection, user: &str, login: &str, item: &str, library: &str) -> Api<Self> {
        c.query_row(
            "SELECT i.digest,coalesce(a.revision,0),coalesce(m.revision,0),
                EXISTS(SELECT 1 FROM private_sessions WHERE login=l.id)
             FROM items i JOIN library_access g ON g.library=i.library
             JOIN logins l ON l.user=g.user
             LEFT JOIN managed_editions a ON a.item=i.id
             LEFT JOIN metadata m ON m.item=i.id
             WHERE g.user=?1 AND l.id=?2 AND i.id=?3 AND i.library=?4 AND i.active=1
               AND l.expires>?5 AND l.access_until>?5",
            params![user, login, item, library, now()],
            |r| {
                Ok(Self {
                    generation: r.get(0)?,
                    audience: r.get(1)?,
                    metadata: r.get(2)?,
                    capable: r.get(3)?,
                })
            },
        )
        .optional()?
        .ok_or(MISSING)
    }
}
impl CoverGuard {
    fn key(&self) -> String {
        let v = &self.version;
        digest(
            &json!([
                self.user,
                self.login,
                self.item,
                self.library,
                v.generation,
                v.audience,
                v.metadata,
                v.capable
            ])
            .to_string(),
        )
    }
    fn verify(&self, c: &Connection) -> Api<()> {
        let current = CoverVersion::read(c, &self.user, &self.login, &self.item, &self.library)?;
        if current != self.version {
            return Err(MISSING);
        }
        Ok(())
    }
}
pub(super) fn original_cover_request(c: &Connection, u: &User, item: &str) -> Api<CoverRequest> {
    let book = book(c, &u.id, item)?;
    let guard = CoverGuard {
        user: u.id.clone(),
        login: u.login.clone(),
        item: book.id.clone(),
        library: book.library.clone(),
        version: CoverVersion::read(c, &u.id, &u.login, item, &book.library)?,
    };
    Ok(CoverRequest {
        book,
        guard,
        override_image: None,
        art: ArtSource::read(c, item)?,
    })
}
pub(super) fn cover_request(c: &Connection, u: &User, item: &str) -> Api<CoverRequest> {
    let mut request = original_cover_request(c, u, item)?;
    request.override_image = c
        .query_row(
            "SELECT cover FROM metadata WHERE item=? AND cover IS NOT NULL",
            [item],
            |r| r.get(0),
        )
        .optional()?;
    Ok(request)
}

async fn original_cover(s: &App, b: Book, guard: &CoverGuard, art: ArtSource) -> Api<Vec<u8>> {
    let key = guard.key();
    let cached = s
        .covers
        .lock()
        .map_err(|_| BUSY)?
        .get(&key)
        .filter(|(when, _)| when.elapsed() < Duration::from_secs(60))
        .map(|(_, bytes)| bytes.clone());
    if let Some(hit) = cached {
        return Ok(hit);
    }
    let gate = s.artwork.clone().acquire_owned().await.map_err(|_| BUSY)?;
    let data = tokio::task::spawn_blocking(move || {
        let _gate = gate;
        art.artwork(&b)
    })
    .await
    .map_err(|_| MISSING)?
    .map_err(|_| MISSING)?;
    let mut cache = s.covers.lock().map_err(|_| BUSY)?;
    if cache.len() >= 160 {
        cache.clear()
    }
    cache.insert(key, (Instant::now(), data.clone()));
    Ok(data)
}

pub(super) async fn render_cover(s: &App, request: CoverRequest) -> Api<Response> {
    let CoverRequest {
        book,
        guard,
        override_image,
        art,
    } = request;
    let data = match override_image {
        Some(bytes) => bytes,
        None => original_cover(s, book, &guard, art).await?,
    };
    if data.is_empty() {
        return Err(MISSING);
    }
    s.run(move |c| guard.verify(c)).await?;
    Ok((
        [
            (header::CONTENT_TYPE, "image/jpeg"),
            (header::CACHE_CONTROL, "private, no-store"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        data,
    )
        .into_response())
}

#[test]
fn cover_cache_and_in_flight_requests_are_bound_to_the_authorized_version() {
    let c = Connection::open_in_memory().unwrap();
    c.execute_batch(include_str!("../schema.sql")).unwrap();
    c.execute_batch(include_str!("catalog.sql")).unwrap();
    c.execute_batch(
        "UPDATE library_policy SET enabled=1;
         INSERT INTO users(id,username,hash,download) VALUES('a','a','',0),('b','b','',0);
         INSERT INTO libraries VALUES('shared','Household','/synthetic');
         INSERT INTO grants VALUES('a','shared'),('b','shared');
         INSERT INTO logins SELECT id,id,id,id,9223372036854775807,9223372036854775807 FROM users;
         INSERT INTO private_sessions VALUES('a'),('b');
         INSERT INTO items VALUES('book','shared','generation',1,0,'Title','Author','epub','[]');
         INSERT INTO uploaded_books VALUES('book','synthetic');
         INSERT INTO metadata VALUES('book','{}','{}',1,0,'test',x'aa',NULL);",
    )
    .unwrap();
    let owner = authenticate(&c, "a").unwrap();
    let peer = authenticate(&c, "b").unwrap();
    let request = |u: &User| cover_request(&c, u, "book").unwrap();
    let shared = request(&owner);
    let other = request(&peer);
    assert_ne!(shared.guard.key(), other.guard.key());
    assert_eq!(shared.override_image, Some(vec![0xaa]));
    assert!(
        original_cover_request(&c, &owner, "book")
            .unwrap()
            .override_image
            .is_none()
    );
    shared.guard.verify(&c).unwrap();
    c.execute_batch(
        "UPDATE items SET library=(SELECT library FROM private_libraries WHERE owner='a');
         UPDATE metadata SET cover=x'bb';",
    )
    .unwrap();
    let private = request(&owner);
    assert_eq!(private.override_image, Some(vec![0xbb]));
    assert_ne!(private.guard.key(), shared.guard.key());
    assert!(matches!(
        other.guard.verify(&c),
        Err(Error(Code::NOT_FOUND))
    ));
    assert!(matches!(
        cover_request(&c, &peer, "book"),
        Err(Error(Code::NOT_FOUND))
    ));
    c.execute_batch("UPDATE items SET library='shared'; UPDATE metadata SET cover=NULL;")
        .unwrap();
    let promoted = request(&owner);
    assert_ne!(promoted.guard.key(), shared.guard.key());
    assert!(shared.guard.verify(&c).is_err());
    assert!(private.guard.verify(&c).is_err());
    c.execute("UPDATE metadata SET revision=revision+1", [])
        .unwrap();
    assert!(promoted.guard.verify(&c).is_err());
    let pending = request(&peer);
    c.execute("DELETE FROM grants WHERE user='b'", []).unwrap();
    assert!(pending.guard.verify(&c).is_err());
    let pending = request(&owner);
    c.execute("DELETE FROM private_sessions WHERE login='a'", [])
        .unwrap();
    assert!(pending.guard.verify(&c).is_err());
    let pending = request(&owner);
    c.execute("UPDATE items SET active=0", []).unwrap();
    assert!(pending.guard.verify(&c).is_err());
}
