use crate::{
    catalog::Book,
    storage::{Store, hash_password, id, now},
};
use argon2::{Argon2, PasswordHash, PasswordVerifier};
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Path, Query, State},
    http::{HeaderMap, StatusCode as Code, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use socketioxide::{
    SocketIo,
    extract::{Data, SocketRef},
};
use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::Semaphore;

const SELECT: &str = "SELECT i.id,i.library,i.title,i.author,i.kind,i.tracks,i.added,
    coalesce((SELECT root FROM reading_copies WHERE item=i.id),(SELECT root FROM uploaded_books WHERE item=i.id),
    (SELECT root FROM pinned_media WHERE item=i.id),l.root),i.data
    FROM editions i JOIN libraries l ON l.id=i.library JOIN library_access g ON g.library=i.library WHERE i.active=1 AND g.user=?1";
mod books;
mod compat;
mod directories;
pub(crate) mod media;
mod offline;
mod sessions;
mod stream;
pub(crate) mod web;
use books::*;

const VERSION: &str = "2.39.0";
const HOUR: i64 = 3_600_000;

#[derive(Debug)]
struct Error(Code);
impl IntoResponse for Error {
    fn into_response(self) -> Response {
        self.0.into_response()
    }
}
impl From<rusqlite::Error> for Error {
    fn from(_: rusqlite::Error) -> Self {
        Self(Code::INTERNAL_SERVER_ERROR)
    }
}
const DENIED: Error = Error(Code::UNAUTHORIZED);
const MISSING: Error = Error(Code::NOT_FOUND);
const BAD: Error = Error(Code::BAD_REQUEST);
const BUSY: Error = Error(Code::TOO_MANY_REQUESTS);
type Api<T> = Result<T, Error>;
type Reply = Api<Json<Value>>;

struct Server {
    store: Store,
    origin: Option<String>,
    provider: Arc<Semaphore>,
    image_requests: Semaphore,
    artwork: Arc<Semaphore>,
    previews: web::Previews,
    catalogs: web::native::Catalogs,
    uploads: web::Uploads,
    inspections: Arc<Semaphore>,
    covers: Mutex<std::collections::HashMap<String, (Instant, Vec<u8>)>>,
    db: Arc<Semaphore>,
    streams: Arc<Semaphore>,
    logins: Arc<Semaphore>,
    attempts: Mutex<(Instant, usize)>,
    dummy: String,
}
type App = Arc<Server>;
impl Server {
    // A grid can request dozens of images in one frame. Queue them before
    // either database lookup, leaving capacity for navigation and playback.
    // Keep the separate, smaller limit on CPU-intensive image decoding.
    async fn image_slot(&self) -> Api<tokio::sync::SemaphorePermit<'_>> {
        tokio::time::timeout(Duration::from_secs(15), self.image_requests.acquire())
            .await
            .map_err(|_| BUSY)?
            .map_err(|_| BUSY)
    }

    async fn run<T: Send + 'static>(
        &self,
        work: impl FnOnce(&mut Connection) -> Api<T> + Send + 'static,
    ) -> Api<T> {
        let permit = self.db.clone().try_acquire_owned().map_err(|_| BUSY)?;
        let store = self.store.clone();
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let mut c = store
                .connect()
                .map_err(|_| Error(Code::SERVICE_UNAVAILABLE))?;
            work(&mut c)
        })
        .await
        .map_err(|_| Error(Code::INTERNAL_SERVER_ERROR))?
    }
    async fn request<T: Send + 'static>(
        &self,
        h: &HeaderMap,
        write: bool,
        work: impl FnOnce(&Connection, &User) -> Api<T> + Send + 'static,
    ) -> Api<T> {
        self.scoped(h, write, false, work).await
    }
    async fn listener<T: Send + 'static>(
        &self,
        h: &HeaderMap,
        write: bool,
        work: impl FnOnce(&Connection, &User) -> Api<T> + Send + 'static,
    ) -> Api<T> {
        self.scoped(h, write, true, work).await
    }
    async fn scoped<T: Send + 'static>(
        &self,
        h: &HeaderMap,
        write: bool,
        listener: bool,
        work: impl FnOnce(&Connection, &User) -> Api<T> + Send + 'static,
    ) -> Api<T> {
        let access = bearer(h)?;
        self.run(move |c| {
            let tx = c.transaction_with_behavior(if write {
                TransactionBehavior::Immediate
            } else {
                TransactionBehavior::Deferred
            })?;
            let u = authenticate(&tx, &access)?;
            web::libraries::restrict(&tx, &u, listener)?;
            let result = work(&tx, &u)?;
            tx.commit()?;
            Ok(result)
        })
        .await
    }
}

fn digest(raw: &str) -> String {
    format!("{:x}", Sha256::digest(raw.as_bytes()))
}
fn bearer(h: &HeaderMap) -> Api<String> {
    if h.contains_key(header::COOKIE) || h.get_all(header::AUTHORIZATION).iter().count() != 1 {
        return Err(DENIED);
    }
    h.get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.strip_prefix("Bearer "))
        .map(digest)
        .ok_or(DENIED)
}

struct User {
    id: String,
    name: String,
    login: String,
    download: bool,
    role: String,
}
fn authenticate(c: &Connection, access: &str) -> Api<User> {
    c.query_row("SELECT u.id,u.username,l.id,u.download,u.role FROM logins l JOIN users u ON u.id=l.user WHERE u.active=1 AND l.access=?1 AND l.access_until>?2 AND l.expires>?2",
        params![access,now()],|r|Ok(User{id:r.get(0)?,name:r.get(1)?,login:r.get(2)?,download:r.get(3)?,role:r.get(4)?})).optional()?.ok_or(DENIED)
}

#[derive(Deserialize)]
struct Credentials {
    username: String,
    password: String,
}
async fn login(State(s): State<App>, h: HeaderMap, Json(form): Json<Credentials>) -> Reply {
    if h.contains_key(header::COOKIE) || h.contains_key(header::AUTHORIZATION) {
        return Err(DENIED);
    }
    open_login(s, form, issue).await
}

fn login_budget(s: &App) -> Api<()> {
    {
        let mut budget = s.attempts.lock().unwrap();
        if budget.0.elapsed() >= Duration::from_secs(60) {
            *budget = (Instant::now(), 0)
        }
        if budget.1 >= 30 {
            return Err(BUSY);
        }
        budget.1 += 1;
    }
    Ok(())
}
async fn open_login<T: Send + 'static>(
    s: App,
    form: Credentials,
    finish: impl FnOnce(&Connection, &str) -> Api<T> + Send + 'static,
) -> Api<T> {
    if form.password.len() > 1024 || form.username.len() > 120 {
        return Err(DENIED);
    }
    login_budget(&s)?;
    let gate = s.logins.clone().try_acquire_owned().map_err(|_| BUSY)?;
    let fallback = s.dummy.clone();
    s.run(move |c| {
        let _gate = gate;
        let data = c
            .query_row(
                "SELECT id,hash FROM users WHERE username=? AND active=1",
                [&form.username],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
            )
            .optional()?;
        let (user, hash) = data.unwrap_or((String::new(), fallback));
        // Migrated local accounts keep their existing login. Replace a
        // legacy verifier only after a successful sign-in. Never bind a
        // truncated bcrypt password to an arbitrary unseen suffix.
        let replacement = if hash.starts_with("$2") {
            if form.password.is_empty() || !bcrypt::verify(&form.password, &hash).unwrap_or(false) {
                return Err(DENIED);
            }
            if form.password.len() < 72 && !form.password.contains('\0') {
                Some(
                    hash_password(&form.password)
                        .map_err(|_| Error(Code::INTERNAL_SERVER_ERROR))?,
                )
            } else {
                None
            }
        } else {
            let parsed = PasswordHash::new(&hash).map_err(|_| DENIED)?;
            Argon2::default()
                .verify_password(form.password.as_bytes(), &parsed)
                .map_err(|_| DENIED)?;
            None
        };
        let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let login = id();
        tx.execute("DELETE FROM logins WHERE expires<=?", [now()])?;
        tx.execute(
            "INSERT INTO logins SELECT ?,id,?,?,?,? FROM users WHERE active=1 AND id=? AND hash=?",
            params![
                login,
                id(),
                id(),
                now(),
                now() + sessions::WINDOW,
                user,
                hash
            ],
        )?;
        let reply = finish(&tx, &login)?;
        if let Some(new_hash) = replacement {
            tx.execute(
                "UPDATE users SET hash=? WHERE id=? AND hash=? AND active=1",
                params![new_hash, user, hash],
            )?;
        }
        tx.commit()?;
        Ok(reply)
    })
    .await
}

fn issue_tokens(c: &Connection, login: &str) -> Api<(User, String, String)> {
    let access = format!("{}{}", id(), id());
    let refresh = format!("{}{}", id(), id());
    let hashed = digest(&access);
    if c.execute(
        "UPDATE logins SET access=?,refresh=?,access_until=? WHERE id=?",
        params![hashed, digest(&refresh), now() + HOUR, login],
    )? != 1
    {
        return Err(DENIED);
    }
    Ok((authenticate(c, &hashed)?, access, refresh))
}

fn issue(c: &Connection, login: &str) -> Reply {
    let (user, access, refresh) = issue_tokens(c, login)?;
    web::libraries::restrict(c, &user, true)?;
    let Json(mut result) = account(c, &user)?;
    result["user"]["accessToken"] = json!(access);
    result["user"]["refreshToken"] = json!(refresh);
    Ok(Json(result))
}
async fn refresh(State(s): State<App>, h: HeaderMap) -> Reply {
    if h.contains_key(header::COOKIE) {
        return Err(DENIED);
    }
    let refresh = digest(
        h.get("x-refresh-token")
            .and_then(|v| v.to_str().ok())
            .ok_or(DENIED)?,
    );
    s.run(move |c| {
        let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let login = tx
            .query_row(
                "SELECT id FROM logins WHERE refresh=? AND expires>?",
                params![refresh, now()],
                |r| r.get::<_, String>(0),
            )
            .optional()?
            .ok_or(DENIED)?;
        let reply = issue(&tx, &login)?;
        tx.commit()?;
        Ok(reply)
    })
    .await
}
async fn logout(State(s): State<App>, h: HeaderMap) -> Api<&'static str> {
    s.listener(&h, true, |c, u| {
        c.execute("DELETE FROM logins WHERE id=?", [&u.login])?;
        Ok("OK")
    })
    .await
}
async fn authorize(State(s): State<App>, h: HeaderMap) -> Reply {
    s.listener(&h, false, account).await
}
async fn status() -> Json<Value> {
    Json(
        json!({"app":"audiobookshelf","serverVersion":VERSION,"isInit":true,"language":"en-us","authMethods":["local"],"authFormData":{"authLoginCustomMessage":""}}),
    )
}

async fn socket_auth(app: App, socket: SocketRef, token: String) {
    let access = digest(&token);
    let id = access.clone();
    let result = app.run(move |c| authenticate(c, &id)).await;
    let Ok(u) = result else {
        let _ = socket.emit("auth_failed", &json!({"message":"Invalid token"}));
        let _ = socket.disconnect();
        return;
    };
    let _ = socket.emit("init", &json!({"userId":u.id,"username":u.name}));
    while socket.connected() {
        tokio::time::sleep(Duration::from_secs(5)).await;
        let id = access.clone();
        if app.run(move |c| authenticate(c, &id)).await.is_err() {
            let _ = socket.disconnect();
            break;
        }
    }
}

pub(super) fn connection_page(origin: Option<&str>) -> anyhow::Result<String> {
    let address = if let Some(url) = origin {
        let uri = url.parse::<axum::http::Uri>()?;
        anyhow::ensure!(
            uri.scheme_str() == Some("https")
                && uri.host().is_some()
                && uri.path() == "/"
                && uri.query().is_none()
                && url
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b":/.-[]".contains(&b)),
            "PAGEHOUND_PUBLIC_ORIGIN must be an HTTPS origin"
        );
        format!(
            r#"<label for="origin">Server address</label><input id="origin" readonly value="{url}">"#
        )
    } else {
        "<p>Use the address of this page as the server address.</p>".to_owned()
    };
    Ok(include_str!("connect.html").replace("{{address}}", &address))
}

pub fn router(store: Store) -> anyhow::Result<Router> {
    let origin = std::env::var("PAGEHOUND_PUBLIC_ORIGIN")
        .ok()
        .map(|s| s.trim_end_matches('/').to_owned());
    let page = connection_page(origin.as_deref())?;
    store
        .connect()?
        .execute_batch(include_str!("http/catalog.sql"))?;
    store
        .connect()?
        .execute_batch(include_str!("http/web/schema.sql"))?;
    web::native::init(&mut store.connect()?)?;
    sessions::upgrade(&mut store.connect()?)?;
    crate::storage::uploads::rebind(&store, &store.connect()?)?;
    let server = Arc::new(Server {
        store,
        origin,
        provider: Arc::new(Semaphore::new(1)),
        covers: Mutex::default(),
        previews: web::Previews::default(),
        catalogs: web::native::Catalogs::default(),
        uploads: web::Uploads::default(),
        inspections: Arc::new(Semaphore::new(4)),
        image_requests: Semaphore::new(8),
        artwork: Arc::new(Semaphore::new(3)),
        db: Arc::new(Semaphore::new(24)),
        streams: Arc::new(Semaphore::new(16)),
        logins: Arc::new(Semaphore::new(2)),
        attempts: Mutex::new((Instant::now(), 0)),
        dummy: hash_password(&id())?,
    });
    web::uploads::sweep(&server);
    let (layer, io) = SocketIo::builder().max_payload(8192).build_layer();
    let weak = Arc::downgrade(&server);
    io.ns("/", async move |socket: SocketRef| {
        let authenticated = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let gate = authenticated.clone();
        socket.on(
            "auth",
            async move |s: SocketRef, Data(token): Data<String>| {
                if !gate.swap(true, std::sync::atomic::Ordering::Relaxed)
                    && let Some(app) = weak.upgrade()
                {
                    socket_auth(app, s, token).await;
                }
            },
        );
        tokio::time::sleep(Duration::from_secs(10)).await;
        if !authenticated.load(std::sync::atomic::Ordering::Relaxed) {
            let _ = socket.disconnect();
        }
    });
    Ok(Router::new()
        .merge(web::native::routes())
        .route("/status", get(status))
        .route("/ping", get(compat::ping))
        .route("/login", post(login))
        .route("/logout", post(logout))
        .route("/auth/refresh", post(refresh))
        .route("/api/authorize", post(authorize))
        .route("/api/me", get(me))
        .route("/api/me/bookmarks",get(directories::bookmarks))
        .route("/api/me/bookmarks/{id}",get(directories::bookmarks))
        .route("/api/me/item/{id}/bookmark",post(directories::bookmark).patch(directories::bookmark))
        .route("/api/me/item/{id}/bookmark/{at}",axum::routing::delete(directories::unmark))
        .route("/api/me/items-in-progress",get(in_progress))
        .route("/api/me/listening-sessions",get(history))
        .route("/api/me/item/listening-sessions/{id}",get(book_history))
        .route("/api/libraries/{id}/authors",get(directories::authors))
        .route("/api/authors/{id}",get(directories::profile))
        .route("/api/authors/{id}/image",get(directories::photo))
        .route("/api/libraries/{id}/series",get(directories::groups))
        .route("/api/libraries/{id}/collections",get(directories::groups))
        .route("/api/collections",get(directories::all))
        .route("/api/collections/{id}",get(directories::one))
        .route("/api/series/{id}",get(directories::one))
        .route("/api/libraries/{lib}/series/{id}",get(directories::series))
        .route("/api/libraries/{id}/playlists",get(index_page))
        .route("/api/session/local", post(offline::single))
        .route("/api/session/local-all", post(offline::batch))
        .route("/api/libraries", get(libraries))
        .route("/api/libraries/{id}", get(library))
        .route("/api/libraries/{id}/items", get(items))
        .route("/api/libraries/{id}/search", get(search))
        .route("/api/libraries/{id}/personalized", get(shelves))
        .route("/api/items/{id}", get(detail))
        .route("/api/items/batch/get",post(batch))
        .route("/api/items/{id}/cover", get(media::abs_cover))
        .route("/api/items/{id}/play", post(play))
        .route("/api/items/{id}/file/{index}", get(stream::file))
        .route("/api/items/{id}/file/{index}/download", get(stream::file))
        .route("/public/session/{id}/track/{index}", get(stream::track))
        .route("/api/session/{id}/{action}", post(sync))
        .route("/api/me/progress/{id}", get(progress))
        .layer(DefaultBodyLimit::max(65536))
        // Retain explicit Engine.IO routes when merging the web router, which
        // has its own fallback for unmatched requests.
        .route("/socket.io/",axum::routing::any(||async{Code::NOT_FOUND}))
        .route("/socket.io",axum::routing::any(||async{Code::NOT_FOUND}))
        .layer(layer)
        .layer(axum::middleware::from_fn(reject_listener_cookies))
        // The public page and its images have no session. A browser may carry cookies
        // from another service previously hosted on this origin.
        // Unmodified Google Play icon from https://www.gstatic.com/images/branding/product/2x/play_prism_32dp.png
        .route("/google-play.png", image("image/png", include_bytes!("brand/google-play.png")))
        .route("/pagehound.webp", image("image/webp", include_bytes!("brand/pagehound.webp")))
        .route("/favicon.ico", image("image/x-icon", include_bytes!("brand/favicon.ico")))
        .route("/pagehound.png", image("image/png", include_bytes!("brand/pagehound.png")))
        .merge(web::routes(server.clone()))
        .route("/connect", get(move || async move {
            let csp = "default-src 'none'; img-src 'self'; style-src 'unsafe-inline'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'";
            ([(header::CONTENT_SECURITY_POLICY, csp)], axum::response::Html(page))
        }))
        .layer(axum::middleware::from_fn(no_store))
        .layer(axum::middleware::from_fn(compat::listener_status))
        .with_state(server))
}

fn image(mime: &'static str, bytes: &'static [u8]) -> axum::routing::MethodRouter<App> {
    get(move || async move {
        (
            [
                (header::CONTENT_TYPE, mime),
                (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            ],
            bytes,
        )
    })
}

async fn reject_listener_cookies(
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    // Apply to all ABS routes, including the Engine.IO handshake.
    if req.headers().contains_key(header::COOKIE) {
        return DENIED.into_response();
    }
    next.run(req).await
}

async fn no_store(req: axum::extract::Request, next: axum::middleware::Next) -> Response {
    let mut res = next.run(req).await;
    res.headers_mut().insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("private, no-store"),
    );
    res
}
