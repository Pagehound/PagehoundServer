//! Uploads are private drafts until the owner confirms the inspected edition.
//! No filesystem path is accepted from the client.
use super::*;
use crate::{
    catalog::{self, Track},
    storage::uploads as files,
};
use axum::{Extension, extract::FromRequestParts, http::request::Parts};
use std::{
    collections::{HashMap, HashSet},
    fs::File,
    io::Write,
};
use tempfile::TempDir;
pub(super) const CHUNK: usize = 8 << 20;
const FULL: Error = Error(Code::INSUFFICIENT_STORAGE);
const INVALID: Error = Error(Code::UNPROCESSABLE_ENTITY);
const IDLE: Duration = Duration::from_secs(1800);

#[derive(Deserialize)]
struct Part {
    name: String,
    size: u64,
}
#[derive(Deserialize)]
pub(super) struct Manifest {
    library: String,
    files: Vec<Part>,
}
impl Manifest {
    fn size(&self) -> Api<u64> {
        if !(1..=files::FILES).contains(&self.files.len()) {
            return Err(BAD);
        }
        let mut names = HashSet::new();
        let mut size = 0u64;
        for f in &self.files {
            let ext = files::extension(&f.name).map_err(|_| BAD)?;
            if f.size == 0
                || ext == "epub" && f.size > files::EPUB
                || self.files.len() > 1 && ext != "mp3"
                || !names.insert(f.name.to_lowercase())
            {
                return Err(BAD);
            }
            size = size
                .checked_add(f.size)
                .filter(|&s| s <= files::LIMIT)
                .ok_or(BAD)?;
        }
        Ok(size)
    }
}
struct Draft {
    manifest: Manifest,
    _lock: File,
    dir: Option<TempDir>,
    written: u64,
    index: usize,
    offset: u64,
    tracks: Vec<Track>,
}
struct Slot {
    user: String,
    login: String,
    library: String,
    touched: Instant,
    reserved: u64,
    draft: Arc<Mutex<Draft>>,
}
#[derive(Default)]
pub(in crate::http) struct Uploads(Mutex<HashMap<String, Slot>>);
impl Uploads {
    pub(super) fn discard(&self, login: &str) {
        if let Ok(mut drafts) = self.0.lock() {
            drafts.retain(|_, s| s.login != login);
        }
    }
    fn get(&self, key: &str, u: &User, c: &Connection) -> Api<Arc<Mutex<Draft>>> {
        let (library, draft) = {
            let mut map = self.0.lock().map_err(|_| BUSY)?;
            let slot = map
                .get_mut(key)
                .filter(|s| s.login == u.login && s.touched.elapsed() < IDLE)
                .ok_or(MISSING)?;
            slot.touched = Instant::now();
            (slot.library.clone(), slot.draft.clone())
        };
        allow(c, u, &library)?;
        Ok(draft)
    }
}
pub(in crate::http) fn sweep(s: &App) {
    let weak = Arc::downgrade(s);
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(60)).await;
            let Some(s) = weak.upgrade() else { break };
            prune(&s).await;
        }
    });
}

// Access tokens rotate hourly. Drafts belong to the device login, so a refresh
// must not lose an upload. Each operation still requires unexpired access.
fn retain_live(c: &Connection, drafts: &mut HashMap<String, Slot>) -> Api<()> {
    let mut st = c.prepare(
        "SELECT 1 FROM logins l JOIN effective_permissions p ON p.id=l.user
         JOIN grants g ON g.user=l.user JOIN users u ON u.id=l.user
         WHERE l.id=?1 AND l.expires>?2 AND g.library=?3 AND p.upload AND u.active
         AND (l.access_until>?2 OR EXISTS(SELECT 1 FROM native_devices WHERE login=l.id))",
    )?;
    drafts.retain(|_, slot| {
        slot.touched.elapsed() < IDLE
            && st
                .exists(params![slot.login, now(), slot.library])
                .unwrap_or(true)
    });
    Ok(())
}

pub(super) async fn prune(s: &App) {
    let app = s.clone();
    let _ = s
        .run(move |c| {
            let mut drafts = app.uploads.0.lock().map_err(|_| BUSY)?;
            retain_live(c, &mut drafts)
        })
        .await;
}

fn allow(c: &Connection, u: &User, lib: &str) -> Api<()> {
    if !rights(c, u)?.upload
        || !c
            .prepare("SELECT 1 FROM grants WHERE user=? AND library=?")?
            .exists(params![u.id, lib])?
    {
        return Err(FORBIDDEN);
    }
    Ok(())
}
// This extension is installed on the native router only. The choice of
// authentication method never comes from request headers or form fields.
#[derive(Clone)]
struct DeviceRoute;
pub(super) fn native_routes(limit: usize) -> Router<App> {
    Router::new()
        .route("/v1/uploads", post(begin))
        .route("/v1/uploads/{id}/check", post(check))
        .route("/v1/uploads/{id}/publish", post(publish))
        .route("/v1/uploads/{id}/cancel", post(cancel))
        .layer(DefaultBodyLimit::max(limit))
        .route(
            "/v1/uploads/{id}/chunk/{offset}",
            post(chunk).layer(DefaultBodyLimit::max(CHUNK)),
        )
        .layer(Extension(DeviceRoute))
}

pub(super) enum Session {
    Browser(String),
    Device(HeaderMap),
}
impl FromRequestParts<App> for Session {
    type Rejection = Error;
    async fn from_request_parts(parts: &mut Parts, s: &App) -> Api<Self> {
        let h = &parts.headers;
        if parts.extensions.get::<DeviceRoute>().is_some() {
            bearer(h)?;
            return Ok(Self::Device(h.clone()));
        }
        let key = h
            .get("x-pagehound-csrf")
            .and_then(|v| v.to_str().ok())
            .ok_or(FORBIDDEN)?;
        Ok(Self::Browser(validate(s, h, key)?))
    }
}
impl Session {
    async fn read<T: Send + 'static>(
        &self,
        s: &App,
        work: impl FnOnce(&Connection, &User) -> Api<T> + Send + 'static,
    ) -> Api<T> {
        match self {
            Self::Browser(raw) => request(s, raw.clone(), false, move |c, u, _| work(c, u)).await,
            Self::Device(h) => manage::request(s, h, false, work).await,
        }
    }
}
pub(super) async fn begin(
    State(s): State<App>,
    session: Session,
    Json(m): Json<Manifest>,
) -> Reply {
    let a = s.clone();
    let (result, login) = session
        .read(&s, move |c, u| {
            allow(c, u, &m.library)?;
            let size = m.size()?;
            let mut map = a.uploads.0.lock().map_err(|_| BUSY)?;
            retain_live(c, &mut map)?;
            if map.len() >= 4 || map.values().any(|s| s.user == u.id) {
                return Err(BUSY);
            }
            let pending: u64 = map.values().map(|s| s.reserved).sum();
            if pending + size > files::space(&a.store.0).map_err(|_| FULL)? {
                return Err(FULL);
            }
            let key = id();
            let dir = files::stage(&a.store).map_err(|_| FULL)?;
            let lock = File::open(dir.path()).map_err(|_| FULL)?;
            lock.try_lock().map_err(|_| BUSY)?;
            File::create_new(dir.path().join(".pending")).map_err(|_| FULL)?;
            map.insert(
                key.clone(),
                Slot {
                    user: u.id.clone(),
                    login: u.login.clone(),
                    library: m.library.clone(),
                    touched: Instant::now(),
                    reserved: size,
                    draft: Arc::new(Mutex::new(Draft {
                        manifest: m,
                        _lock: lock,
                        dir: Some(dir),
                        written: 0,
                        index: 0,
                        offset: 0,
                        tracks: vec![],
                    })),
                },
            );
            Ok((Json(json!({"id":key})), u.login.clone()))
        })
        .await?;
    if matches!(session, Session::Device(_)) {
        sessions::after(&s, login).await;
    }
    Ok(result)
}
pub(super) async fn chunk(
    State(s): State<App>,
    session: Session,
    Path((key, offset)): Path<(String, u64)>,
    bytes: axum::body::Bytes,
) -> Api<Code> {
    let a = s.clone();
    let lookup = key.clone();
    let slot = session
        .read(&s, move |c, u| a.uploads.get(&lookup, u, c))
        .await?;
    tokio::task::spawn_blocking(move || {
        let mut d = slot.try_lock().map_err(|_| BUSY)?;
        let part = d.manifest.files.get(d.index).ok_or(CONFLICT)?;
        let n = bytes.len() as u64;
        if offset != d.written || n != (part.size - d.offset).min(CHUNK as u64) {
            return Err(CONFLICT);
        }
        let done = d.offset + n == part.size;
        let path = d.dir.as_ref().ok_or(MISSING)?.path().join(&part.name);
        if files::space(&s.store.0).map_err(|_| FULL)? < n {
            return Err(FULL);
        }
        let mut f = File::options()
            .append(true)
            .create_new(d.offset == 0)
            .open(path)
            .map_err(|_| FULL)?;
        if f.metadata().map_err(|_| FULL)?.len() != d.offset {
            return Err(CONFLICT);
        }
        f.write_all(&bytes).map_err(|_| FULL)?;
        if done {
            f.sync_all().map_err(|_| FULL)?;
            d.offset = 0;
            d.index += 1
        } else {
            d.offset += n
        }
        d.written += n;
        s.uploads
            .0
            .lock()
            .map_err(|_| BUSY)?
            .get_mut(&key)
            .ok_or(MISSING)?
            .reserved -= n;
        Ok(Code::NO_CONTENT)
    })
    .await
    .map_err(|_| BUSY)?
}
pub(super) async fn check(
    State(s): State<App>,
    session: Session,
    Path(key): Path<String>,
) -> Reply {
    let a = s.clone();
    let lookup = key.clone();
    let slot = session
        .read(&s, move |c, u| a.uploads.get(&lookup, u, c))
        .await?;
    let permit = s
        .inspections
        .clone()
        .try_acquire_owned()
        .map_err(|_| BUSY)?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        inspect(&slot)
    })
    .await
    .map_err(|_| INVALID)??;
    let a = s.clone();
    session.read(&s,move|c,u|{
        let slot=a.uploads.get(&key,u,c)?;
        let d=slot.try_lock().map_err(|_|BUSY)?;
        let first=d.tracks.first().ok_or(CONFLICT)?;
        let mut title=if first.album.is_empty(){first.title.clone()}else{first.album.clone()};
        let mut author=first.author.clone();
        let mut restoring=false;
        if let Some((id,state))=existing(c,&d,&catalog::recording(&d.tracks))?{
            if state!=2{return Err(CONFLICT)}
            (title,author)=c.query_row("SELECT title,author FROM editions WHERE id=?",[id],|r|Ok((r.get(0)?,r.get(1)?)))?;
            restoring=true;
        }
        Ok(Json(json!({"files":d.tracks.iter().map(|t|&t.rel).collect::<Vec<_>>(),"title":title,"author":author,"restoring":restoring})))
    }).await
}
fn existing(c: &Connection, d: &Draft, digest: &str) -> Api<Option<(String, i64)>> {
    Ok(c.query_row(
        "SELECT id,active FROM items WHERE library=?1 AND active<>0 AND
        (digest IN (?2,'copy:upload:'||?2) OR (?3 AND digest='copy:'||?4)) ORDER BY active LIMIT 1",
        params![
            d.manifest.library,
            digest,
            d.tracks.len() == 1,
            d.tracks[0].digest
        ],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
    .optional()?)
}
fn inspect(slot: &Arc<Mutex<Draft>>) -> Api<()> {
    let mut d = slot.try_lock().map_err(|_| BUSY)?;
    if d.index != d.manifest.files.len() {
        return Err(CONFLICT);
    }
    let path = d.dir.as_ref().ok_or(MISSING)?.path();
    let mut tracks = vec![];
    for f in &d.manifest.files {
        if Arc::strong_count(slot) == 1 {
            return Err(MISSING);
        }
        let ext = files::extension(&f.name).map_err(|_| BAD)?;
        let t = catalog::inspect(path, f.name.clone(), &ext, &Default::default())
            .map_err(|_| INVALID)?;
        if t.bytes != f.size {
            return Err(INVALID);
        }
        if ext == "epub" {
            import::validate_copy(path, &t).map_err(|_| INVALID)?;
        }
        tracks.push(t)
    }
    if !catalog::consistent_album(&tracks) {
        return Err(Error(Code::NOT_ACCEPTABLE));
    }
    if !catalog::ordered(&mut tracks) {
        return Err(Error(Code::FAILED_DEPENDENCY));
    }
    File::open(path)
        .and_then(|f| f.sync_all())
        .map_err(|_| FULL)?;
    File::open(path.parent().ok_or(FULL)?)
        .and_then(|f| f.sync_all())
        .map_err(|_| FULL)?;
    d.tracks = tracks;
    Ok(())
}
#[derive(Deserialize)]
pub(super) struct Info {
    title: String,
    author: String,
    #[serde(default)]
    restoring: bool,
}
pub(super) async fn publish(
    State(s): State<App>,
    session: Session,
    Path(key): Path<String>,
    Json(info): Json<Info>,
) -> Reply {
    let a = s.clone();
    s.run(move |c| {
        let token = match &session {
            Session::Browser(raw) => {
                tools::renew(c, raw)?;
                access(raw)
            }
            Session::Device(h) => bearer(h)?,
        };
        let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let u = authenticate(&tx, &token)?;
        if matches!(session, Session::Device(_)) && !tools::eligible(&tx, &u)? {
            return Err(FORBIDDEN);
        }
        let slot = a.uploads.get(&key, &u, &tx)?;
        let mut d = slot.try_lock().map_err(|_| BUSY)?;
        let title = info.title.trim();
        let author = info.author.trim();
        if title.is_empty()
            || title.len() + author.len() > 16384
            || title.chars().chain(author.chars()).any(char::is_control)
        {
            return Err(BAD);
        }
        let first = d.tracks.first().ok_or(CONFLICT)?;
        let lib = &d.manifest.library;
        let kind = if first.mime.starts_with("audio/") {
            "audio"
        } else {
            "epub"
        };
        let digest = catalog::recording(&d.tracks);
        let managed = format!("copy:upload:{digest}");
        let existing = existing(&tx, &d, &digest)?;
        let tracks = json!(&d.tracks).to_string();
        let item = match existing {
            Some((old, 2)) if info.restoring => {
                // Let the replacement take over the unavailable mount's identity.
                if tx.execute(
                    "UPDATE items SET digest=?,tracks=?,active=1 WHERE id=? AND digest=?",
                    params![managed, tracks, old, digest],
                )? != 1
                {
                    return Err(CONFLICT);
                }
                old
            }
            Some(_) => return Err(CONFLICT),
            None if info.restoring => return Err(CONFLICT),
            None => {
                let item = id();
                tx.execute(
                    "INSERT INTO items VALUES(?,?,?,1,?,?,?,?,?)",
                    params![item, lib, managed, now(), title, author, kind, tracks],
                )?;
                item
            }
        };
        let root = d.dir.as_ref().ok_or(MISSING)?.path().to_string_lossy();
        tx.execute(
            "INSERT INTO uploaded_books VALUES(?,?)",
            params![item, root],
        )?;
        reconcile(&tx)?;
        if matches!(session, Session::Device(_)) {
            sessions::record(&tx, &u.login)?;
        }
        // Cancel and publish have one linearization point. The directory is kept
        // only after commit, even if the client disconnected during the request.
        let mut map = a.uploads.0.lock().map_err(|_| BUSY)?;
        if !map.contains_key(&key) {
            return Err(MISSING);
        }
        tx.commit()?;
        let path = d.dir.take().unwrap().keep();
        let _ = std::fs::remove_file(path.join(".pending"));
        map.remove(&key);
        Ok(Json(json!({"item":item})))
    })
    .await
}
pub(super) async fn cancel(
    State(s): State<App>,
    session: Session,
    Path(key): Path<String>,
) -> Api<Code> {
    let a = s.clone();
    session
        .read(&s, move |_, u| {
            let mut map = a.uploads.0.lock().map_err(|_| BUSY)?;
            if map.get(&key).is_none_or(|s| s.login != u.login) {
                return Err(MISSING);
            }
            map.remove(&key);
            Ok(Code::NO_CONTENT)
        })
        .await
}
pub(super) fn page(c: &Connection, u: &User, key: &str) -> Api<Markup> {
    if !rights(c, u)?.upload {
        return Err(FORBIDDEN);
    }
    let mut st=c.prepare("SELECT id,name FROM libraries JOIN grants ON library=id WHERE user=? ORDER BY name COLLATE NOCASE")?;
    let libs = st
        .query_map([&u.id], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(html! {
      a.back href="/library"{"Library"}
      section.book-upload{
       h1{"Upload book"}
       @if libs.is_empty(){p{"Ask an administrator for library access first."}}
       @else{
        p.upload-fallback{"Uploads require Pagehound’s web player and a browser with JavaScript and WebAssembly enabled."}
        div #book-upload data-csrf=(key){
          label{"Library" select #upload-library{
            @if libs.len()>1{option value=""{"Choose a library"}}
            @for (id,name) in libs{option value=(id){(name)}}
          }}
          div #pick-files{
            label #book-drop{
              svg width="40" height="40" viewBox="0 0 32 32" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round" fill="none" aria-hidden="true"{path d="M16 21V3m-7 7 7-7 7 7M4 19v7a2 2 0 0 0 2 2h20a2 2 0 0 0 2-2v-7"{}}
              strong{"Drop a book here"}span{"Choose files"}
              input #book-files type="file" multiple accept=".epub,.m4b,.m4a,.mp3" aria-label="Choose book files";
            }
            p.muted{"One EPUB up to 128 MiB, or an audiobook up to 8 GiB. Choose a single M4B or M4A, or up to 512 MP3 tracks numbered from 1."}
          }
          div #upload-review hidden{
            label{"Title" input #upload-title required;}
            label{"Author" input #upload-author;}
          }
          p #upload-status role="status" aria-live="polite" {}
          progress #upload-progress hidden max="100" value="0" aria-label="Upload progress"{}
          ol #upload-list{}
          div.row{
             button.primary #send-book type="button" disabled{"Upload"}
             button #cancel-book type="button" hidden{"Cancel"}
          }
        }
       }
      }
    })
}
