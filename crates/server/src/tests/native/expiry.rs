use super::*;
use rusqlite::{Connection, params};
use storage::now;

const HOUR: i64 = 3_600_000;
const DAY: i64 = 24 * HOUR;
const WINDOW: i64 = 90 * DAY;

// Move only the synthetic fixture's deadlines, never the machine's clock.
fn advance(c: &Connection, days: i64) {
    c.execute(
        "UPDATE logins SET access_until=access_until-?1,expires=expires-?1",
        [days * DAY],
    )
    .unwrap();
}

fn deadlines(c: &Connection, predicate: &str) -> (i64, i64) {
    c.query_row(
        &format!("SELECT access_until,expires FROM logins WHERE {predicate}"),
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
    .unwrap()
}

fn renewed(at: i64, expires: i64) {
    assert!((at + WINDOW..=now() + WINDOW).contains(&expires));
}

async fn signal(app: &Router, t: &str, status: u16) {
    let r = app
        .clone()
        .oneshot(
            Request::post("/v1/session/activity")
                .header("authorization", format!("Bearer {t}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r.status(), status);
    if status == 200 {
        assert_eq!(
            to_bytes(r.into_body(), 1024).await.unwrap(),
            r#"{"ok":true}"#
        );
    }
}

#[tokio::test]
async fn active_beyond_day_90_then_expires_after_90_idle_days() {
    let (_dir, s, _) = setup();
    s.user("reader", PASSWORD, &["Shelf".into()], true).unwrap();
    let app = http::router(s.clone()).unwrap();
    let c = s.connect().unwrap();
    let at = now();
    let mut auth = sign_in(&app, "reader").await;
    renewed(at, deadlines(&c, "1").1);
    let rotate = async |auth: &Value, status| {
        call(
            &app,
            "POST",
            "/v1/refresh",
            "",
            json!({"refreshToken":auth["refreshToken"]}),
            status,
        )
        .await
    };
    // Same device at days 89 and 120. Hourly access expired both times.
    for days in [89, 31] {
        advance(&c, days);
        let prior = deadlines(&c, "1").1;
        signal(&app, auth["accessToken"].as_str().unwrap(), 401).await;
        let next = rotate(&auth, 200).await;
        rotate(&auth, 401).await;
        auth = next;
        let t = auth["accessToken"].as_str().unwrap();
        get(&app, "/v1/me", t, 200).await;
        get(&app, "/v1/catalog", t, 200).await;
        get(&app, "/v1/activity", t, 200).await;
        call(&app, "POST", "/v1/session/activity", t, json!({}), 400).await;
        let (hourly, expires) = deadlines(&c, "1");
        assert_eq!(expires, prior);
        assert!(hourly <= now() + HOUR && hourly > now());
        let at = now();
        signal(&app, t, 200).await;
        let (access, expires) = deadlines(&c, "1");
        assert_eq!(access, hourly);
        renewed(at, expires);
    }
    advance(&c, 89);
    auth = rotate(&auth, 200).await;
    advance(&c, 1);
    // Even an unexpired access credential cannot outlive its login.
    c.execute("UPDATE logins SET access_until=?", [now() + HOUR])
        .unwrap();
    let expired = deadlines(&c, "1");
    assert!(expired.1 <= now());
    signal(&app, auth["accessToken"].as_str().unwrap(), 401).await;
    rotate(&auth, 401).await;
    assert_eq!(deadlines(&c, "1"), expired);
}

#[tokio::test]
async fn preview_disabled_revoked_and_logged_out_do_not_renew() {
    let (_dir, s, _) = setup();
    s.user("reader", PASSWORD, &["Shelf".into()], true).unwrap();
    let app = http::router(s.clone()).unwrap();
    let c = s.connect().unwrap();
    let v = call(
        &app,
        "POST",
        "/v1/session",
        "",
        json!({"username":"reader","password":PASSWORD,"preview":true}),
        200,
    )
    .await;
    let t = v["accessToken"].as_str().unwrap();
    let preview = deadlines(&c, "1");
    assert!(preview.1 <= now() + HOUR / 4);
    signal(&app, t, 401).await;
    assert_eq!(deadlines(&c, "1"), preview);
    let at = now();
    let active = call(&app, "POST", "/v1/activate", t, Value::Null, 200).await;
    renewed(at, deadlines(&c, "1").1);
    let token = active["accessToken"].as_str().unwrap();
    c.execute_batch("UPDATE users SET active=0; UPDATE logins SET expires=expires-10000")
        .unwrap();
    let before = deadlines(&c, "1");
    signal(&app, token, 401).await;
    assert_eq!(deadlines(&c, "1"), before);
    c.execute("UPDATE users SET active=1", []).unwrap();
    call(&app, "POST", "/v1/logout", token, Value::Null, 200).await;
    signal(&app, token, 401).await;
    let auth = sign_in(&app, "reader").await;
    c.execute("DELETE FROM logins", []).unwrap();
    signal(&app, auth["accessToken"].as_str().unwrap(), 401).await;
    call(
        &app,
        "POST",
        "/v1/refresh",
        "",
        json!({"refreshToken":auth["refreshToken"]}),
        401,
    )
    .await;
    assert!(
        !c.prepare("SELECT 1 FROM logins")
            .unwrap()
            .exists([])
            .unwrap()
    );
}

#[tokio::test]
async fn upgrade_once_only_for_existing_live_logins() {
    let (_dir, s, _) = setup();
    s.user("reader", PASSWORD, &["Shelf".into()], true).unwrap();
    let c = s.connect().unwrap();
    c.execute_batch(include_str!("../../http/catalog.sql"))
        .unwrap();
    c.execute_batch(include_str!("../../http/web/schema.sql"))
        .unwrap();
    c.execute_batch(include_str!("../../http/web/native/schema.sql"))
        .unwrap();
    let at = now();
    let old = at + DAY;
    for (id, access, until, expires) in [
        ("device", "d", at - HOUR, old),
        ("browser", "web:b", old, old),
        ("inactive", "web:x", at, old),
        ("expired", "e", old, at),
        ("preview", "p", old, at + HOUR / 4),
        ("tool", "web:t", at + HOUR, at + HOUR),
    ] {
        c.execute(
            "INSERT INTO logins SELECT ?1,id,?2,?1,?3,?4 FROM users",
            params![id, access, until, expires],
        )
        .unwrap();
    }
    c.execute_batch(
        "INSERT INTO native_devices VALUES('device');
        INSERT INTO native_preview VALUES('preview','ticket');
        INSERT INTO native_tools VALUES('device','grant',NULL,0,'tool');",
    )
    .unwrap();
    let _first = http::router(s.clone()).unwrap();
    let device = deadlines(&c, "id='device'");
    renewed(at, device.1);
    assert_eq!(device.0, at - HOUR);
    assert_eq!(deadlines(&c, "id='browser'"), (device.1, device.1));
    assert_eq!(deadlines(&c, "id='inactive'"), (at, old));
    assert_eq!(deadlines(&c, "id='expired'"), (old, at));
    assert_eq!(deadlines(&c, "id='preview'").1, at + HOUR / 4);
    assert_eq!(deadlines(&c, "id='tool'"), (at + HOUR, at + HOUR));
    advance(&c, 89);
    let _second = http::router(s).unwrap();
    assert_eq!(deadlines(&c, "id='device'").1, device.1 - 89 * DAY);
}

#[tokio::test]
async fn browser_cookie_renews_only_for_navigation_and_submissions() {
    let p = Pair::new().await;
    let c = p.store.connect().unwrap();
    let at = now();
    let cookie = p.open_browser().await;
    let web = "access GLOB 'web:*'";
    renewed(at, deadlines(&c, web).1);
    advance(&c, 89);
    let old = deadlines(&c, web);
    let visit = async |method: &str, headers: &[(&str, &str)]| {
        let mut req = Request::builder()
            .method(method)
            .uri("/activity")
            .header("cookie", format!("{cookie}; __Host-pagehound-day=dark"));
        for (k, v) in headers {
            req = req.header(*k, *v);
        }
        let r = p
            .app
            .clone()
            .oneshot(req.body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        r.headers()
            .get_all("set-cookie")
            .iter()
            .map(|h| h.to_str().unwrap().to_owned())
            .collect::<Vec<_>>()
    };
    for (method, headers) in [
        ("GET", vec![]),
        ("HEAD", vec![("accept", "text/html")]),
        (
            "GET",
            vec![("sec-fetch-mode", "cors"), ("sec-fetch-dest", "empty")],
        ),
        (
            "GET",
            vec![("accept", "text/html"), ("sec-purpose", "prefetch")],
        ),
        (
            "GET",
            vec![("sec-fetch-mode", "navigate"), ("sec-fetch-dest", "iframe")],
        ),
    ] {
        assert!(
            !visit(method, &headers)
                .await
                .iter()
                .any(|v| v.starts_with(&cookie))
        );
        assert_eq!(deadlines(&c, web), old);
    }
    for headers in [
        vec![("accept", "text/html")],
        vec![("sec-fetch-mode", "cors"), ("x-pagehound-navigation", "1")],
        vec![
            ("sec-fetch-mode", "navigate"),
            ("sec-fetch-dest", "document"),
        ],
    ] {
        let at = now();
        let cookies = visit("GET", &headers).await;
        assert!(cookies.contains(&format!(
            "{cookie}; Path=/; HttpOnly; Secure; SameSite=Lax; Max-Age=7776000"
        )));
        assert!(
            cookies
                .iter()
                .any(|v| v.starts_with("__Host-pagehound-day=;"))
        );
        let (until, expires) = deadlines(&c, web);
        assert_eq!(until, expires);
        renewed(at, expires);
        advance(&c, 31);
    }
    let (_, html) = p.browser("/", &cookie, "", 200).await;
    let key = html
        .split("data-csrf=\"")
        .nth(1)
        .unwrap()
        .split('"')
        .next()
        .unwrap();
    let before = deadlines(&c, web);
    p.browser(
        "/web/appearance",
        &cookie,
        &format!("csrf={key}&revision=x"),
        200,
    )
    .await;
    assert_eq!(deadlines(&c, web), before);
    let at = now();
    let audio = p.a["id"].as_str().unwrap();
    let (renewal, _) = p
        .browser(
            "/web/position",
            &cookie,
            &format!("csrf={key}&item={audio}&seconds=1"),
            200,
        )
        .await;
    assert_eq!(renewal, cookie);
    renewed(at, deadlines(&c, web).1);
    advance(&c, 1);
    let unchanged = deadlines(&c, web);
    let (renewal, _) = p
        .browser(
            "/web/position",
            &cookie,
            &format!("csrf={key}&item={audio}&seconds=1&base=1"),
            200,
        )
        .await;
    assert!(renewal.is_empty());
    assert_eq!(deadlines(&c, web), unchanged);
    p.browser("/web/sign-out", &cookie, &format!("csrf={key}"), 303)
        .await;
    assert!(
        !visit("GET", &[("accept", "text/html")])
            .await
            .iter()
            .any(|v| v.starts_with(&cookie))
    );
}

#[tokio::test]
async fn playback_and_new_receipts_count_but_head_and_replays_do_not() {
    let p = Pair::new().await;
    let c = p.store.connect().unwrap();
    let manager = "user=(SELECT id FROM users WHERE username='manager')";
    let age = || {
        c.execute("UPDATE logins SET expires=expires-?1", [DAY])
            .unwrap();
        deadlines(&c, manager).1
    };
    let url = format!("/v1/playback/{}/1", p.a["id"].as_str().unwrap());
    let old = age();
    for method in ["HEAD", "GET"] {
        let req = Request::builder()
            .uri(&url)
            .method(method)
            .header("authorization", format!("Bearer {}", p.token))
            .header("range", "bytes=1-6");
        let r = p
            .app
            .clone()
            .oneshot(req.body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert!(r.status().is_success());
        if method == "HEAD" {
            assert_eq!(deadlines(&c, manager).1, old);
        } else {
            assert_eq!(r.status(), 206);
            assert!(deadlines(&c, manager).1 > old);
        }
    }
    let op = Pair::op(&p.e, "rating", 0, json!({"stars":4}));
    let old = age();
    p.send(&op, 200).await;
    assert!(deadlines(&c, manager).1 > old);
    let old = age();
    p.send(&op, 200).await;
    assert_eq!(deadlines(&c, manager).1, old);
    // New operation IDs still don't make identical position saves activity.
    p.send(&Pair::op(&p.a, "place", 0, json!({"seconds":1.0})), 200)
        .await;
    let old = age();
    p.send(&Pair::op(&p.a, "place", 1, json!({"seconds":1.0})), 200)
        .await;
    assert_eq!(deadlines(&c, manager).1, old);
}

#[tokio::test]
async fn paused_listener_reports_after_another_device_moves_do_not_renew() {
    let mut p = Pair::new().await;
    p.mapped().await;
    let live = p.player().await;
    p.send(&p.movement(true, json!({"seconds":2.0})), 200).await;
    let c = p.store.connect().unwrap();
    let manager = "user=(SELECT id FROM users WHERE username='manager')";
    for (stamp, seconds, moved) in [
        (1, 40., true),
        (2, 40., false),
        (3, 41., true),
        (4, 41., false),
    ] {
        c.execute("UPDATE logins SET expires=expires-?1", [DAY])
            .unwrap();
        let before = deadlines(&c, manager);
        call(
            &p.app,
            "POST",
            &live,
            &p.token,
            json!({"currentTime":seconds,"updatedAt":stamp}),
            409,
        )
        .await;
        assert_eq!(deadlines(&c, manager).1 > before.1, moved);
    }
}

#[tokio::test]
async fn listener_refresh_and_idle_sync_dont_count_but_listening_does() {
    let (_dir, s, root) = setup();
    mp3(&root.join("Pond.mp3"), 8);
    s.scan(false).unwrap();
    s.user("reader", PASSWORD, &["Shelf".into()], true).unwrap();
    let app = http::router(s.clone()).unwrap();
    let c = s.connect().unwrap();
    let key = &catalog(&s)[0];
    let auth = call(
        &app,
        "POST",
        "/login",
        "",
        json!({"username":"reader","password":PASSWORD}),
        200,
    )
    .await;
    advance(&c, 89);
    let before = deadlines(&c, "1").1;
    let req = Request::post("/auth/refresh").header(
        "x-refresh-token",
        auth["user"]["refreshToken"].as_str().unwrap(),
    );
    let r = app
        .clone()
        .oneshot(req.body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    let auth: Value =
        serde_json::from_slice(&to_bytes(r.into_body(), 1 << 20).await.unwrap()).unwrap();
    let t = auth["user"]["accessToken"].as_str().unwrap();
    get(&app, "/api/me", t, 200).await;
    assert_eq!(deadlines(&c, "1").1, before);
    let at = now();
    let session = play(&app, key, t).await;
    renewed(at, deadlines(&c, "1").1);
    let path = format!("/api/session/{}/sync", session["id"].as_str().unwrap());
    let sync = async |seconds: f64| {
        call(&app, "POST", &path, t, json!({"currentTime":seconds}), 200).await;
    };
    c.execute("UPDATE logins SET expires=expires-?1", [DAY])
        .unwrap();
    let old = deadlines(&c, "1");
    for stamp in [1, 2] {
        call(
            &app,
            "POST",
            &path,
            t,
            json!({"currentTime":0,"updatedAt":stamp}),
            200,
        )
        .await;
    }
    assert_eq!(deadlines(&c, "1"), old);
    let at = now();
    call(
        &app,
        "POST",
        &path,
        t,
        json!({"currentTime":1.4,"updatedAt":3}),
        200,
    )
    .await;
    renewed(at, deadlines(&c, "1").1);
    c.execute("UPDATE logins SET expires=expires-?1", [DAY])
        .unwrap();
    let old = deadlines(&c, "1");
    sync(1.4).await;
    assert_eq!(deadlines(&c, "1"), old);
    let at = now();
    let batch = json!({"sessions":[{"id":"local","libraryItemId":key,"startedAt":at,"updatedAt":at,"currentTime":2.1}]});
    call(
        &app,
        "POST",
        "/api/session/local-all",
        t,
        batch.clone(),
        200,
    )
    .await;
    renewed(at, deadlines(&c, "1").1);
    c.execute("UPDATE logins SET expires=expires-?1", [DAY])
        .unwrap();
    let old = deadlines(&c, "1");
    let mut retry = batch.clone();
    call(&app, "POST", "/api/session/local-all", t, batch, 200).await;
    retry["sessions"][0]["updatedAt"] = json!(at + 1);
    call(&app, "POST", "/api/session/local-all", t, retry, 200).await;
    assert_eq!(deadlines(&c, "1"), old);
}
