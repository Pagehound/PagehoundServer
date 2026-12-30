use crate::storage::{Store, id, now};
use anyhow::{Context, Result, ensure};
use lofty::{
    config::ParseOptions,
    file::{AudioFile, TaggedFile, TaggedFileExt},
    mp4::{Mp4Codec, Mp4File},
    mpeg::{Layer, MpegFile},
    tag::Accessor,
};
use rusqlite::{Connection, params};
use rustix::fs::{CWD, Mode, OFlags, ResolveFlags, openat2};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs::{File, Metadata},
    io::{Read, Seek},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};
use walkdir::WalkDir;

#[cfg(test)]
mod moves;
mod pins;

#[derive(Clone, Serialize, Deserialize, Debug, PartialEq)]
pub struct Track {
    pub rel: String,
    pub mime: String,
    pub bytes: u64,
    pub secs: f64,
    pub title: String,
    pub number: Option<u32>,
    total: Option<u32>,
    disc: u32,
    discs: Option<u32>,
    pub digest: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chapters: Option<Vec<(f64, String)>>,
    stamp: String,
    // This exists only on inspected drafts. Persist object identity separately
    // from the track and never send it to a reader.
    #[serde(skip)]
    staging_hash: Option<String>,
    pub(crate) album: String,
    pub(crate) author: String,
}
#[derive(Clone, Debug)]
pub struct Book {
    pub id: String,
    pub library: String,
    pub title: String,
    pub author: String,
    pub kind: String,
    pub tracks: Vec<Track>,
    pub added: i64,
    pub root: String,
    pub info: serde_json::Value,
}
impl Book {
    pub fn duration(&self) -> f64 {
        self.tracks.iter().map(|t| t.secs).sum()
    }
    pub fn size(&self) -> u64 {
        self.tracks.iter().map(|t| t.bytes).sum()
    }
    pub fn from_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        let tracks = serde_json::from_str(&r.get::<_, String>(5)?).map_err(|e| {
            rusqlite::Error::FromSqlConversionFailure(5, rusqlite::types::Type::Text, Box::new(e))
        })?;
        Ok(Self {
            id: r.get(0)?,
            library: r.get(1)?,
            title: r.get(2)?,
            author: r.get(3)?,
            kind: r.get(4)?,
            tracks,
            added: r.get(6)?,
            root: r.get(7)?,
            info: serde_json::from_str(&r.get::<_, String>(8)?).map_err(|e| {
                rusqlite::Error::FromSqlConversionFailure(
                    8,
                    rusqlite::types::Type::Text,
                    Box::new(e),
                )
            })?,
        })
    }
}
pub const SELECT: &str = "SELECT i.id,i.library,i.title,i.author,i.kind,i.tracks,i.added,
    coalesce((SELECT root FROM pinned_media WHERE item=i.id),l.root),'{}'
    FROM items i JOIN libraries l ON l.id=i.library JOIN grants g ON g.library=i.library WHERE i.active=1 AND g.user=?1";

pub(crate) fn stamp(m: &Metadata) -> String {
    format!(
        "{}:{}:{}:{}:{}:{}:{}",
        m.dev(),
        m.ino(),
        m.size(),
        m.mtime(),
        m.mtime_nsec(),
        m.ctime(),
        m.ctime_nsec()
    )
}

pub(crate) fn open(root: &Path, path: &str) -> Result<File> {
    let dir = openat2(
        CWD,
        root,
        OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
        ResolveFlags::NO_SYMLINKS,
    )?;
    let f = File::from(openat2(
        dir,
        path,
        OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
        ResolveFlags::BENEATH | ResolveFlags::NO_SYMLINKS,
    )?);
    ensure!(f.metadata()?.is_file(), "expected regular media");
    Ok(f)
}
impl Track {
    pub(crate) fn output(root: &Path, key: String, mime: &str) -> Result<Self> {
        let meta = open(root, &key)?.metadata()?;
        ensure!(meta.len() > 0, "Empty artifact");
        Ok(Self {
            digest: key.clone(),
            rel: key,
            mime: mime.into(),
            bytes: meta.len(),
            stamp: stamp(&meta),
            staging_hash: None,
            secs: 0.,
            title: String::new(),
            number: None,
            total: None,
            disc: 1,
            discs: None,
            chapters: None,
            album: String::new(),
            author: String::new(),
        })
    }
    pub fn matches(&self, m: &Metadata) -> bool {
        if self.stamp.starts_with("sealed:") {
            Self::sealed_stamp(m).is_ok_and(|s| s == self.stamp)
        } else {
            self.stamp == stamp(m)
        }
    }
    // Creating or dropping another hard link changes ctime, even during
    // playback. Only server-owned read-only objects may use this stamp.
    pub(crate) fn sealed_stamp(m: &Metadata) -> Result<String> {
        ensure!(
            m.is_file() && m.mode() & 0o7777 == 0o400,
            "Mutable managed file"
        );
        Ok(format!(
            "sealed:{}:{}:{}:{}:{}",
            m.dev(),
            m.ino(),
            m.size(),
            m.mtime(),
            m.mtime_nsec()
        ))
    }
    pub(crate) fn seal(&mut self, m: &Metadata) -> Result<()> {
        ensure!(self.bytes == m.len(), "Managed size changed");
        self.stamp = Self::sealed_stamp(m)?;
        self.staging_hash = None;
        Ok(())
    }
    pub(crate) fn verified_hash(&self, root: &Path) -> Result<String> {
        let mut f = open(root, &self.rel)?;
        let m = f.metadata()?;
        ensure!(m.len() == self.bytes, "Managed size changed");
        if let Some(hash) = &self.staging_hash
            && self.matches(&m)
        {
            return Ok(hash.clone());
        }
        // A previous attempt can have linked this draft and rolled back.
        // Recheck both identities before accepting a changed stamp.
        let mut hash = Sha256::new();
        ensure!(
            track_hashes(&mut f, self.bytes, Some(&mut hash))? == self.digest
                && stamp(&m) == stamp(&f.metadata()?),
            "Changed upload"
        );
        Ok(format!("{:x}", hash.finalize()))
    }
    pub fn file(&self, root: &str) -> Result<File> {
        // A library marker must never resolve relative to the server process.
        ensure!(Path::new(root).is_absolute(), "missing media root");
        let f = open(Path::new(root), &self.rel)?;
        if self.stamp.starts_with("sealed:") {
            f.lock_shared()?;
        }
        ensure!(self.matches(&f.metadata()?), "recording changed");
        Ok(f)
    }
    pub fn filename(&self) -> &str {
        self.rel.rsplit('/').next().unwrap_or_default()
    }
}
fn package(f: &mut File) -> Result<(String, String)> {
    let mut zip = zip::ZipArchive::new(f)?;
    ensure!(zip.len() < 50000, "large EPUB index");
    let mut read = |path: &str| -> Result<String> {
        ensure!(
            path.split('/').all(|s| !matches!(s, "" | "." | "..")),
            "invalid package path"
        );
        let mut s = String::new();
        ensure!(
            zip.by_name(path)?.take(2_097_153).read_to_string(&mut s)? <= 2_097_152,
            "oversize XML"
        );
        Ok(s)
    };
    let container = read("META-INF/container.xml")?;
    let doc = roxmltree::Document::parse(&container)?;
    let file = doc
        .descendants()
        .find(|n| n.has_tag_name("rootfile"))
        .and_then(|n| n.attribute("full-path"))
        .context("missing rootfile")?;
    let opf = read(file)?;
    let doc = roxmltree::Document::parse(&opf)?;
    let field = |tag: &str| {
        doc.descendants()
            .find(|n| n.has_tag_name(tag))
            .and_then(|n| n.text())
            .unwrap_or_default()
            .trim()
            .to_owned()
    };
    ensure!(
        doc.descendants().any(|n| n.has_tag_name("itemref")),
        "missing spine"
    );
    Ok((field("title"), field("creator")))
}

fn chapter_list(f: &mut File, secs: f64) -> Vec<(f64, String)> {
    let mut out = vec![];
    if f.rewind().is_ok()
        && let Ok(tag) = mp4ameta::Tag::read_with(
            f,
            &mp4ameta::ReadConfig {
                read_chapter_list: true,
                read_chapter_track: true,
                ..mp4ameta::ReadConfig::NONE
            },
        )
    {
        for ch in tag.chapters().iter().take(4096) {
            let at = ch.start.as_secs_f64();
            if at < secs {
                out.push((at, ch.title.chars().take(256).collect()))
            }
        }
    }
    out.sort_by(|a, b| a.0.total_cmp(&b.0));
    out.dedup_by(|a, b| a.0 == b.0);
    out
}
pub(crate) fn inspect(
    root: &Path,
    rel: String,
    ext: &str,
    cache: &HashMap<String, Track>,
) -> Result<Track> {
    inspect_file(root, rel, ext, cache, false)
}
pub(crate) fn inspect_upload(root: &Path, rel: String, ext: &str) -> Result<Track> {
    inspect_file(root, rel, ext, &HashMap::new(), true)
}
fn inspect_file(
    root: &Path,
    rel: String,
    ext: &str,
    cache: &HashMap<String, Track>,
    staging: bool,
) -> Result<Track> {
    let mut f = open(root, &rel)?;
    let m = f.metadata()?;
    if let Some(t) = cache.get(&rel).filter(|t| t.matches(&m)) {
        let mut t = t.clone();
        if t.mime == "audio/mp4" && t.chapters.is_none() {
            t.chapters = Some(chapter_list(&mut f, t.secs));
        }
        return Ok(t);
    }
    ensure!(m.len() > 0, "empty media");
    let mut t = Track {
        rel,
        bytes: m.len(),
        secs: 0.,
        stamp: stamp(&m),
        staging_hash: None,
        mime: String::new(),
        title: String::new(),
        author: String::new(),
        album: String::new(),
        number: None,
        total: None,
        disc: 1,
        discs: None,
        digest: String::new(),
        chapters: None,
    };
    if ext == "epub" {
        (t.title, t.author) = package(&mut f)?;
        t.mime = "application/epub+zip".into();
    } else {
        let opts = ParseOptions::new().read_cover_art(false);
        let file: TaggedFile = if ext == "mp3" {
            let a = MpegFile::read_from(&mut f, opts)?;
            ensure!(
                matches!(a.properties().layer(), Layer::Layer3),
                "expected MP3"
            );
            t.mime = "audio/mpeg".into();
            a.into()
        } else {
            let a = Mp4File::read_from(&mut f, opts)?;
            ensure!(
                matches!(a.properties().codec(), Some(Mp4Codec::AAC)),
                "expected AAC"
            );
            t.mime = "audio/mp4".into();
            a.into()
        };
        t.secs = file.properties().duration().as_secs_f64();
        ensure!(t.secs > 0., "missing duration");
        if let Some(tag) = file.primary_tag().or_else(|| file.first_tag()) {
            t.title = tag.title().unwrap_or_default().trim().to_owned();
            t.author = tag.artist().unwrap_or_default().trim().to_owned();
            t.album = tag.album().unwrap_or_default().trim().to_owned();
            t.number = tag.track();
            t.total = tag.track_total();
            t.disc = tag.disk().unwrap_or(1);
            t.discs = tag.disk_total();
        }
    }
    if t.mime == "audio/mp4" {
        t.chapters = Some(chapter_list(&mut f, t.secs));
    }
    if t.title.is_empty() {
        t.title = Path::new(&t.rel)
            .file_stem()
            .context("missing file stem")?
            .to_string_lossy()
            .into_owned();
    }
    ensure!(
        t.title.len() + t.author.len() + t.album.len() <= 16384,
        "oversized metadata"
    );
    f.rewind()?;
    if staging {
        let mut hash = Sha256::new();
        t.digest = track_hashes(&mut f, t.bytes, Some(&mut hash))?;
        t.staging_hash = Some(format!("{:x}", hash.finalize()));
    } else {
        t.digest = track_digest(&mut f, t.bytes)?;
    }
    ensure!(t.matches(&f.metadata()?), "media changed during read");
    Ok(t)
}

pub(crate) fn track_digest(f: &mut impl Read, len: u64) -> Result<String> {
    track_hashes(f, len, None)
}
fn track_hashes(f: &mut impl Read, len: u64, mut exact: Option<&mut Sha256>) -> Result<String> {
    let mut hash = Sha256::new();
    hash.update(format!("{}:", len));
    let mut remaining = len;
    let mut block = vec![0; 524288];
    while remaining > 0 {
        let n = remaining.min(block.len() as u64) as usize;
        f.read_exact(&mut block[..n])?;
        if let Some(h) = &mut exact {
            h.update(&block[..n]);
        }
        hash.update(format!("{:x}", Sha256::digest(&block[..n])));
        remaining -= n as u64;
    }
    Ok(format!("{:x}", hash.finalize()))
}

#[test]
fn mobile_file_identity_crosses_block_boundaries() {
    // Same vector as Sniff Reader MediaIdentityTest.
    let data = (0..524307).map(|i| (i % 251) as u8).collect::<Vec<_>>();
    let hash = track_digest(&mut data.as_slice(), data.len() as u64).unwrap();
    assert_eq!(
        hash,
        "7b934e1e04e979d3d3835582dcb3569d41faf47647490c425aa9a767d01d2a2e"
    );
    assert_eq!(
        format!("{:x}", Sha256::digest(hash.as_bytes())),
        "69961920727ae73845a0187e7c83d468ae61856dcfc3a365a107439a58f72d3d"
    );
}

fn number(t: &Track) -> Option<u32> {
    t.number.or_else(|| {
        let prefix = t.filename().split(|c: char| !c.is_ascii_digit()).next()?;
        if prefix.len() > 3 {
            return None;
        }
        prefix.parse().ok()
    })
}
fn group(t: &Track) -> String {
    if t.mime != "audio/mpeg" || number(t).is_none() {
        return format!("single:{}", t.rel);
    }
    let mut folder = Path::new(&t.rel).parent().unwrap_or(Path::new(""));
    if t.discs.is_some_and(|n| n > 1)
        && !t.album.is_empty()
        && folder
            .file_name()
            .and_then(|s| s.to_str())
            .is_some_and(|s| {
                let s = s.to_lowercase();
                s.starts_with("cd") || s.starts_with("disc") || s.starts_with("disk")
            })
    {
        folder = folder.parent().unwrap_or(folder)
    }
    format!("tracks:{}\0{}\0{}", folder.display(), t.album, t.author)
}

pub(crate) fn recording(ts: &[Track]) -> String {
    format!(
        "{:x}",
        Sha256::digest(
            ts.iter()
                .map(|t| t.digest.as_str())
                .collect::<Vec<_>>()
                .join("|")
        )
    )
}
pub(crate) fn consistent_album(ts: &[Track]) -> bool {
    for field in [
        |t: &Track| t.album.to_lowercase(),
        |t: &Track| t.author.to_lowercase(),
    ] {
        let mut tags = ts.iter().map(field).filter(|s| !s.is_empty());
        if let Some(first) = tags.next()
            && tags.any(|tag| tag != first)
        {
            return false;
        }
    }
    true
}
pub(crate) fn ordered(ts: &mut [Track]) -> bool {
    if ts.is_empty() || ts.len() > 4096 {
        return false;
    }
    // Only MP3s are grouped into multi-file recordings. AAC containers
    // can carry track totals from the original chapters after concatenation.
    if ts.len() == 1 && ts[0].mime == "audio/mp4" {
        return true;
    }
    // A lone untagged title may be a number. Treat a zero-padded
    // prefix as track evidence even if the first track is missing.
    if ts.len() == 1
        && ts[0].number.is_none()
        && !(ts[0].mime == "audio/mpeg"
            && ts[0].filename().starts_with('0')
            && number(&ts[0]).is_some())
    {
        return ts[0].total.is_none_or(|t| t <= 1) && ts[0].discs.is_none_or(|d| d <= 1);
    }
    ts.sort_by_key(|t| (t.disc, number(t)));
    let discs = ts.last().unwrap().disc;
    if discs == 0
        || discs as usize > ts.len()
        || ts.iter().any(|t| t.discs.is_some_and(|d| d != discs))
    {
        return false;
    }
    let mut disc = 0;
    for set in ts.chunk_by(|a, b| a.disc == b.disc) {
        disc += 1;
        for (i, t) in set.iter().enumerate() {
            if t.disc != disc
                || number(t) != Some(i as u32 + 1)
                || t.total.is_some_and(|n| n as usize != set.len())
            {
                return false;
            }
        }
    }
    true
}

#[derive(Default, Debug)]
pub struct Report {
    pub libraries: usize,
    pub found: usize,
    pub skipped: usize,
    pub unchanged: usize,
}
impl Store {
    pub fn scan(&self, preview: bool) -> Result<Report> {
        let lock = File::open(&self.0)?;
        lock.try_lock().context("scan already in progress")?;
        let mut c = self.connect()?;
        let libraries = c
            .prepare("SELECT id,root FROM mounted_libraries")?
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut report = Report::default();
        for (lib, root) in libraries {
            report.libraries += 1;
            if let Err(error) = scan_root(&mut c, &lib, Path::new(&root), preview, &mut report) {
                report.unchanged += 1;
                let reason = if error.is::<rusqlite::Error>() {
                    "database operation failed"
                } else if error.is::<walkdir::Error>() {
                    "directory traversal failed"
                } else if !Path::new(&root).is_dir() {
                    "missing mount"
                } else {
                    "unsupported path or metadata"
                };
                eprintln!(
                    "Library {} kept at its last successful scan ({reason}).",
                    report.libraries
                );
            }
        }
        if !preview {
            pins::refresh(&mut c)?;
        }
        Ok(report)
    }
}

pub(crate) fn scan_entry(entry: &walkdir::DirEntry) -> bool {
    if entry.file_type().is_dir()
        && entry
            .file_name()
            .as_encoded_bytes()
            .starts_with(b".pagehound-delete-")
    {
        eprintln!(
            "Skipped a Pagehound deletion folder. Check for unfinished cleanup before removing it."
        );
        return false;
    }
    true
}

fn scan_root(
    c: &mut Connection,
    lib: &str,
    root: &Path,
    preview: bool,
    report: &mut Report,
) -> Result<()> {
    ensure!(root.is_dir() && !root.is_symlink(), "missing media root");
    let mut cache = HashMap::new();
    let mut existing = HashMap::new();
    let mut paths = HashMap::new();
    let mut group_sizes = HashMap::new();
    let mut absent = HashMap::<String, Vec<(usize, HashSet<String>)>>::new();
    {
        let mut q =
            c.prepare("SELECT id,digest,tracks,active FROM items WHERE library=? AND active<>0 AND digest NOT LIKE 'copy:%'
                AND id NOT IN (SELECT item FROM pinned_media)")?;
        for result in q.query_map([lib], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, i32>(3)?,
            ))
        })? {
            let (id, digest, json, active) = result?;
            let tracks = serde_json::from_str::<Vec<Track>>(&json)?;
            if let Some(first) = tracks.first() {
                if active == 1 {
                    group_sizes.insert(group(first), tracks.len());
                } else if tracks.len() > 1 {
                    absent.entry(group(first)).or_default().push((
                        tracks.len(),
                        tracks.iter().map(|t| t.digest.clone()).collect(),
                    ));
                }
            }
            for t in tracks {
                paths
                    .entry(id.clone())
                    .or_insert_with(Vec::new)
                    .push(t.rel.clone());
                cache.insert(t.rel.clone(), t);
            }
            existing.insert(digest, id);
        }
    }
    let mut groups: BTreeMap<String, Vec<Track>> = BTreeMap::new();
    let mut skipped = 0;
    let mut incomplete = HashSet::new();
    for entry in WalkDir::new(root)
        .follow_links(false)
        .follow_root_links(false)
        .into_iter()
        .filter_entry(scan_entry)
    {
        let entry = entry.context("directory read failed")?;
        if !entry.file_type().is_file() {
            continue;
        }
        let ext = entry
            .path()
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        if !matches!(ext.as_str(), "epub" | "m4b" | "m4a" | "mp3") {
            continue;
        }
        let rel = entry
            .path()
            .strip_prefix(root)?
            .to_str()
            .context("expected UTF-8 path")?
            .to_string();
        match inspect(root, rel.clone(), &ext, &cache) {
            Ok(t) => groups.entry(group(&t)).or_default().push(t),
            Err(_) => {
                incomplete.insert(rel);
                skipped += 1;
            }
        }
    }
    let mut found = Vec::new();
    let mut seen = HashSet::new();
    let mut observed = HashSet::new();
    for (group_key, mut ts) in groups {
        let shrank = group_sizes.get(&group_key).is_some_and(|n| *n > ts.len());
        let declared_complete = ts.iter().all(|t| t.total.is_some());
        // A missing album can return one file at a time. Its known tracks
        // are evidence of a partial remount, not a new shorter edition.
        let partial_return = absent.get(&group_key).is_some_and(|prior| {
            prior.iter().any(|(len, hashes)| {
                *len > ts.len() && ts.iter().all(|t| hashes.contains(&t.digest))
            })
        });
        if partial_return || (shrank && !declared_complete) || !ordered(&mut ts) {
            incomplete.extend(ts.iter().map(|t| t.rel.clone()));
            skipped += 1;
            continue;
        }
        observed.extend(ts.iter().map(|t| t.rel.clone()));
        let digest = recording(&ts);
        if !seen.insert(digest.clone()) {
            continue;
        }
        let first = &ts[0];
        let title = if ts.len() > 1 && first.album.is_empty() {
            PathBuf::from(&first.rel)
                .parent()
                .and_then(|p| p.file_name())
                .and_then(|p| p.to_str())
                .unwrap_or(&first.title)
                .to_owned()
        } else if !first.album.is_empty() {
            first.album.clone()
        } else {
            first.title.clone()
        };
        let kind = if first.mime.starts_with("audio/") {
            "audio"
        } else {
            "epub"
        };
        found.push((
            digest,
            title,
            first.author.clone(),
            kind,
            serde_json::to_string(&ts)?,
        ));
    }
    report.skipped += skipped;
    report.found += found.len();
    // A missing mount or incomplete group must not silently retire a recording.
    if found.is_empty() && !existing.is_empty() {
        report.unchanged += 1;
        return Ok(());
    }
    // Retain previous rows only for the affected recordings. A bad file
    // elsewhere must not freeze successful additions or replacements.
    let mut kept = false;
    existing.retain(|digest, item| {
        let affected = !seen.contains(digest)
            && paths[item].iter().any(|p| incomplete.contains(p))
            && !paths[item].iter().any(|p| observed.contains(p));
        kept |= affected;
        !affected
    });
    report.unchanged += usize::from(kept);
    if preview {
        return Ok(());
    }
    let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    // Registration can change during the filesystem walk. The same path
    // re-added under a new library ID must start with its own fresh scan.
    if !tx
        .prepare("SELECT 1 FROM mounted_libraries WHERE id=? AND root=?")?
        .exists(params![lib, root.to_str().context("expected UTF-8 root")?])?
    {
        return Ok(());
    }
    for (digest, title, author, kind, tracks) in found {
        // A move or upload can have claimed the same recording during the
        // walk. A local duplicate must never take over a pinned source.
        if tx
            .prepare_cached(
                "SELECT 1 FROM items WHERE library=?1 AND active IN (1,2) AND
            ((digest=?2 AND id IN (SELECT item FROM pinned_media)) OR digest='copy:upload:'||?2
            OR (json_array_length(?3)=1 AND digest='copy:'||json_extract(?3,'$[0].digest')))",
            )?
            .exists(params![lib, digest, tracks])?
        {
            existing.remove(&digest);
            continue;
        }
        if let Some(prev) = existing.remove(&digest) {
            tx.execute(
                "UPDATE items SET tracks=?1,title=?2,author=?3,active=1 WHERE id=?4 AND library=?5 AND digest=?6
                 AND active<>0 AND (active<>1 OR tracks<>?1) AND id NOT IN (SELECT item FROM pinned_media)",
                params![tracks, title, author, prev, lib, digest],
            )?;
        } else {
            tx.execute(
                "INSERT INTO items VALUES(?,?,?,1,?,?,?,?,?)",
                params![id(), lib, digest, now(), title, author, kind, tracks],
            )?;
        }
    }
    for retired in existing.into_values() {
        // Only a proven replacement permanently retires an identity. A missing
        // submount can come back with the same bytes and the same saved place.
        let replaced = paths[&retired].iter().any(|p| observed.contains(p));
        let active = if replaced { 0 } else { 2 };
        if tx.execute(
            "UPDATE items SET active=? WHERE id=? AND library=? AND active<>0 AND digest NOT LIKE 'copy:%'
             AND id NOT IN (SELECT item FROM pinned_media)",
            params![active, retired, lib],
        )? == 0
        {
            continue;
        }
        tx.execute("DELETE FROM playback WHERE item=?", [&retired])?;
    }
    tx.commit()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chapter_totals_in_a_single_aac_file_are_not_missing_mp3_tracks() {
        let mut track = Track {
            rel: "Book.m4a".into(),
            mime: "audio/mp4".into(),
            bytes: 123,
            secs: 456.,
            title: "Book".into(),
            number: Some(1),
            total: Some(54),
            disc: 1,
            discs: None,
            digest: String::new(),
            chapters: None,
            stamp: String::new(),
            staging_hash: None,
            album: String::new(),
            author: String::new(),
        };
        assert!(ordered(std::slice::from_mut(&mut track)));
        track.mime = "audio/mpeg".into();
        track.rel = "01.mp3".into();
        track.album = "One".into();
        let mut other = track.clone();
        other.album = "Two".into();
        assert!(!consistent_album(&[track.clone(), other.clone()]));
        other.album.clear();
        assert!(consistent_album(&[track.clone(), other]));
        assert!(!ordered(std::slice::from_mut(&mut track)));
    }
}
