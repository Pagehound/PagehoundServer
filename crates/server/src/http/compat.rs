use super::*;

pub(super) async fn ping() -> Json<Value> {
    Json(json!({"success":true}))
}

// Log only fixed protocol vocabulary. Request paths can include playback
// credentials, personal search strings and device-specific identifiers.
pub(super) async fn listener_status(
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    let listener = req
        .headers()
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.to_ascii_lowercase().contains("prologue"));
    let label = listener.then(|| {
        req.uri()
            .path()
            .split('/')
            .take(6)
            .map(|s| match s {
                "" | "api" | "authorize" | "status" | "auth" | "refresh" | "logout" | "ping"
                | "login" | "libraries" | "items" | "me" | "search" | "personalized"
                | "session" | "progress" | "series" | "collections" | "playlists" | "authors"
                | "filterdata" | "stats" | "sync" | "close" | "cover" | "play" | "socket.io"
                | "file" | "download" | "item" | "local" | "batch" | "get" | "sessions"
                | "items-in-progress" | "listening-sessions" | "recent" | "listening-stats"
                | "bookmarks" => s,
                _ => "_",
            })
            .collect::<Vec<_>>()
            .join("/")
    });
    let method = match *req.method() {
        axum::http::Method::HEAD => "HEAD",
        axum::http::Method::GET => "GET",
        axum::http::Method::POST => "POST",
        _ => "other",
    };
    let auth = if req.headers().contains_key(header::COOKIE) {
        "cookie"
    } else if req.headers().contains_key(header::AUTHORIZATION) {
        "header"
    } else if req
        .uri()
        .query()
        .unwrap_or("")
        .split('&')
        .any(|kv| kv.starts_with("token="))
    {
        "token"
    } else {
        "other"
    };
    let res = next.run(req).await;
    if let Some(route) = label {
        eprintln!("Listener {route} {} {method} {auth}", res.status().as_u16());
    }
    res
}

// ABS players use the legacy query parameter for images and for media
// frameworks that cannot attach headers. Keep it out of every other route.
pub(super) fn media_headers(mut h: HeaderMap, uri: &axum::http::Uri) -> Api<HeaderMap> {
    #[derive(Deserialize)]
    struct Credentials {
        token: Option<String>,
    }
    let Query(query) = Query::<Credentials>::try_from_uri(uri).map_err(|_| DENIED)?;
    if let Some(raw) = query.token {
        if raw.is_empty() || raw.len() > 256 || !raw.is_ascii() {
            return Err(DENIED);
        }
        if h.contains_key(header::AUTHORIZATION) {
            if bearer(&h)? != digest(&raw) {
                return Err(DENIED);
            }
        } else {
            let mut auth =
                header::HeaderValue::from_str(&format!("Bearer {raw}")).map_err(|_| DENIED)?;
            auth.set_sensitive(true);
            h.insert(header::AUTHORIZATION, auth);
        }
    }
    Ok(h)
}
