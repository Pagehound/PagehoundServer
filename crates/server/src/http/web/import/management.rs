//! The app selects opaque file IDs. Only the server walks granted libraries
//! and resolves an eligible MOBI or AZW3 into an opened input for mobitool.
use super::*;
use std::{collections::HashSet, os::unix::fs::MetadataExt};

const INVALID: Error = Error(Code::UNPROCESSABLE_ENTITY);

pub(in crate::http::web) async fn native(s: App, h: HeaderMap, f: manage::Command) -> Reply {
    match f.action.as_str() {
        "" | "search" => search(s, h, f).await,
        // A dropped HTTP future cannot cancel spawn_blocking. Keep the
        // registration/cleanup task alive with it so that every created file
        // is either an expiring, recoverable preview or removed.
        "preview" => tokio::spawn(create(s, h, f)).await.map_err(|_| BUSY)?,
        "read" => read(s, h, f).await,
        "add" | "discard" => tokio::spawn(async move {
            f.only(&["preview"])?;
            let remove = manage::request(&s, &h, true, move |c, u| {
                let b = current(c, u, f.get("preview"))?;
                f.check(&revision(&b))?;
                finish_preview(c, &b, &f.action)
            })
            .await?;
            if let Some(file) = remove {
                let _ = tokio::fs::remove_file(s.store.0.join("editions").join(file)).await;
                return Ok(manage::changed("Preview discarded."));
            }
            Ok(manage::changed("EPUB added to the library."))
        })
        .await
        .map_err(|_| BUSY)?,
        _ => Err(BAD),
    }
}

#[derive(PartialEq)]
struct Library {
    id: String,
    name: String,
    root: String,
    copies: HashSet<String>,
}

fn libraries(c: &Connection, u: &User, library: &str) -> Api<Vec<Library>> {
    can(c, u)?;
    let mut st = c.prepare(
        "SELECT l.id,l.name,l.root FROM mounted_libraries l JOIN grants g ON g.library=l.id
        WHERE g.user=?1 AND (?2='' OR l.id=?2) ORDER BY l.id",
    )?;
    let mut copies = c.prepare("SELECT source FROM reading_copies WHERE library=?")?;
    let list = st
        .query_map(params![u.id, library], |r| {
            let id = r.get::<_, String>(0)?;
            let copies = copies
                .query_map([&id], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            Ok(Library {
                id,
                name: r.get(1)?,
                root: r.get(2)?,
                copies,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if !library.is_empty() && list.is_empty() {
        return Err(MISSING);
    }
    Ok(list)
}

impl Library {
    fn files<'a>(
        &'a self,
        user: &'a str,
        q: &str,
    ) -> impl Iterator<Item = (String, String, fs::File)> + 'a {
        sources(&self.root, q).filter_map(move |rel| {
            if self.copies.contains(&rel) {
                return None;
            }
            let file = crate::catalog::open(FsPath::new(&self.root), &rel).ok()?;
            let m = file.metadata().ok()?;
            // Bind selection to this reader, library, path and file version.
            let token = digest(
                &json!([
                    user,
                    self.id,
                    self.root,
                    rel,
                    m.dev(),
                    m.ino(),
                    m.len(),
                    m.ctime(),
                    m.ctime_nsec()
                ])
                .to_string(),
            );
            Some((token, rel, file))
        })
    }
}

async fn search(s: App, h: HeaderMap, f: manage::Command) -> Reply {
    f.only(&["q"])?;
    let q = f.get("q").trim().to_owned();
    if q.len() > 512 {
        return Err(BAD);
    }
    let (user, libs) = manage::request(&s, &h, false, |c, u| {
        Ok((u.id.clone(), libraries(c, u, "")?))
    })
    .await?;
    let gate = s.provider.clone().try_acquire_owned().map_err(|_| BUSY)?;
    let (libs,mut sections)=tokio::task::spawn_blocking(move||{
        let _gate=gate;
        let mut sections=vec![json!({
            "title":"Find ebooks",
            "detail":"Choose a reflowable, DRM-free MOBI or AZW3 file. Review the text before adding an EPUB copy.",
            "actions":[{"id":"search","label":"Find files",
                "fields":[{"key":"q","kind":"text","label":"File name","value":q}]}]
        })];
        'all: for lib in &libs {
            for (token,rel,_) in lib.files(&user,&q) {
                let name=FsPath::new(&rel).file_name().unwrap_or_default().to_string_lossy();
                sections.push(json!({"title":name,"detail":lib.name,
                    "actions":[{"id":"preview","label":"Create preview",
                        "values":{"library":lib.id,"file":token}}]
                }));
                if sections.len()>50 {break 'all}
            }
        }
        (libs,sections)
    }).await.map_err(|_|BUSY)?;
    manage::request(&s, &h, false, move |c, u| {
        if libs != libraries(c, u, "")? {
            return Err(CONFLICT);
        }
        if sections.len() == 1 {
            sections.push(json!({"title":"No eligible files found","actions":[]}));
        }
        // Keep a completed preview findable after an interrupted request.
        let mut st = c.prepare(
            "SELECT p.id,p.title FROM ebook_preview p
            JOIN mounted_libraries l ON l.id=p.library
            JOIN grants g ON g.library=p.library AND g.user=p.user
            WHERE p.user=? AND p.expires>? ORDER BY p.expires DESC LIMIT 50",
        )?;
        let mut rows = st.query(params![u.id, now()])?;
        while let Some(r) = rows.next()? {
            sections.push(json!({"title":short(&r.get::<_,String>(1)?),
                "actions":[{"id":"read","label":"Review preview",
                    "values":{"preview":r.get::<_,String>(0)?}}]
            }));
        }
        Ok(Json(
            json!({"title":"Convert to EPUB","changed":false,"sections":sections}),
        ))
    })
    .await
}

async fn create(s: App, h: HeaderMap, f: manage::Command) -> Reply {
    f.only(&["library", "file"])?;
    let library = f.get("library").to_owned();
    let token = f.get("file").to_owned();
    if library.is_empty() || token.len() != 64 || !token.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(BAD);
    }
    let (user, lib) = manage::request(&s, &h, false, move |c, u| {
        Ok((
            u.id.clone(),
            libraries(c, u, &library)?.pop().ok_or(MISSING)?,
        ))
    })
    .await?;
    let gate = s.provider.clone().try_acquire_owned().map_err(|_| BUSY)?;
    let dir = s.store.0.join("editions");
    let (lib, result) = tokio::task::spawn_blocking(move || {
        let _gate = gate;
        let convert = || {
            // Resolve against every eligible file, even if the original search
            // only found this file after filtering thousands of candidates.
            let (_, rel, input) = lib
                .files(&user, "")
                .find(|(id, _, _)| *id == token)
                .ok_or(CONFLICT)?;
            fs::create_dir_all(&dir).map_err(|_| BUSY)?;
            let t = generate(&dir, input, &rel).map_err(|_| INVALID)?;
            let mut b = copy_book(&dir, &t);
            b.id = id();
            b.library = lib.id.clone();
            let review = review(&b, None).inspect_err(|_| {
                let _ = fs::remove_file(dir.join(&t.rel));
            })?;
            Ok::<_, Error>((b, rel, review))
        };
        let result = convert();
        (lib, result)
    })
    .await
    .map_err(|_| BUSY)?;
    let cleanup = result
        .as_ref()
        .ok()
        .map(|(b, _, _)| FsPath::new(&b.root).join(&b.tracks[0].rel));
    let saved = manage::request(&s, &h, true, move |c, u| {
        let current = libraries(c, u, &lib.id)?.pop().ok_or(MISSING)?;
        let (b, rel, review) = result?;
        if current.root != lib.root || current.copies.contains(&rel) {
            return Err(CONFLICT);
        }
        save_preview(
            c,
            u,
            &b.id,
            &b.library,
            &rel,
            FsPath::new(&b.root),
            &b.tracks[0],
        )?;
        Ok(review)
    })
    .await;
    if saved.is_err()
        && let Some(path) = cleanup
    {
        let _ = tokio::fs::remove_file(path).await;
    }
    saved
}

fn current(c: &Connection, u: &User, id: &str) -> Api<Book> {
    can(c, u)?;
    if id.is_empty() {
        return Err(BAD);
    }
    match preview(c,u,id) {
        Err(Error(Code::NOT_FOUND)) if c.prepare(
            "SELECT 1 FROM ebook_preview p JOIN grants g ON g.user=p.user AND g.library=p.library
             JOIN mounted_libraries l ON l.id=p.library
             WHERE p.user=? AND p.id=? AND p.expires<=?"
        )?.exists(params![u.id,id,now()])?=>Err(Error(Code::GONE)),
        other=>other
    }
}

fn revision(b: &Book) -> String {
    digest(
        &json!([
            b.id,
            b.library,
            b.title,
            b.author,
            crate::catalog::recording(&b.tracks)
        ])
        .to_string(),
    )
}

async fn read(s: App, h: HeaderMap, f: manage::Command) -> Reply {
    f.only(&["preview", "spine"])?;
    let part = f
        .values
        .get("spine")
        .map(|v| v.parse::<usize>().map_err(|_| BAD))
        .transpose()?;
    let b = manage::request(&s, &h, false, move |c, u| {
        let b = current(c, u, f.get("preview"))?;
        if !f.revision.is_empty() {
            f.check(&revision(&b))?;
        }
        Ok(b)
    })
    .await?;
    let key = b.id.clone();
    let rev = revision(&b);
    let gate = s.provider.clone().try_acquire_owned().map_err(|_| BUSY)?;
    let result = tokio::task::spawn_blocking(move || {
        let _gate = gate;
        review(&b, part)
    })
    .await
    .map_err(|_| BUSY)?;
    manage::request(&s, &h, false, move |c, u| {
        if revision(&current(c, u, &key)?) != rev {
            return Err(CONFLICT);
        }
        result
    })
    .await
}

fn short(text: &str) -> String {
    text.chars().take(240).collect()
}

fn review(b: &Book, requested: Option<usize>) -> Reply {
    let part = requested.unwrap_or_else(|| media::first_text(b));
    let section = media::section(b, part).map_err(|_| INVALID)?;
    if requested.is_none() && section.text.is_empty() {
        return Err(INVALID);
    }
    let title = section.toc.get(part).ok_or(INVALID)?;
    let excerpt = section
        .text
        .iter()
        .take(5)
        .map(|p| p.chars().take(700).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n\n");
    let values = json!({"preview":b.id});
    let mut sections = vec![
        json!({"title":short(&b.title),"detail":short(&b.author),"actions":[
            {"id":"add","label":"Add edition","values":values,
             "confirmation":"Add this EPUB for everyone with access to the library? The original file will stay in place."},
            {"id":"discard","label":"Discard preview","values":values,"destructive":true,
             "confirmation":"Discard this preview? The original file will stay in place."}
        ]}),
        json!({"title":short(title),"detail":excerpt,"actions":[]}),
    ];
    // A spine can have 4096 entries. Send a bounded page around the excerpt.
    let total = section.toc.len();
    let start = part / 50 * 50;
    let end = (start + 50).min(total);
    let mut actions = vec![];
    let mut link = |i: usize, label: String| {
        actions.push(
            json!({"id":"read","label":label,"values":{"preview":b.id,"spine":i.to_string()}}),
        );
    };
    if start > 0 {
        link(start - 1, "Previous sections".into());
    }
    for (i, title) in section.toc.iter().enumerate().take(end).skip(start) {
        link(i, format!("{}. {}", i + 1, short(title)));
    }
    if end < total {
        link(end, "Next sections".into());
    }
    sections
        .push(json!({"title":format!("Contents · {}–{end} of {total}",start+1),"actions":actions}));
    Ok(Json(
        json!({"title":"Review EPUB","changed":false,"revision":revision(b),"sections":sections}),
    ))
}
