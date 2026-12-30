use super::*;
use axum::{
    Form,
    extract::OriginalUri,
    http::Method,
    response::{Html, Redirect},
};
use maud::{DOCTYPE, Html as Markup, html};
use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};

mod actions;
mod appearance;
use appearance::document;
mod artwork;
pub(super) use artwork::Previews;
mod activity;
mod editions;
mod handoff;
mod import;
pub(crate) mod jobs;
pub(super) mod libraries;
mod manage;
mod members;
mod metadata;
pub(crate) mod native;
mod sharing;
use members::rights;
mod ratings;
mod settings;
mod stacks;
mod themes;
mod tools;
pub(super) mod uploads;
mod variants;
mod view;
use actions::*;
use editions::*;
pub(super) use uploads::Uploads;

const COOKIE: &str = "__Host-pagehound";
const SCOPE_COOKIE: &str = "__Host-pagehound-scope";
const FORBIDDEN: Error = Error(Code::FORBIDDEN);
const CONFLICT: Error = Error(Code::CONFLICT);

pub(super) fn routes(server: App) -> Router<App> {
    let router = Router::new()
        .route("/web/work", post(jobs::submit))
        .route("/web/waveforms", post(activity::retry_waveforms))
        .route("/web/tools", get(tools::open))
        .route("/web/appearance", post(appearance::refresh))
        .route("/web/output/{id}", get(jobs::artifact))
        .route("/privacy", get(privacy))
        .route("/activity", get(page))
        .route("/convert/{item}", get(page))
        .route("/along/{item}", get(page))
        .route("/switch/{item}", get(page))
        .route("/join/{id}", get(page))
        .route("/authors", get(page))
        .route("/author/{id}", get(page))
        .route("/series", get(page))
        .route("/genres", get(page))
        .route("/web/photo/{id}", get(photo))
        .route(
            "/library.css",
            image("text/css; charset=utf-8", include_bytes!("web/library.css")),
        )
        .route(
            "/serif.woff2",
            image("font/woff2", include_bytes!("../brand/source-serif.woff2")),
        )
        .route(
            "/literata.woff2",
            image("font/woff2", include_bytes!("../brand/literata.woff2")),
        )
        .route(
            "/literata-italic.woff2",
            image(
                "font/woff2",
                include_bytes!("../brand/literata-italic.woff2"),
            ),
        )
        .route(
            "/atkinson.woff2",
            image("font/woff2", include_bytes!("../brand/atkinson.woff2")),
        )
        .route(
            "/atkinson-italic.woff2",
            image(
                "font/woff2",
                include_bytes!("../brand/atkinson-italic.woff2"),
            ),
        )
        .route(
            "/font-license",
            image(
                "text/plain; charset=utf-8",
                concat!(
                    include_str!("../brand/OFL.txt"),
                    "\n",
                    include_str!("../brand/literata-OFL.txt"),
                    "\n",
                    include_str!("../brand/atkinson-OFL.txt"),
                )
                .as_bytes(),
            ),
        )
        .route("/", get(page))
        .route("/library", get(page))
        .route("/collections", get(page))
        .route("/covers/{id}", get(page))
        .route("/portraits/{id}", get(page))
        .route("/web/art/search", post(artwork::search))
        .route("/web/art/save", post(artwork::save))
        .route("/web/art/image/{nonce}", get(artwork::image))
        .route("/edit/{id}", get(page))
        .route("/web/match", post(metadata::search))
        .route("/web/metadata", post(metadata::update))
        .route("/epub", get(page))
        .route("/web/epub", post(import::convert))
        .route("/admin", get(page))
        .route("/server-tools", get(page))
        .route("/themes", get(page))
        .route("/web/settings", post(settings::update))
        .route("/web/libraries", post(settings::shared::save))
        .route("/web/themes", post(themes::search))
        .route("/web/install", post(themes::confirm))
        .route("/settings", get(page))
        .route("/book/{item}", get(page))
        .route("/listen/{item}", get(page))
        .route("/read/{item}", get(page))
        .route("/upload", get(page))
        .route("/web/uploads", post(uploads::begin))
        .route("/web/uploads/{id}/check", post(uploads::check))
        .route("/web/uploads/{id}/review", post(uploads::review))
        .route("/web/uploads/{id}/result", post(uploads::result))
        .route("/web/uploads/{id}/publish", post(uploads::publish))
        .route("/web/uploads/{id}/cancel", post(uploads::cancel))
        .route("/add-reader", get(page))
        .route("/web/users", post(members::save))
        .route("/web/sign-in", post(sign_in))
        .route("/web/sign-out", post(sign_out))
        .route("/web/change", post(change))
        .route("/web/position", post(position))
        .route("/web/cover/{item}", get(cover))
        .route("/web/audio/{item}/{index}", get(file))
        .route("/web/download/{item}/{index}", get(file))
        .layer(DefaultBodyLimit::max(262144));
    #[cfg(feature = "web-ui")]
    let router = router
        .route(
            "/player.js",
            image(
                "text/javascript; charset=utf-8",
                include_bytes!("../../generated/player.js"),
            ),
        )
        .route(
            "/player_bg.wasm",
            image(
                "application/wasm",
                include_bytes!("../../generated/player_bg.wasm"),
            ),
        );
    router
        .route(
            "/web/uploads/{id}/chunk/{offset}",
            post(uploads::chunk).layer(DefaultBodyLimit::max(uploads::CHUNK)),
        )
        .route(
            "/web/art/upload/{kind}/{id}",
            post(artwork::upload).layer(DefaultBodyLimit::max(9 * 1024 * 1024)),
        )
        .route(
            "/web/import",
            post(themes::upload).layer(DefaultBodyLimit::max(9 * 1024 * 1024)),
        )
        .merge(sharing::web_routes())
        .layer(axum::middleware::from_fn_with_state(server, web_headers))
        .merge(sharing::routes())
}

async fn web_headers(
    State(s): State<App>,
    mut req: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    if req.headers().contains_key(header::AUTHORIZATION) {
        return FORBIDDEN.into_response();
    }
    if !req.headers().contains_key(header::HOST)
        && let Some(host) = req
            .uri()
            .authority()
            .and_then(|v| header::HeaderValue::from_str(v.as_str()).ok())
    {
        req.headers_mut().insert(header::HOST, host);
    }
    let raw = cookie(req.headers());
    let blocked = raw.as_deref().is_some_and(|v| v.starts_with("t-"))
        && [
            "/read/",
            "/listen/",
            "/switch/",
            "/along/",
            "/web/audio/",
            "/web/position",
            "/web/download/",
            "/web/output/",
        ]
        .iter()
        .any(|prefix| req.uri().path().starts_with(prefix));
    let submitted = req.method() == Method::POST
        && !matches!(
            req.uri().path(),
            "/web/sign-in" | "/web/sign-out" | "/web/appearance" | "/web/position"
        );
    let day = appearance::hint(req.headers());
    let mut response = if blocked {
        FORBIDDEN.into_response()
    } else {
        next.run(req).await
    };
    if (submitted || response.extensions().get::<Interaction>().is_some())
        && (response.status().is_success() || response.status() == Code::SEE_OTHER)
        && let Some(value) = raw.as_ref().filter(|v| !v.starts_with("t-"))
        && !response
            .headers()
            .get_all(header::SET_COOKIE)
            .iter()
            .any(|v| v.as_bytes().starts_with(b"__Host-pagehound="))
    {
        let key = access(value);
        // Recheck after the handler, outside any read transaction. A concurrent
        // logout or a new login cannot restore the previous cookie.
        if s.run(move |c| {
            let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let u = authenticate(&tx, &key)?;
            sessions::record(&tx, &u.login)?;
            tx.commit()?;
            Ok(())
        })
        .await
        .is_ok()
        {
            response = with_cookie(response, value, sessions::WINDOW / 1000);
        }
    }
    let style = appearance::finish(&s, &mut response, raw, day).await;
    let h = response.headers_mut();
    h.insert(header::CONTENT_SECURITY_POLICY,header::HeaderValue::from_str(&format!("default-src 'none'; img-src 'self'; style-src 'self'{style}; font-src 'self'; media-src 'self'; script-src 'self' 'wasm-unsafe-eval'; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'self'")).unwrap());
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        header::HeaderValue::from_static("nosniff"),
    );
    h.insert(
        header::REFERRER_POLICY,
        header::HeaderValue::from_static("same-origin"),
    );
    h.insert(
        "cross-origin-resource-policy",
        header::HeaderValue::from_static("same-origin"),
    );
    response
}

fn cookie(h: &HeaderMap) -> Option<String> {
    named_cookie(h, COOKIE)
}
fn named_cookie(h: &HeaderMap, name: &str) -> Option<String> {
    let v = unique_cookie(h, name)?;
    let body = if name == COOKIE {
        v.strip_prefix("t-").unwrap_or(v)
    } else {
        v
    };
    (body.len() == 72 && body.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-'))
        .then(|| v.to_owned())
}
fn unique_cookie<'a>(h: &'a HeaderMap, name: &str) -> Option<&'a str> {
    let mut cookies = h
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|s| s.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .filter(|(k, _)| *k == name);
    let (_, v) = cookies.next()?;
    cookies.next().is_none().then_some(v)
}
fn token() -> String {
    format!("{}{}", id(), id())
}
fn with_cookie(mut res: Response, v: &str, ttl: i64) -> Response {
    res.headers_mut().append(
        header::SET_COOKIE,
        format!("{COOKIE}={v}; Path=/; HttpOnly; Secure; SameSite=Lax; Max-Age={ttl}")
            .parse()
            .unwrap(),
    );
    res
}
fn csrf(raw: &str) -> String {
    digest(&format!("form:{raw}"))
}
fn access(raw: &str) -> String {
    format!("web:{}", digest(raw))
}
fn validate(s: &App, h: &HeaderMap, key: &str) -> Api<String> {
    let raw = cookie(h).ok_or(FORBIDDEN)?;
    let from = h
        .get(header::ORIGIN)
        .and_then(|v| v.to_str().ok())
        .ok_or(FORBIDDEN)?;
    let allowed = if let Some(origin) = &s.origin {
        from == origin
    } else if let Some(host) = h.get(header::HOST).and_then(|v| v.to_str().ok()) {
        from == format!("https://{host}")
            || (from == format!("http://{host}")
                && matches!(host.split(':').next(), Some("localhost" | "127.0.0.1")))
    } else {
        false
    };
    if !allowed
        || key != csrf(&raw)
        || h.get("sec-fetch-site").is_some_and(|v| v != "same-origin")
        || h.get_all(header::ORIGIN).iter().count() != 1
    {
        return Err(FORBIDDEN);
    }
    Ok(raw)
}
async fn request<T: Send + 'static>(
    s: &App,
    raw: String,
    write: bool,
    work: impl FnOnce(&Connection, &User, &str) -> Api<T> + Send + 'static,
) -> Api<T> {
    s.run(move |c| {
        tools::renew(c, &raw)?;
        let tx = c.transaction_with_behavior(if write {
            TransactionBehavior::Immediate
        } else {
            TransactionBehavior::Deferred
        })?;
        let user = authenticate(&tx, &access(&raw))?;
        libraries::restrict(&tx, &user, false)?;
        let result = work(&tx, &user, &csrf(&raw))?;
        tx.commit()?;
        Ok(result)
    })
    .await
}

#[derive(Deserialize)]
struct Login {
    username: String,
    password: String,
    csrf: String,
}
async fn sign_in(State(s): State<App>, h: HeaderMap, Form(f): Form<Login>) -> Api<Response> {
    let prior = validate(&s, &h, &f.csrf)?;
    if prior.starts_with("t-") {
        return Err(FORBIDDEN);
    }
    let result = open_login(
        s.clone(),
        Credentials {
            username: f.username,
            password: f.password,
        },
        move |tx, login| {
            let new = token();
            tx.execute("DELETE FROM logins WHERE access=?", [access(&prior)])?;
            if tx.execute(
                "UPDATE logins SET access=?,access_until=expires WHERE id=?",
                params![access(&new), login],
            )? != 1
            {
                return Err(DENIED);
            }
            Ok(new)
        },
    )
    .await;
    match result {
        Ok(raw) => Ok(with_cookie(
            Redirect::to("/").into_response(),
            &raw,
            sessions::WINDOW / 1000,
        )),
        Err(Error(Code::UNAUTHORIZED)) => {
            signin_page(
                &s,
                &h,
                Code::UNAUTHORIZED,
                "Check your username and password and try again.",
            )
            .await
        }
        Err(Error(Code::TOO_MANY_REQUESTS)) => {
            signin_page(
                &s,
                &h,
                Code::TOO_MANY_REQUESTS,
                "Too many attempts. Try again in a minute.",
            )
            .await
        }
        Err(e) => Err(e),
    }
}
#[derive(Deserialize)]
struct Exit {
    csrf: String,
}
async fn sign_out(State(s): State<App>, h: HeaderMap, Form(f): Form<Exit>) -> Api<Response> {
    let raw = validate(&s, &h, &f.csrf)?;
    let login = s
        .run(move |c| {
            Ok(c.query_row(
                "DELETE FROM logins WHERE access=? RETURNING id",
                [access(&raw)],
                |r| r.get::<_, String>(0),
            )
            .optional()?)
        })
        .await?;
    if let Some(login) = login {
        s.uploads.discard(&login);
    }
    let mut res = with_cookie(Redirect::to("/").into_response(), "", 0);
    appearance::clear_hint(&mut res);
    Ok(res)
}

async fn signin_page(_s: &App, h: &HeaderMap, status: Code, msg: &str) -> Api<Response> {
    Ok(welcome(h, status, msg))
}
// Keep the public policy readable before login and on installations without internet.
// PRIVACY.md uses only headings and paragraphs. Maud escapes every line as text.
async fn privacy() -> Html<String> {
    let policy = include_str!("../../../../PRIVACY.md");
    let body = html! {main.panel{
        a.back href="/"{"Pagehound"}
        @for line in policy.lines().map(str::trim).filter(|s| !s.is_empty()) {
            @if let Some(title) = line.strip_prefix("# ") { h1{(title)} }
            @else if let Some(heading) = line.strip_prefix("## ") { h2{(heading)} }
            @else { p{(line)} }
        }
    }};
    Html(appearance::markup(
        "Privacy policy",
        body,
        false,
        "",
        "",
        "",
    ))
}

fn welcome(h: &HeaderMap, status: Code, msg: &str) -> Response {
    let old = cookie(h);
    let raw = old.clone().unwrap_or_else(token);
    let body = html! {main.signin{
        img.portrait src="/pagehound.webp" width="880" height="880" alt="";
        section{
            h1{"Pagehound"}
            form method="post" action="/web/sign-in"{
                (field("csrf",&csrf(&raw)))
                label for="username"{"Username"}
                input #username name="username" autocomplete="username" autocapitalize="none" spellcheck="false" required;
                label for="password"{"Password"}
                input #password name="password" type="password" autocomplete="current-password" required;
                @if !msg.is_empty(){p.error role="alert"{(msg)}}
                button.primary type="submit"{"Sign in"}
            }
            div.row{
                a.muted href="/connect"{"Connect app"}
                a.muted href="/privacy"{"Privacy policy"}
            }
        }
    }};
    let response = (
        status,
        Html(appearance::markup("Sign in", body, false, "", "", "")),
    )
        .into_response();
    if old.is_none() {
        with_cookie(response, &raw, 3600)
    } else {
        response
    }
}
fn field(name: &str, value: &str) -> Markup {
    html! {input type="hidden" name=(name) value=(value);}
}
fn enc(s: &str) -> String {
    utf8_percent_encode(s, NON_ALPHANUMERIC).to_string()
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Options {
    scope: Option<String>,
    #[serde(skip)]
    scopes: Vec<(String, String)>,
    #[serde(skip)]
    continuing: bool,
    job: String,
    via: String,
    series: String,
    genre: String,
    author: String,
    q: String,
    format: String,
    state: String,
    sort: String,
    collection: String,
    page: u32,
    spine: Option<usize>,
    paragraph: Option<usize>,
    at: Option<f64>,
    #[serde(skip)]
    seek: bool,
    view: String,
    notice: String,
    find: String,
}
impl Options {
    fn scope(&self) -> &str {
        match self.scope.as_deref() {
            None | Some("all") => "",
            Some(scope) => scope,
        }
    }
}
#[derive(Clone)]
struct Interaction;

fn navigated(h: &HeaderMap) -> bool {
    if h.contains_key("purpose") || h.contains_key("sec-purpose") {
        return false;
    }
    if h.get("x-pagehound-navigation").is_some_and(|v| v == "1") {
        return true;
    }
    match (h.get("sec-fetch-mode"), h.get("sec-fetch-dest")) {
        (Some(mode), Some(dest)) => mode == "navigate" && dest == "document",
        (None, None) => h
            .get(header::ACCEPT)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.contains("text/html")),
        _ => false,
    }
}

async fn page(
    State(s): State<App>,
    h: HeaderMap,
    method: Method,
    OriginalUri(uri): OriginalUri,
    Query(mut q): Query<Options>,
) -> Api<Response> {
    let Some(raw) = cookie(&h) else {
        return signin_page(&s, &h, Code::OK, "").await;
    };
    let path = uri.path().to_owned();
    let navigation = method == Method::GET && navigated(&h);
    let saved = unique_cookie(&h, SCOPE_COOKIE).map(str::to_owned);
    let result = request(&s, raw, false, move |c, u, key| {
        let listing = matches!(
            path.as_str(),
            "/library" | "/series" | "/genres" | "/collections" | "/authors"
        ) || path.starts_with("/author/");
        let remember = listing && navigation && q.scope.is_some();
        if listing || !q.scope().is_empty() {
            libraries::scopes(c, u, &mut q, saved.as_deref())?;
            if !q.scope().is_empty() && !q.scopes.iter().any(|(id, _)| id == q.scope()) {
                if q.scope().starts_with("library:") {
                    let body = html! {main.message{
                        h1{"Library unavailable"}
                        a href="/library?scope=all"{"Browse all books"}
                    }};
                    return Ok((
                        Code::NOT_FOUND,
                        document("Library unavailable", body, false),
                    )
                        .into_response());
                }
                return Err(match q.scope() {
                    "private" | "shared" => FORBIDDEN,
                    _ => BAD,
                });
            }
            if listing {
                libraries::filter(c, q.scope())?;
            }
        }
        let selection = remember.then(|| {
            if q.scope().is_empty() {
                "; Max-Age=0".into()
            } else {
                libraries::scope_hint(u, q.scope())
            }
        });
        let mut response = view::render(c, u, key, &path, q)?;
        if let Some(value) = selection
            && response.status().is_success()
        {
            response.headers_mut().append(
                header::SET_COOKIE,
                format!("{SCOPE_COOKIE}={value}; Path=/; HttpOnly; Secure; SameSite=Lax")
                    .parse()
                    .unwrap(),
            );
        }
        Ok(response)
    })
    .await;
    match result{
        Err(Error(Code::UNAUTHORIZED))=>signin_page(&s,&h,Code::OK,"").await,
        Err(Error(Code::NOT_FOUND))=>Ok((Code::NOT_FOUND,document("Unavailable",html!{main.message{h1{"Book unavailable"}p{"This book has moved or you no longer have access."}a href="/library"{"Back to library"}}},false)).into_response()),
        Ok(mut res)=>{
            if navigation {
                res.extensions_mut().insert(Interaction);
            }
            Ok(res)
        },
        Err(e)=>Err(e)
    }
}
async fn photo(State(s): State<App>, h: HeaderMap, Path(id): Path<String>) -> Api<Response> {
    let raw = cookie(&h).ok_or(DENIED)?;
    let _slot = s.image_slot().await?;
    request(&s, raw, false, move |c, u, _| {
        directories::portrait(c, u, &id)
    })
    .await
}
async fn cover(State(s): State<App>, h: HeaderMap, Path(item): Path<String>) -> Api<Response> {
    let raw = cookie(&h).ok_or(DENIED)?;
    let _slot = s.image_slot().await?;
    let b = request(&s, raw, false, move |c, u, _| {
        media::cover_request(c, u, &item)
    })
    .await?;
    media::render_cover(&s, b).await
}
async fn file(
    State(s): State<App>,
    h: HeaderMap,
    method: Method,
    OriginalUri(uri): OriginalUri,
    Path((item, index)): Path<(String, usize)>,
) -> Api<Response> {
    let download = uri.path().starts_with("/web/download/");
    let (b, login) = request(&s, cookie(&h).ok_or(DENIED)?, false, move |c, u, _| {
        let b = book(c, &u.id, &item)?;
        if (download && !u.download) || (!download && b.kind != "audio") {
            return Err(FORBIDDEN);
        }
        Ok((b, u.login.clone()))
    })
    .await?;
    stream::browser(s, h, method, b, index, login, download).await
}
pub(crate) fn refresh_pairs(s: &Store) {
    if let Ok(c) = s.connect() {
        let _ = reconcile(&c);
    }
}
pub(crate) fn scan_due(s: &Store, elapsed: u64, default: u64) -> bool {
    let Ok(c) = s.connect() else { return false };
    if setting(&c, "pending_scan", "no").is_ok_and(|v| v == "yes")
        && c.execute("DELETE FROM server_options WHERE name='pending_scan'", [])
            .is_ok_and(|n| n > 0)
    {
        return true;
    }
    match setting(&c, "scan", "default").as_deref() {
        Ok("manual") => false,
        Ok("hour") => elapsed >= 3600,
        Ok("night") => elapsed >= 3600 && now() / HOUR % 24 == 2,
        _ => elapsed >= default,
    }
}
pub(super) fn name(c: &Connection) -> String {
    setting(c, "name", "Pagehound").unwrap_or_else(|_| "Pagehound".into())
}
