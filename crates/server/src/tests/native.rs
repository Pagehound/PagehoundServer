use super::*;

async fn sign_in(app: &Router, name: &str) -> Value {
    call(
        app,
        "POST",
        "/v1/session",
        "",
        json!({"username":name,"password":PASSWORD}),
        200,
    )
    .await
}
async fn get(app: &Router, path: &str, t: &str, code: u16) -> Value {
    call(app, "GET", path, t, Value::Null, code).await
}
#[tokio::test]
async fn native_session_rotation_and_original_access() {
    let (_dir, s, root) = setup();
    mp3(&root.join("one.mp3"), 42);
    s.scan(false).unwrap();
    s.user("reader", PASSWORD, &["Shelf".into()], false)
        .unwrap();
    let app = http::router(s.clone()).unwrap();
    let info = get(&app, "/v1/info", "", 200).await;
    assert_eq!(info["product"], "Pagehound");
    assert_eq!(info["version"], 1);
    let session = sign_in(&app, "reader").await;
    assert_eq!(session["instance"], info["instance"]);
    assert_eq!(session["generation"], info["generation"]);
    assert_eq!(session["download"], false);
    assert_eq!(session["libraries"][0]["name"], "Shelf");
    let old = session["accessToken"].as_str().unwrap();
    get(&app, "/v1/me", old, 200).await;
    let refresh = json!({"refreshToken":session["refreshToken"]});
    let next = call(&app, "POST", "/v1/refresh", "", refresh.clone(), 200).await;
    call(&app, "POST", "/v1/refresh", "", refresh, 401).await;
    get(&app, "/v1/me", old, 401).await;
    let token = next["accessToken"].as_str().unwrap();
    let item = &catalog(&s)[0];
    get(&app, &format!("/v1/files/{item}/1"), token, 403).await;
    let range = Request::builder()
        .uri(format!("/v1/playback/{item}/1"))
        .header("authorization", format!("Bearer {token}"))
        .header("range", "bytes=1-6")
        .body(Body::empty())
        .unwrap();
    let response = app.clone().oneshot(range).await.unwrap();
    assert_eq!(response.status(), 206);
    assert_eq!(response.headers()["content-length"], "6");
    assert!(response.headers().contains_key("etag"));
    let cookie = Request::builder()
        .uri("/v1/me")
        .header("authorization", format!("Bearer {token}"))
        .header("cookie", "a=b")
        .body(Body::empty())
        .unwrap();
    assert_eq!(app.clone().oneshot(cookie).await.unwrap().status(), 401);
    call(&app, "POST", "/v1/logout", token, Value::Null, 200).await;
    get(&app, "/v1/me", token, 401).await;
    let restarted = http::router(s).unwrap();
    assert_eq!(get(&restarted, "/v1/info", "", 200).await, info);
}

#[tokio::test]
async fn preview_is_read_only_and_single_use() {
    let (_dir, s, _root) = setup();
    s.user("reader", PASSWORD, &["Shelf".into()], true).unwrap();
    let app = http::router(s).unwrap();
    let session = call(
        &app,
        "POST",
        "/v1/session",
        "",
        json!({"username":"reader","password":PASSWORD,"preview":true}),
        200,
    )
    .await;
    let t = session["accessToken"].as_str().unwrap();
    assert!(session["refreshToken"].is_null());
    get(&app, "/v1/me", t, 200).await;
    get(&app, "/api/me", t, 401).await;
    get(&app, "/v1/files/x/1", t, 401).await;
    let bound = call(&app, "POST", "/v1/activate", t, Value::Null, 200).await;
    call(&app, "POST", "/v1/activate", t, Value::Null, 401).await;
    assert!(bound["refreshToken"].is_string());
    get(&app, "/v1/me", t, 401).await;
    get(&app, "/v1/me", bound["accessToken"].as_str().unwrap(), 200).await;
}
#[tokio::test]
async fn native_catalog_restarts_on_change_and_scopes_deltas() {
    let (_dir, s, root) = setup();
    mp3(&root.join("original.mp3"), 37);
    s.scan(false).unwrap();
    s.user("reader", PASSWORD, &["Shelf".into()], true).unwrap();
    let app = http::router(s.clone()).unwrap();
    let c = s.connect().unwrap();
    let item = &catalog(&s)[0];
    // Replicate the small scanner record so the fixture spans two pages.
    c.execute_batch("WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<50)
        INSERT INTO items SELECT 'copy-'||i,library,'digest-'||i,active,added,title,author,kind,tracks FROM n CROSS JOIN items;").unwrap();
    let session = sign_in(&app, "reader").await;
    let t = session["accessToken"].as_str().unwrap();
    let a = get(&app, "/v1/catalog", t, 200).await;
    assert_eq!(a["items"].as_array().unwrap().len(), 50);
    let cur = format!("/v1/catalog?cursor={}", a["cursor"].as_str().unwrap());
    let b = get(&app, &cur, t, 200).await;
    assert!(b["cursor"].is_null());
    assert_eq!(a["snapshot"], b["snapshot"]);
    assert_eq!(b["items"].as_array().unwrap().len(), 1);
    let delta = format!("/v1/changes?since={}", a["snapshot"].as_str().unwrap());
    let user = session["userId"].as_str().unwrap();
    c.execute(
        "INSERT INTO ratings VALUES(?,?,4,1)",
        rusqlite::params![user, item],
    )
    .unwrap();
    c.execute("UPDATE items SET active=0 WHERE id='copy-2'", [])
        .unwrap();
    get(&app, &cur, t, 410).await;
    let v = get(&app, &delta, t, 200).await;
    assert_eq!(v["items"].as_array().unwrap().len(), 1);
    assert_eq!(v["items"][0]["rating"], 4);
    assert_eq!(v["items"][0]["ratingRevision"], 1);
    assert_eq!(v["removed"], json!(["copy-2"]));
    c.execute("DELETE FROM grants WHERE user=?", [user])
        .unwrap();
    get(&app, &delta, t, 410).await;
    assert_eq!(get(&app, "/v1/catalog", t, 200).await["items"], json!([]));
    get(&app, &format!("/v1/items/{item}"), t, 404).await;
}
