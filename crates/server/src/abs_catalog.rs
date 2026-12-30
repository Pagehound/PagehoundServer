//! Import curated ABS catalog information separately from accounts and positions.
use crate::{
    catalog,
    storage::{Store, now},
};
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OpenFlags, params};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    io::Read,
    path::{Component, Path},
};

fn portrait(folder: &Path, path: &str) -> Result<Vec<u8>> {
    let relative = path.strip_prefix("/metadata/").context("unmapped asset")?;
    ensure!(
        relative.starts_with("authors/") || relative.starts_with("items/"),
        "unsupported asset location"
    );
    let file = catalog::open(folder, relative)?;
    let mut data = Vec::new();
    file.take(8388609).read_to_end(&mut data)?;
    crate::http::media::thumbnail(data)
}

pub fn plain(s: &str) -> String {
    let mut out = String::new();
    let mut tag = false;
    for ch in html_escape::decode_html_entities(s).chars().take(32000) {
        match ch {
            '<' => {
                tag = true;
                out.push(' ')
            }
            '>' => tag = false,
            _ if !tag => out.push(ch),
            _ => {}
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

impl Store {
    pub fn import_catalog(
        &self,
        source: &Path,
        metadata: &Path,
        library: &str,
        from: &Path,
        to: &Path,
        preview: bool,
    ) -> Result<()> {
        ensure!(
            from.is_absolute() && to.components().all(|p| matches!(p, Component::Normal(_))),
            "invalid mapping"
        );
        let db = Connection::open_with_flags(
            source,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )?;
        db.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA query_only=ON; BEGIN;")?;
        let mut dest = self.connect()?;
        let mut prepared = Vec::new();
        let mut pictures = HashMap::new();
        let mut profiles = Vec::new();
        let mut books = HashMap::new();
        let mut series = std::collections::HashSet::new();
        let mut authors = std::collections::HashSet::new();
        let (mut photos, mut covers, mut groups, mut links, mut matched) = (0, 0, 0, 0, 0);
        let mut query=db.prepare("SELECT b.id,coalesce(json_extract(audioFiles,'$[0].metadata.path'),json_extract(ebookFile,'$.metadata.path')),
            coalesce(json_extract(audioFiles,'$[0].metadata.size'),json_extract(ebookFile,'$.metadata.size')),coverPath,
            json_object('title',b.title,'description',b.description,'subtitle',subtitle,'publishedYear',cast(publishedYear as text),'publisher',publisher,
            'language',language,'isbn',isbn,'asin',asin,'explicit',explicit,'abridged',abridged,'tags',tags,'genres',genres,'narrators',narrators),audioFiles,i.id
            FROM books b JOIN libraryItems i ON b.id=i.mediaId WHERE i.isInvalid=0 AND i.isMissing=0")?;
        let mut rows = query.query([])?;
        while let Some(row) = rows.next()? {
            let original: String = row.get(0)?;
            let path: String = row.get(1)?;
            let size: i64 = row.get(2)?;
            let tracks: Vec<Value> = serde_json::from_str::<Option<Vec<Value>>>(
                &row.get::<_, Option<String>>(5)?
                    .unwrap_or_else(|| "[]".into()),
            )?
            .unwrap_or_default();
            if tracks.len() > 1 {
                ensure!(
                    !tracks.iter().any(|f| f["metadata"]["path"]
                        .as_str()
                        .is_some_and(|p| Path::new(p).starts_with(from))),
                    "multi-file recordings require a full ordered track match and are not supported by this importer"
                );
                continue;
            }
            let Ok(rel) = Path::new(&path).strip_prefix(from) else {
                continue;
            };
            ensure!(
                rel.components().all(|p| matches!(p, Component::Normal(_))),
                "invalid source path"
            );
            let rel = to.join(rel);
            let mut data: Value = serde_json::from_str(&row.get::<_, String>(4)?)?;
            for k in ["tags", "genres", "narrators"] {
                data[k] = data[k]
                    .as_str()
                    .and_then(|s| serde_json::from_str(s).ok())
                    .unwrap_or(json!([]));
            }
            for k in ["explicit", "abridged"] {
                data[k] = json!(data[k].as_i64() == Some(1));
            }
            data["description"] = json!(plain(data["description"].as_str().unwrap_or("")));
            let mut names = Vec::new();
            let mut aq=db.prepare("SELECT name,description,imagePath,asin FROM authors a JOIN bookAuthors ba ON a.id=ba.authorId WHERE bookId=? ORDER BY ba.createdAt,ba.rowid")?;
            let mut ars = aq.query([&original])?;
            while let Some(a) = ars.next()? {
                let name: String = a.get(0)?;
                let bio = plain(&a.get::<_, Option<String>>(1)?.unwrap_or_default());
                let image = a.get::<_, Option<String>>(2)?;
                if let Some(p) = &image {
                    if !pictures.contains_key(p) {
                        pictures.insert(p.clone(), portrait(metadata, p)?);
                    }
                    photos += usize::from(authors.insert(name.clone()));
                }
                profiles.push((name.clone(), bio, image, a.get::<_, Option<String>>(3)?));
                names.push(name);
            }
            if !names.is_empty() {
                data["author"] = json!(names.join(", "));
                data["contributors"] = json!(names);
            }
            let mut sq=db.prepare("SELECT s.id,s.name,cast(bs.sequence as text),s.description FROM series s JOIN bookSeries bs ON s.id=bs.seriesId WHERE bs.bookId=? ORDER BY bs.createdAt,bs.rowid")?;
            let mut sr = sq.query([&original])?;
            let mut lists = vec![];
            while let Some(r) = sr.next()? {
                let id = r.get::<_, String>(0)?;
                series.insert(id.clone());
                lists.push(json!({"id":id,"name":r.get::<_,String>(1)?,"sequence":r.get::<_,Option<String>>(2)?,"description":plain(&r.get::<_,Option<String>>(3)?.unwrap_or_default())}));
            }
            data["series"] = json!(lists);
            data["updated"] = json!(now());
            let cover = row
                .get::<_, Option<String>>(3)?
                .filter(|p| p.starts_with("/metadata/"))
                .map(|p| portrait(metadata, &p))
                .transpose()?;
            covers += usize::from(cover.is_some());
            prepared.push((original, rel, size, data, cover, row.get::<_, String>(6)?));
        }
        ensure!(!prepared.is_empty(), "no matching books");
        // Resolve every destination path again inside the same transaction
        // that will publish the records, after reading all images.
        let tx = dest.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        tx.execute_batch(include_str!("http/catalog.sql"))?;
        let lib: String = tx.query_row(
            "SELECT id FROM libraries WHERE name=? AND id IN (SELECT id FROM mounted_libraries)",
            [library],
            |r| r.get(0),
        )?;
        for (name, bio, image, asin) in profiles {
            let photo = image.as_ref().and_then(|p| pictures.get(p));
            tx.execute(
                "INSERT INTO profiles VALUES(?,?,?,?,?) ON CONFLICT(library,name) DO UPDATE SET
                biography=CASE WHEN biography='' THEN excluded.biography ELSE biography END,
                photo=coalesce(photo,excluded.photo),asin=coalesce(asin,excluded.asin)",
                params![lib, name, bio, photo, asin],
            )?;
        }
        for (original, rel, size, data, cover, external) in prepared {
            let key:String=tx.query_row("SELECT id FROM items WHERE library=? AND active=1 AND json_array_length(tracks)=1
                AND digest NOT LIKE 'copy:%' AND id NOT IN (SELECT item FROM pinned_media)
                AND json_extract(tracks,'$[0].rel')=? AND json_extract(tracks,'$[0].bytes')=?",
                params![lib,rel.to_str(),size],|r|r.get(0)).context("item does not match the scanned path and size")?;
            matched+=tx.execute("INSERT INTO metadata VALUES(?1,?2,?2,1,?3,'Audiobookshelf',?4,?4) ON CONFLICT(item) DO NOTHING",params![key,data.to_string(),now(),cover])?;
            tx.execute(
                "INSERT OR IGNORE INTO edition_aliases VALUES(?,'audiobookshelf',?)",
                params![key, external],
            )?;
            books.insert(original, key);
        }
        ensure!(!books.is_empty(), "no matching books");
        let mut cq=db.prepare("SELECT c.id,c.name,c.description,cb.bookId,cb.\"order\" FROM collections c JOIN collectionBooks cb ON c.id=cb.collectionId")?;
        let mut cr = cq.query([])?;
        while let Some(r) = cr.next()? {
            let original: String = r.get(3)?;
            // A collection spanning roots contributes only its in-scope
            // members. Never create an empty shelf from another library.
            let Some(item) = books.get(&original) else {
                continue;
            };
            let id: String = r.get(0)?;
            groups += tx.execute(
                "INSERT INTO shelves VALUES(?,?,?,?,?) ON CONFLICT(id) DO NOTHING",
                params![
                    id,
                    lib,
                    r.get::<_, String>(1)?,
                    plain(&r.get::<_, Option<String>>(2)?.unwrap_or_default()),
                    now()
                ],
            )?;
            ensure!(
                tx.query_row(
                    "SELECT library=? FROM shelves WHERE id=?",
                    params![lib, id],
                    |r| r.get::<_, bool>(0)
                )?,
                "conflicting collection"
            );
            links += tx.execute(
                "INSERT INTO shelf_books VALUES(?,?,?) ON CONFLICT DO NOTHING",
                params![id, item, r.get::<_, i64>(4)?],
            )?;
        }
        if preview {
            tx.rollback()?
        } else {
            tx.commit()?
        }
        println!(
            "{} books matched, {matched} metadata records added, {photos} portraits, {covers} external covers, {} series, {groups} new collections and {links} memberships ({})",
            books.len(),
            series.len(),
            if preview { "preview" } else { "imported" }
        );
        Ok(())
    }
}
