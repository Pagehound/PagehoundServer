//! Manager-initiated conversion of a local, unencrypted reflowable ebook.
//! Source paths are always relative to a granted library. Nothing is written there.
use super::*;
use anyhow::{Context, Result, ensure};
use std::{
    fs,
    io::{Read, Seek, SeekFrom},
    path::Path as FsPath,
    process::{Command, Stdio},
};

mod management;
pub(super) use management::native;

fn can(c: &Connection, u: &User) -> Api<()> {
    if !rights(c, u)?.convert {
        return Err(FORBIDDEN);
    }
    Ok(())
}
fn source(path: &str) -> bool {
    !path.starts_with('/')
        && path.len() <= 2048
        && path
            .split('/')
            .all(|p| !matches!(p, "" | "." | "..") && !p.starts_with('.'))
        && path
            .rsplit_once('.')
            .is_some_and(|(_, ext)| matches!(ext.to_ascii_lowercase().as_str(), "azw3" | "mobi"))
}
fn preview(c: &Connection, u: &User, id: &str) -> Api<Book> {
    c.query_row("SELECT p.id,p.library,p.title,p.author,'epub',p.tracks,0,p.root,'{}' FROM ebook_preview p
        JOIN mounted_libraries l ON l.id=p.library JOIN grants g ON g.library=p.library AND g.user=p.user
        WHERE p.user=? AND p.id=? AND p.expires>?",params![u.id,id,now()],Book::from_row).optional()?.ok_or(MISSING)
}
pub(super) fn page(c: &Connection, u: &User, key: &str, q: &Options) -> Api<Markup> {
    can(c, u)?;
    if !q.job.is_empty() {
        let b = preview(c, u, &q.job)?;
        let part = q.spine.unwrap_or_else(|| media::first_text(&b));
        let section = media::section(&b, part).map_err(|_| MISSING)?;
        return Ok(html! {section.panel{
            h1{"Review EPUB"}p{(b.title)" · "(b.author)}
            details{summary{"Contents · "(section.toc.len())" sections"}
                @for (i,title) in section.toc.iter().enumerate(){a.line href=(format!("/epub?job={}&spine={i}",q.job)){(title)}}
            }
            article.preview{h2{(section.toc[part])}@for line in section.text.iter().take(5){p{(line.chars().take(700).collect::<String>())}}}
            p{"The original stays in its folder. Adding this copy makes it available to everyone with access to the library."}
            form.row method="post" action="/web/epub"{
                (field("csrf",key))(field("key",&q.job))
                button.primary name="op" value="add"{"Add edition"}button name="op" value="discard"{"Discard preview"}
            }
        }});
    }
    let mut st = c.prepare(
        "SELECT l.id,l.name,l.root FROM mounted_libraries l JOIN grants g ON g.library=l.id WHERE g.user=?",
    )?;
    let mut list = vec![];
    for row in st.query_map([&u.id], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
        ))
    })? {
        let (lib, name, root) = row?;
        for rel in sources(&root, &q.q) {
            if c.prepare("SELECT 1 FROM reading_copies WHERE library=? AND source=?")?
                .exists(params![lib, rel])?
            {
                continue;
            }
            list.push(html!{form.line method="post" action="/web/epub"{
                (field("csrf",key))(field("key",&lib))(field("path",&rel))
                span.grow{strong{(FsPath::new(&rel).file_name().unwrap_or_default().to_string_lossy())}small{(name)" · Original kept"}}
                button name="op" value="preview"{"Create preview"}
            }});
            if list.len() >= 50 {
                break;
            }
        }
    }
    Ok(html! {section.panel{
        a.back href="/library"{"Library"} h1{"Convert to EPUB"}
        p{"Choose a reflowable, DRM-free MOBI or AZW3 file from your library. Review the text before adding a reading copy."}
        @if q.notice=="failed"{p.error{"Couldn’t create a readable EPUB. Check the source format and converter."}}
        form.row{label.grow{"File name" input name="q" value=(q.q);}button{"Find files"}}
        @if list.is_empty(){p{"No eligible files found."}}
        @for form in list{(form)}
    }})
}
fn sources<'a>(root: &'a str, query: &str) -> impl Iterator<Item = String> + 'a {
    let term = query.to_lowercase();
    walkdir::WalkDir::new(root)
        .follow_root_links(false)
        .max_depth(16)
        .into_iter()
        .filter_entry(crate::catalog::scan_entry)
        .take(50000)
        .flatten()
        .filter_map(move |entry| {
            if !entry.file_type().is_file() {
                return None;
            }
            let rel = entry.path().strip_prefix(root).ok()?.to_str()?;
            (source(rel)
                && !entry.path().with_extension("epub").is_file()
                && rel.to_lowercase().contains(&term))
            .then(|| rel.to_owned())
        })
}

// mobitool leaves the Kindle page-break prefix undeclared in some MOBI 6
// chapters. Repair only those markers in the temporary conversion output.
// Both the downloaded EPUB and the server reader then see the same XHTML.
fn normalize_breaks(path: &FsPath) -> Result<()> {
    use std::io::Write;
    use zip::{ZipArchive, ZipWriter, write::SimpleFileOptions};

    let mut archive = ZipArchive::new(fs::File::open(path)?)?;
    ensure!(archive.len() < 50000, "Large EPUB index");
    let mut budget = 128 << 20;
    let mut writer = None;
    let repaired = path.with_extension("tmp");
    for i in 0..archive.len() {
        let chapter = {
            let mut file = archive.by_index(i)?;
            let name = file.name()?.into_owned();
            if name.ends_with(".html") || name.ends_with(".xhtml") {
                let mut text = String::new();
                let len = file
                    .by_ref()
                    .take((2 << 20) + 1)
                    .read_to_string(&mut text)?;
                ensure!(len <= 2 << 20 && len <= budget, "Large EPUB chapter");
                budget -= len;
                if text.contains("<mbp:pagebreak") && !text.contains("xmlns:mbp=") {
                    let fixed = text
                        .replace("<mbp:pagebreak></mbp:pagebreak>", "<hr/>")
                        .replace("<mbp:pagebreak/>", "<hr/>")
                        .replace("<mbp:pagebreak />", "<hr/>");
                    (fixed != text).then_some((name, fixed))
                } else {
                    None
                }
            } else {
                None
            }
        };
        if let Some((name, text)) = chapter {
            if writer.is_none() {
                let mut out = ZipWriter::new(fs::File::create_new(&repaired)?);
                for previous in 0..i {
                    out.raw_copy_file(archive.by_index(previous)?)?;
                }
                writer = Some(out);
            }
            let out = writer.as_mut().context("Missing output")?;
            out.start_file(name, SimpleFileOptions::default())?;
            out.write_all(text.as_bytes())?;
        } else if let Some(out) = writer.as_mut() {
            out.raw_copy_file(archive.by_index(i)?)?;
        }
    }
    if let Some(out) = writer {
        ensure!(
            out.finish()?.metadata()?.len() <= 128 << 20,
            "Oversize output"
        );
        fs::rename(repaired, path)?;
    }
    Ok(())
}

#[test]
fn mobi_page_breaks_are_repaired_before_epub_inspection() -> Result<()> {
    use std::io::Write;
    use zip::{ZipArchive, ZipWriter, write::SimpleFileOptions};
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("book.epub");
    let mut zip = ZipWriter::new(fs::File::create_new(&path)?);
    for (name, text) in [
        ("mimetype", "application/epub+zip"),
        (
            "part.html",
            "<html><body>First<mbp:pagebreak></mbp:pagebreak>Second<mbp:pagebreak/></body></html>",
        ),
        ("other.xhtml", "<html><body>Last</body></html>"),
    ] {
        zip.start_file(
            name,
            SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored),
        )?;
        zip.write_all(text.as_bytes())?;
    }
    zip.finish()?;
    normalize_breaks(&path)?;
    let mut archive = ZipArchive::new(fs::File::open(path)?)?;
    assert_eq!(archive.by_index(0)?.name()?, "mimetype");
    let mut text = String::new();
    archive.by_name("part.html")?.read_to_string(&mut text)?;
    assert_eq!(text, "<html><body>First<hr/>Second<hr/></body></html>");
    roxmltree::Document::parse(&text)?;
    assert_eq!(archive.by_index(2)?.name()?, "other.xhtml");
    Ok(())
}

fn generate(dir: &FsPath, mut input: fs::File, rel: &str) -> Result<crate::catalog::Track> {
    ensure!(input.metadata()?.len() <= 100_000_000, "Oversize file");
    let mut header = [0u8; 82];
    input.read_exact(&mut header)?;
    ensure!(&header[60..68] == b"BOOKMOBI", "Unknown book");
    let offset = u32::from_be_bytes(header[78..82].try_into()?);
    input.seek(SeekFrom::Start(u64::from(offset)))?;
    let mut record = [0; 20];
    input.read_exact(&mut record)?;
    ensure!(
        record[12..14] == [0, 0] && &record[16..] == b"MOBI",
        "Encrypted or invalid"
    );
    input.rewind()?;
    let tmp = tempfile::Builder::new()
        .prefix(".conversion-")
        .tempdir_in(dir)?;
    let mut src = fs::File::create(tmp.path().join("book.mobi"))?;
    ensure!(
        std::io::copy(&mut input.take(100000001), &mut src)? <= 100000000,
        "Oversize"
    );
    drop(src);
    let status = Command::new("timeout")
        .args([
            "-k",
            "2",
            "60",
            "prlimit",
            "--as=805306368",
            "--fsize=134217728",
            "--cpu=45",
            "--",
            "mobitool",
            "-e",
            "book.mobi",
        ])
        .current_dir(tmp.path())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()?;
    ensure!(status.success(), "Conversion failed");
    let path = tmp.path().join("book.epub");
    normalize_breaks(&path)?;
    let _validated =
        crate::catalog::inspect(tmp.path(), "book.epub".into(), "epub", &Default::default())?;
    let name = format!("{}.epub", id());
    let dest = dir.join(&name);
    fs::rename(path, &dest)?;
    let mut result =
        crate::catalog::inspect(dir, name, "epub", &Default::default()).inspect_err(|_| {
            let _ = fs::remove_file(&dest);
        })?;
    if FsPath::new(&result.rel).file_stem() == Some(std::ffi::OsStr::new(&result.title)) {
        result.title = FsPath::new(rel)
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
    }
    Ok(result)
}
fn copy_book(dir: &FsPath, t: &crate::catalog::Track) -> Book {
    Book {
        id: String::new(),
        library: String::new(),
        title: t.title.clone(),
        author: t.author.clone(),
        kind: "epub".into(),
        tracks: vec![t.clone()],
        added: 0,
        root: dir.to_string_lossy().into_owned(),
        info: json!({}),
    }
}

pub(super) fn validate_copy(dir: &FsPath, t: &crate::catalog::Track) -> Result<()> {
    let b = copy_book(dir, t);
    let part = media::first_text(&b);
    ensure!(
        media::section(&b, part).is_ok_and(|s| !s.text.is_empty()),
        "Empty conversion"
    );
    Ok(())
}
#[derive(Default, Deserialize)]
#[serde(default)]
pub(super) struct Import {
    csrf: String,
    key: String,
    path: String,
    op: String,
}
pub(super) async fn convert(
    State(s): State<App>,
    h: HeaderMap,
    Form(f): Form<Import>,
) -> Api<Response> {
    let raw = validate(&s, &h, &f.csrf)?;
    let dir = s.store.0.join("editions");
    if f.op == "preview" && source(&f.path) {
        let lib = f.key.clone();
        let root = request(&s, raw.clone(), false, move |c, u, _| {
            can(c, u)?;
            c.query_row(
                "SELECT root FROM mounted_libraries JOIN grants ON id=library WHERE user=? AND library=?",
                params![u.id, lib],
                |r| r.get::<_, String>(0),
            )
            .optional()?
            .ok_or(MISSING)
        })
        .await?;
        let gate = s.provider.clone().try_acquire_owned().map_err(|_| BUSY)?;
        let path = f.path.clone();
        let folder = dir.clone();
        let source_root = root.clone();
        let result = tokio::task::spawn_blocking(move || {
            let _gate = gate;
            fs::create_dir_all(&folder)?;
            let input = crate::catalog::open(FsPath::new(&root), &path)?;
            let t = generate(&folder, input, &path)?;
            if let Err(e) = validate_copy(&folder, &t) {
                let _ = fs::remove_file(folder.join(&t.rel));
                return Err(e);
            }
            Ok(t)
        })
        .await
        .map_err(|_| BUSY)?;
        let Ok(t) = result else {
            return Ok(Redirect::to("/epub?notice=failed").into_response());
        };
        let cleanup = dir.join(&t.rel);
        let result = request(&s, raw, true, move |c, u, _| {
            can(c, u)?;
            if !c
                .prepare("SELECT 1 FROM mounted_libraries JOIN grants ON id=library WHERE user=? AND library=? AND root=?")?
                .exists(params![u.id, f.key, source_root])?
            {
                return Err(FORBIDDEN);
            }
            let key = id();
            save_preview(c, u, &key, &f.key, &f.path, &dir, &t)?;
            Ok(key)
        })
        .await;
        return Ok(match result {
            Ok(key) => Redirect::to(&format!("/epub?job={key}")).into_response(),
            Err(_) => {
                let _ = fs::remove_file(cleanup);
                Redirect::to("/epub?notice=failed").into_response()
            }
        });
    }
    let (dest, remove) = request(&s, raw, true, move |c, u, _| {
        can(c, u)?;
        let b = preview(c, u, &f.key)?;
        let remove = finish_preview(c, &b, &f.op)?;
        let dest = if remove.is_some() {
            "/epub".to_owned()
        } else {
            format!("/book/{}", b.id)
        };
        Ok((dest, remove))
    })
    .await?;
    if let Some(path) = remove {
        let _ = fs::remove_file(dir.join(path));
    }
    Ok(Redirect::to(&dest).into_response())
}

fn save_preview(
    c: &Connection,
    u: &User,
    key: &str,
    library: &str,
    source: &str,
    dir: &FsPath,
    t: &crate::catalog::Track,
) -> Api<()> {
    t.file(&dir.to_string_lossy()).map_err(|_| MISSING)?;
    c.execute(
        "INSERT INTO ebook_preview VALUES(?,?,?,?,?,?,?,?,?)",
        params![
            key,
            u.id,
            library,
            source,
            t.title,
            t.author,
            dir.to_string_lossy(),
            json!([t]).to_string(),
            now() + HOUR
        ],
    )?;
    Ok(())
}

// Commit the edition and retire the preview in the same writer transaction.
// Delete a discarded file only after the transaction has committed.
fn finish_preview(c: &Connection, b: &Book, op: &str) -> Api<Option<String>> {
    let t = b.tracks.first().ok_or(MISSING)?;
    let remove = match op {
        "add" => {
            t.file(&b.root).map_err(|_| MISSING)?;
            let digest = crate::catalog::recording(&b.tracks);
            if c.prepare("SELECT 1 FROM items WHERE library=?1 AND active<>0 AND digest IN (?2,'copy:upload:'||?2)")?
                .exists(params![b.library,digest])?{return Err(CONFLICT)}
            if c.execute(
                "INSERT OR IGNORE INTO items VALUES(?,?,?,1,?,?,?,'epub',?)",
                params![
                    b.id,
                    b.library,
                    format!("copy:{}", t.digest),
                    now(),
                    b.title,
                    b.author,
                    json!(b.tracks).to_string()
                ],
            )? != 1
            {
                return Err(CONFLICT);
            }
            if c.execute("INSERT OR IGNORE INTO reading_copies SELECT id,root,library,source FROM ebook_preview WHERE id=?",
                [&b.id])?!=1 {return Err(CONFLICT)}
            reconcile(c)?;
            None
        }
        "discard" => Some(t.rel.clone()),
        _ => return Err(BAD),
    };
    c.execute("DELETE FROM ebook_preview WHERE id=?", [&b.id])?;
    Ok(remove)
}
