use super::*;
use axum::body::{Body, to_bytes};
use tower::ServiceExt;

const SECRET: &str = "only-in-process-fixture";

async fn request(
    r: &Router,
    method: &str,
    url: &str,
    token: &str,
    range: Option<&str>,
    body: Value,
) -> (Code, HeaderMap, Bytes) {
    let mut builder = Request::builder()
        .method(method)
        .uri(url)
        .header("Content-Type", "application/json");
    if !token.is_empty() {
        builder = builder.header("Authorization", format!("Bearer {token}"))
    }
    if let Some(v) = range {
        builder = builder.header("Range", v)
    }
    let resp = r
        .clone()
        .oneshot(builder.body(Body::from(body.to_string())).unwrap())
        .await
        .unwrap();
    let (head, body) = resp.into_parts();
    (
        head.status,
        head.headers,
        to_bytes(body, 65536).await.unwrap(),
    )
}
async fn post(r: &Router, url: &str, token: &str, body: Value, expected: u16) -> Value {
    let (code, _, b) = request(r, "POST", url, token, None, body).await;
    assert_eq!(code, expected);
    serde_json::from_slice(&b).unwrap_or(Value::Null)
}
async fn fixture() -> (Router, String, String) {
    let t = Trial::new(Bytes::from_static(b"abcdef"), 38.5, SECRET.into()).unwrap();
    let url = format!("/api/items/{}", t.item);
    let r = app(t);
    post(
        &r,
        "/login",
        "",
        json!({"username":"dev","password":"no"}),
        401,
    )
    .await;
    let account = post(
        &r,
        "/login",
        "",
        json!({"username":"dev","password":SECRET}),
        200,
    )
    .await;
    let token = account["user"]["accessToken"].as_str().unwrap().to_owned();
    (r, url, token)
}

#[tokio::test]
async fn byte_ranges_and_head() {
    let (r, item, token) = fixture().await;
    let url = format!("{item}/file/1");
    let read = async |method, tok, range| request(&r, method, &url, tok, range, Value::Null).await;
    assert_eq!(read("GET", "", None).await.0, 401);
    assert_eq!(read("GET", "wrong", Some("bytes=0-")).await.0, 401);
    for range in [None, Some("bytes=1-2"), Some("bytes=15-")] {
        let (s, h, data) = read("HEAD", &token, range).await;
        assert_eq!(s, 200);
        assert_eq!(h["content-length"], "6");
        assert!(!h.contains_key("content-range"));
        assert!(data.is_empty());
    }
    for (range, want, cr) in [
        ("bytes=1-3", "bcd", "bytes 1-3/6"),
        ("bytes=3-", "def", "bytes 3-5/6"),
        ("bytes=-2", "ef", "bytes 4-5/6"),
        ("bytes=-10", "abcdef", "bytes 0-5/6"),
        ("bytes=5-20", "f", "bytes 5-5/6"),
    ] {
        let (s, h, data) = read("GET", &token, Some(range)).await;
        assert_eq!(s, 206);
        assert_eq!(h["content-range"], cr);
        assert_eq!(h["content-type"], "audio/mp4");
        assert_eq!(data, want);
    }
    for range in ["bytes=6-", "bytes=1-0", "bytes=0-1,4-5", "bytes=-0"] {
        let (s, h, _) = read("GET", &token, Some(range)).await;
        assert_eq!(s, 416);
        assert_eq!(h["content-range"], "bytes */6");
    }
}

#[tokio::test]
async fn play_sync_rewind_close_resume_and_revoke() {
    let (r, item, token) = fixture().await;
    let play = async || post(&r, &format!("{item}/play"), &token, json!({}), 200).await;
    let start = play().await;
    let id = start["id"].as_str().unwrap();
    let session = format!("/api/session/{id}");
    let stream = async |id: &str| {
        request(
            &r,
            "GET",
            &format!("/public/session/{id}/track/1"),
            "",
            None,
            json!({}),
        )
        .await
        .0
    };
    assert_eq!(stream(id).await, 200);
    for (action, seconds, expected) in [
        ("sync", 24.125, 200),
        ("sync", 39., 400),
        ("close", 12.25, 200),
        ("sync", 32., 404),
    ] {
        post(
            &r,
            &format!("{session}/{action}"),
            &token,
            json!({"currentTime":seconds}),
            expected,
        )
        .await;
    }
    assert_eq!(stream(id).await, 404);
    let resumed = play().await;
    assert_eq!(resumed["currentTime"], 12.25);
    let profile = post(&r, "/api/authorize", &token, json!({}), 200).await;
    assert!(profile["user"]["token"].is_null() && profile["user"]["accessToken"].is_null());
    assert_eq!(profile["user"]["mediaProgress"][0]["currentTime"], 12.25);
    post(&r, "/logout", &token, json!({}), 200).await;
    post(&r, "/api/authorize", &token, json!({}), 401).await;
    assert_eq!(stream(resumed["id"].as_str().unwrap()).await, 404);
}

#[tokio::test]
async fn refresh_is_single_use_and_separate_from_access() {
    let (r, _, old) = fixture().await;
    let login = post(
        &r,
        "/login",
        "",
        json!({"username":"dev","password":SECRET}),
        200,
    )
    .await;
    let access = login["user"]["accessToken"].as_str().unwrap();
    let refresh = login["user"]["refreshToken"].as_str().unwrap();
    for tok in [&old, refresh] {
        post(&r, "/api/authorize", tok, json!({}), 401).await;
    }
    let call = async |value: &str| {
        r.clone()
            .oneshot(
                Request::post("/auth/refresh")
                    .header("x-refresh-token", value)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap()
            .status()
    };
    assert_eq!(call(access).await, 401);
    assert_eq!(call(refresh).await, 200);
    assert_eq!(call(refresh).await, 401);
    post(&r, "/api/authorize", access, json!({}), 401).await;
}

#[tokio::test]
async fn positionless_close_preserves_progress() {
    let (r, item, token) = fixture().await;
    for data in ["", "{}"] {
        let start = post(&r, &format!("{item}/play"), &token, json!({}), 200).await;
        assert_eq!(
            start["audioTracks"][0]["contentUrl"],
            format!("{item}/file/1")
        );
        let url = format!("/api/session/{}", start["id"].as_str().unwrap());
        post(&r, &format!("{url}/sync"), &token, json!({}), 400).await;
        post(
            &r,
            &format!("{url}/sync"),
            &token,
            json!({"currentTime":23.5}),
            200,
        )
        .await;
        let close = Request::post(format!("{url}/close"))
            .header("authorization", format!("Bearer {token}"))
            .body(Body::from(data))
            .unwrap();
        assert_eq!(r.clone().oneshot(close).await.unwrap().status(), 200);
        post(
            &r,
            &format!("{url}/sync"),
            &token,
            json!({"currentTime":0}),
            404,
        )
        .await;
        let profile = post(&r, "/api/authorize", &token, json!({}), 200).await;
        assert_eq!(profile["user"]["mediaProgress"][0]["currentTime"], 23.5);
    }
}
