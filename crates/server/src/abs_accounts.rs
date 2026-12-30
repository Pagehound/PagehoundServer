//! One-time, local-only import. No live upstream service or API sessions.
use crate::storage::Store;
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OpenFlags, TransactionBehavior, params};
use serde::Deserialize;
use std::path::Path;

#[derive(Default)]
pub struct Counts {
    pub total: usize,
    pub enabled: usize,
    pub downloads: usize,
    pub places: usize,
    pub finished: usize,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Permissions {
    download: bool,
    access_all_libraries: bool,
    access_all_tags: bool,
    access_explicit_content: bool,
    libraries_accessible: Vec<serde_json::Value>,
    item_tags_selected: Vec<serde_json::Value>,
}

impl Store {
    pub fn import_abs(
        &self,
        source: &Path,
        library: &str,
        from: &Path,
        to: &Path,
        preview: bool,
    ) -> Result<Counts> {
        let db = Connection::open_with_flags(
            source,
            OpenFlags::SQLITE_OPEN_READ_ONLY
                | OpenFlags::SQLITE_OPEN_NO_MUTEX
                | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )?;
        db.execute_batch("PRAGMA query_only=ON; PRAGMA trusted_schema=OFF; BEGIN;")?;
        let mut query = db.prepare(
            "SELECT id,username,type,isActive,isLocked,permissions,pash FROM users ORDER BY id",
        )?;
        let mut rows = query.query([])?;
        let mut dest = self.connect()?;
        let tx = dest.transaction_with_behavior(TransactionBehavior::Immediate)?;
        ensure!(
            !tx.prepare("SELECT 1 FROM users LIMIT 1")?.exists([])?,
            "import requires a fresh database with no accounts"
        );
        let lib: String = tx
            .query_row("SELECT id FROM libraries WHERE name=? AND id IN (SELECT id FROM mounted_libraries)", [library], |r| {
                r.get(0)
            })
            .context("unknown destination library")?;
        let mut counts = Counts::default();
        while let Some(row) = rows.next()? {
            let id: String = row.get(0)?;
            let name: String = row.get(1)?;
            let role: String = row.get(2)?;
            let enabled: i64 = row.get(3)?;
            let locked: i64 = row.get(4)?;
            ensure!(
                uuid::Uuid::try_parse(&id).is_ok() && !name.trim().is_empty() && name.len() <= 120,
                "invalid source user ID or username"
            );
            ensure!(
                matches!(role.as_str(), "root" | "admin" | "user" | "guest")
                    && matches!(enabled, 0 | 1)
                    && matches!(locked, 0 | 1),
                "unsupported account type or status"
            );
            let p: Permissions = serde_json::from_str(&row.get::<_, String>(5)?)
                .map_err(|_| anyhow::anyhow!("unsupported source permission format"))?;
            // A merged destination library cannot represent narrower source access.
            ensure!(
                p.access_all_libraries
                    && p.access_all_tags
                    && p.access_explicit_content
                    && p.libraries_accessible.is_empty()
                    && p.item_tags_selected.is_empty(),
                "restricted source account needs an explicit access mapping"
            );
            let verifier: String = row.get(6).context("account needs a local password")?;
            ensure!(
                verifier.len() == 60
                    && verifier.is_ascii()
                    && ["$2a$", "$2b$", "$2y$"]
                        .iter()
                        .any(|v| verifier.starts_with(v))
                    && verifier
                        .parse::<bcrypt::HashParts>()
                        .is_ok_and(|h| (4..=14).contains(&h.get_cost())),
                "unsupported local password verifier"
            );
            let active = enabled == 1 && locked == 0;
            tx.execute(
                "INSERT INTO users(id,username,role,hash,active,download) VALUES(?,?,?,?,?,?)",
                params![id, name, role, verifier, active, p.download],
            )?;
            tx.execute(
                "INSERT INTO grants(user,library) VALUES(?,?)",
                params![id, lib],
            )?;
            counts.total += 1;
            counts.enabled += usize::from(active);
            counts.downloads += usize::from(active && p.download);
        }
        ensure!(counts.total > 0, "no source accounts");
        import_progress(&db, &tx, &lib, from, to, &mut counts)?;
        if preview {
            tx.rollback()?;
        } else {
            tx.commit()?;
        }
        Ok(counts)
    }
}

#[derive(Deserialize)]
struct SourceTrack {
    metadata: SourceFile,
    exclude: bool,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SourceFile {
    path: std::path::PathBuf,
    size: u64,
    mtime_ms: f64,
}

fn import_progress(
    db: &Connection,
    tx: &Connection,
    library: &str,
    from: &Path,
    to: &Path,
    counts: &mut Counts,
) -> Result<()> {
    use crate::catalog::{Book, SELECT};
    use std::os::unix::fs::MetadataExt;
    use std::path::Component;
    ensure!(
        from.is_absolute()
            && to
                .components()
                .all(|p| matches!(p, Component::Normal(_) | Component::CurDir)),
        "expected absolute source and relative destination roots"
    );
    let mut places = db.prepare(
        "SELECT p.userId,p.currentTime,p.isFinished,p.hideFromContinueListening,
        CAST(round(unixepoch(p.createdAt,'subsec')*1000) AS INTEGER),
        CAST(round(unixepoch(p.updatedAt,'subsec')*1000) AS INTEGER),
        CAST(round(unixepoch(p.finishedAt,'subsec')*1000) AS INTEGER),
        b.audioFiles,b.duration,p.duration,p.mediaItemType
        FROM mediaProgresses p JOIN books b ON b.id=p.mediaItemId
        JOIN libraryItems i ON i.mediaId=b.id WHERE i.isMissing=0 AND i.isInvalid=0",
    )?;
    let total: i64 = db.query_row("SELECT count(*) FROM mediaProgresses", [], |r| r.get(0))?;
    let mut rows = places.query([])?;
    let mut lookup = tx.prepare(&format!(
        "{SELECT} AND i.library=?2 AND i.kind='audio'
        AND i.digest NOT LIKE 'copy:%' AND i.id NOT IN (SELECT item FROM pinned_media)
        AND json_array_length(i.tracks)=1 AND json_extract(i.tracks,'$[0].rel')=?3"
    ))?;
    while let Some(row) = rows.next()? {
        let user: String = row.get(0)?;
        let seconds: f64 = row.get(1)?;
        let finished: bool = row.get(2)?;
        let hidden: bool = row.get(3)?;
        let created: i64 = row.get(4)?;
        let updated: i64 = row.get(5)?;
        let ended: Option<i64> = row.get(6)?;
        ensure!(
            row.get::<_, String>(10)? == "book",
            "unsupported media type"
        );
        let files: Vec<SourceTrack> = serde_json::from_str(&row.get::<_, String>(7)?)
            .map_err(|_| anyhow::anyhow!("invalid recording metadata"))?;
        let audio: Vec<_> = files.iter().filter(|f| !f.exclude).collect();
        ensure!(
            audio.len() == 1,
            "expected one audio file for each listening position"
        );
        let file = &audio[0].metadata;
        let rel = file
            .path
            .strip_prefix(from)
            .context("recording outside mapped folder")?;
        ensure!(
            rel.components().all(|p| matches!(p, Component::Normal(_))),
            "invalid recording path"
        );
        let folder: std::path::PathBuf = to
            .components()
            .filter(|p| matches!(p, Component::Normal(_)))
            .collect();
        let path = folder.join(rel);
        let mut matched = lookup.query_map(
            params![user, library, path.to_str().context("non-UTF8 path")?],
            Book::from_row,
        )?;
        let book = matched
            .next()
            .transpose()?
            .context("unmatched listening position")?;
        ensure!(matched.next().is_none(), "ambiguous recording");
        let track = &book.tracks[0];
        let m = track.file(&book.root)?.metadata()?;
        let modified = m.mtime() * 1000 + m.mtime_nsec() / 1_000_000;
        ensure!(
            file.size == track.bytes && (file.mtime_ms - modified as f64).abs() <= 1.,
            "source recording stamp differs from the scan"
        );
        let duration: f64 = row.get(8)?;
        let reported: f64 = row.get(9)?;
        ensure!(
            duration > 0.
                && (duration - reported).abs() <= 1.
                && (duration - track.secs).abs() <= 1.
                && (0.0..=duration + 0.001).contains(&seconds)
                && seconds <= track.secs + 1.,
            "unexpected recording duration or position"
        );
        tx.execute("INSERT INTO places(user,item,seconds,revision,started,updated,finished,finished_at,hidden)
            VALUES(?,?,?,1,?,?,?,?,?)",params![user,book.id,seconds,created,updated,finished,ended,hidden])?;
        tx.execute(
            "INSERT INTO events(user,item,revision,seconds,updated) VALUES(?,?,1,?,?)",
            params![user, book.id, seconds, updated],
        )?;
        counts.places += 1;
        counts.finished += usize::from(finished);
    }
    ensure!(
        counts.places as i64 == total,
        "missing or invalid source recordings"
    );
    Ok(())
}
