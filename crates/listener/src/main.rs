//! Disposable Android interoperability trial. Keep this single-account lab on loopback.
mod wire;

use anyhow::{Result, ensure};
use axum::{
    Json, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, MatchedPath, Path, Request, State},
    http::{HeaderMap, Method, StatusCode as Code, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use clap::Parser;
use serde::Deserialize;
use serde_json::{Value, json};
use socketioxide::{
    SocketIo,
    extract::{Data, SocketRef},
};
use std::{
    io::Read,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;

#[derive(Parser)]
#[command(about = "Pagehound loopback trial for a synthetic Meadow.m4b")]
struct Args {
    m4b: PathBuf,
    #[arg(long)]
    seconds: f64,
    #[arg(long, default_value_t = 0)]
    port: u16,
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
}

type Lab = Arc<Trial>;
type Reply = Result<Json<Value>, Code>;

struct Trial {
    audio: Bytes,
    duration: f64,
    password: String,
    // A fresh item ID on each boot fences off the previous recording.
    item: Uuid,
    started: u64,
    state: Mutex<Playback>,
}

#[derive(Default)]
struct Playback {
    token: Option<String>,
    refresh: Option<String>,
    socket: Option<SocketRef>,
    session: Option<Uuid>,
    issued: Option<std::time::Instant>,
    current: f64,
    updated: Option<u64>,
}

impl Trial {
    fn new(audio: Bytes, duration: f64, password: String) -> Result<Lab> {
        ensure!(
            !audio.is_empty() && audio.len() <= 64 * 1024 * 1024,
            "expected 1 byte to 64 MiB"
        );
        ensure!(
            duration.is_finite() && duration > 0. && duration <= 86400.,
            "bad duration"
        );
        ensure!(
            password.trim().len() >= 16,
            "use a random trial password of at least 16 characters"
        );
        Ok(Arc::new(Self {
            audio,
            duration,
            password,
            item: Uuid::new_v4(),
            started: now(),
            state: Mutex::default(),
        }))
    }
    fn authorize(&self, h: &HeaderMap) -> Result<std::sync::MutexGuard<'_, Playback>, Code> {
        let token = h
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("Bearer "))
            .ok_or(Code::UNAUTHORIZED)?;
        let p = self.state.lock().unwrap();
        if p.token.as_deref() != Some(token) {
            return Err(Code::UNAUTHORIZED);
        }
        Ok(p)
    }
    fn check(&self, id: Uuid) -> Result<(), Code> {
        if id != self.item {
            return Err(Code::NOT_FOUND);
        }
        Ok(())
    }
}

#[derive(Deserialize)]
struct Login {
    username: String,
    password: String,
}

async fn login(State(t): State<Lab>, Json(form): Json<Login>) -> Reply {
    if form.username != "dev" || form.password != t.password {
        return Err(Code::UNAUTHORIZED);
    }
    let mut p = t.state.lock().unwrap();
    p.session = None;
    Ok(t.rotate(&mut p))
}

impl Trial {
    fn rotate(&self, p: &mut Playback) -> Json<Value> {
        p.disconnect();
        p.token = Some(Uuid::new_v4().to_string());
        let next = Uuid::new_v4().to_string();
        p.refresh = Some(next.clone());
        let mut response = self.account(p);
        response["user"]["accessToken"] = json!(p.token);
        response["user"]["refreshToken"] = Value::String(next);
        Json(response)
    }
}

async fn refresh(State(t): State<Lab>, h: HeaderMap) -> Reply {
    let token = h
        .get("x-refresh-token")
        .and_then(|v| v.to_str().ok())
        .ok_or(Code::UNAUTHORIZED)?;
    let mut p = t.state.lock().unwrap();
    if p.refresh.as_deref() != Some(token) {
        return Err(Code::UNAUTHORIZED);
    }
    Ok(t.rotate(&mut p))
}

async fn logout(State(t): State<Lab>, h: HeaderMap) -> Result<&'static str, Code> {
    let mut p = t.authorize(&h)?;
    p.disconnect();
    p.token = None;
    p.refresh = None;
    p.session = None;
    Ok("OK")
}

async fn authorize(State(t): State<Lab>, h: HeaderMap) -> Reply {
    Ok(Json(t.account(&*t.authorize(&h)?)))
}

async fn play(
    State(t): State<Lab>,
    h: HeaderMap,
    Path(id): Path<Uuid>,
    Json(body): Json<Value>,
) -> Reply {
    let mut p = t.authorize(&h)?;
    t.check(id)?;
    if body["forceTranscode"] == true {
        return Err(Code::NOT_IMPLEMENTED);
    }
    let session = Uuid::new_v4();
    p.session = Some(session);
    p.issued = Some(std::time::Instant::now());
    Ok(Json(t.start(session, p.current, &body)))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Sync {
    current_time: Option<f64>,
}

async fn sync(
    State(t): State<Lab>,
    h: HeaderMap,
    Path((session, action)): Path<(Uuid, String)>,
    body: Bytes,
) -> Result<&'static str, Code> {
    let mut p = t.authorize(&h)?;
    if p.session != Some(session) || !matches!(action.as_str(), "sync" | "close") {
        return Err(Code::NOT_FOUND);
    }
    // Clients can close without a final position. Preserve the last sync.
    let position = if body.is_empty() {
        None
    } else {
        serde_json::from_slice::<Sync>(&body)
            .map_err(|_| Code::BAD_REQUEST)?
            .current_time
    };
    if let Some(seconds) = position {
        if !(0.0..=t.duration).contains(&seconds) {
            return Err(Code::BAD_REQUEST);
        }
        p.current = seconds;
        p.updated = Some(now());
    } else if action != "close" {
        return Err(Code::BAD_REQUEST);
    }
    if action == "close" {
        p.session = None
    }
    Ok("OK")
}

async fn file(
    State(t): State<Lab>,
    method: Method,
    h: HeaderMap,
    Path(id): Path<Uuid>,
) -> Result<Response, Code> {
    drop(t.authorize(&h)?);
    t.check(id)?;
    stream(&t, method, &h)
}

// The Android player constructs this URL from the session ID. Treat that
// random ID as a short-lived capability, never as an account token.
async fn track(
    State(t): State<Lab>,
    method: Method,
    h: HeaderMap,
    Path(id): Path<Uuid>,
) -> Result<Response, Code> {
    let p = t.state.lock().unwrap();
    if p.session != Some(id) || !p.issued.is_some_and(|v| v.elapsed().as_secs() < 900) {
        return Err(Code::NOT_FOUND);
    }
    drop(p);
    stream(&t, method, &h)
}

fn stream(t: &Trial, method: Method, h: &HeaderMap) -> Result<Response, Code> {
    let len = t.audio.len();
    let mut builder = Response::builder()
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::CONTENT_TYPE, "audio/mp4")
        .header(header::CACHE_CONTROL, "private, no-store");
    let slice = if let Some(range) = h.get(header::RANGE).filter(|_| method == Method::GET) {
        let range = range
            .to_str()
            .ok()
            .filter(|s| !s.contains(','))
            .and_then(|s| http_range_header::parse_range_header(s).ok())
            .and_then(|r| match r.validate(len as u64) {
                // A larger suffix includes the complete representation (RFC 9110 §14.1.2).
                Err(http_range_header::RangeUnsatisfiableError::FileSuffixOutOfBounds) => {
                    Some(0..=len as u64 - 1)
                }
                Ok(mut ranges) if ranges.len() == 1 => ranges.pop(),
                _ => None,
            });
        let Some(r) = range else {
            return Ok((
                Code::RANGE_NOT_SATISFIABLE,
                [(header::CONTENT_RANGE, format!("bytes */{len}"))],
            )
                .into_response());
        };
        builder = builder.status(Code::PARTIAL_CONTENT).header(
            header::CONTENT_RANGE,
            format!("bytes {}-{}/{len}", r.start(), r.end()),
        );
        t.audio.slice(*r.start() as usize..=*r.end() as usize)
    } else {
        t.audio.clone()
    };
    Ok(builder
        .header(header::CONTENT_LENGTH, slice.len())
        .body(slice.into())
        .unwrap())
}

async fn log(req: Request, next: Next) -> Response {
    let method = req.method().clone();
    let path = req
        .extensions()
        .get::<MatchedPath>()
        .map(|p| p.as_str().to_owned())
        .unwrap_or_else(|| {
            if req.uri().path().starts_with("/socket.io/") {
                "socket.io"
            } else {
                "unknown"
            }
            .to_owned()
        });
    let response = next.run(req).await;
    eprintln!("{method} {path} {}", response.status().as_u16());
    response
}

impl Playback {
    fn disconnect(&mut self) {
        if let Some(socket) = self.socket.take() {
            let _ = socket.disconnect();
        }
    }
}

fn app(t: Lab) -> Router {
    let (layer, io) = SocketIo::builder().max_payload(8192).build_layer();
    let weak = Arc::downgrade(&t);
    io.ns("/", async move |socket: SocketRef| {
        socket.on(
            "auth",
            async move |socket: SocketRef, Data(token): Data<String>| {
                let Some(t) = weak.upgrade() else { return };
                let mut p = t.state.lock().unwrap();
                if p.token.as_deref() != Some(&token) {
                    let _ = socket.emit("auth_failed", &json!({"message":"Invalid token"}));
                    let _ = socket.disconnect();
                    return;
                }
                if p.socket.as_ref().is_some_and(|s| s.id != socket.id) {
                    p.disconnect();
                }
                if socket
                    .emit("init", &json!({"userId":wire::USER,"username":"dev"}))
                    .is_ok()
                {
                    eprintln!("socket.io authenticated");
                    p.socket = Some(socket);
                }
            },
        );
    });
    Router::new()
        .route("/status", get(wire::status))
        .route("/login", post(login))
        .route("/auth/refresh", post(refresh))
        .route("/logout", post(logout))
        .route("/api/authorize", post(authorize))
        .route("/api/libraries", get(wire::libraries))
        .route("/api/libraries/{library}", get(wire::library))
        .route("/api/libraries/{library}/items", get(wire::items))
        .route("/api/libraries/{library}/personalized", get(wire::shelves))
        .route("/api/items/{id}", get(wire::item))
        .route("/api/items/{id}/play", post(play))
        .route("/api/items/{id}/file/1", get(file))
        .route("/public/session/{id}/track/1", get(track))
        .route("/api/session/{session}/{action}", post(sync))
        .route("/api/me/progress/{id}", get(wire::progress))
        .layer(DefaultBodyLimit::max(32768))
        .layer(layer)
        .layer(middleware::from_fn(log))
        .with_state(t)
}

#[tokio::main]
async fn main() -> Result<()> {
    let args = Args::parse();
    let password = std::env::var("PAGEHOUND_TRIAL_PASSWORD")?;
    let f = std::fs::File::open(args.m4b)?;
    ensure!(
        f.metadata()?.is_file(),
        "expected a regular synthetic audio fixture"
    );
    let mut data = Vec::new();
    f.take(64 * 1024 * 1024 + 1).read_to_end(&mut data)?;
    let t = Trial::new(data.into(), args.seconds, password)?;
    let listener =
        tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, args.port)).await?;
    eprintln!(
        "Temporary test library at http://{}",
        listener.local_addr()?
    );
    axum::serve(listener, app(t))
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await?;
    Ok(())
}
#[cfg(test)]
mod tests;
