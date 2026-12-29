use super::*;
use axum::response::Response;
use sha2::{Digest, Sha256};

impl Pair {
    async fn grant(&self, t: &str) -> Value {
        call(&self.app, "POST", "/v1/tools", t, json!({}), 200).await
    }
    async fn close_grant(&self, t: &str, v: &Value) {
        call(
            &self.app,
            "POST",
            "/v1/tools/close",
            t,
            json!({"id":v["id"]}),
            200,
        )
        .await;
    }
    async fn open(&self, v: &Value) -> Response {
        self.app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/web/tools?target=%2Factivity%3Fjob%3Dtest-2")
                    .header("sec-fetch-site", "none")
                    .header("cookie", opening(v))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap()
    }
    async fn tool_cookie(&self, v: &Value) -> String {
        let res = self.open(v).await;
        assert_eq!(res.status(), 303);
        check_redirect(res)
    }
}

fn opening(v: &Value) -> String {
    format!("__Host-pagehound-open={}", v["ticket"].as_str().unwrap())
}
fn check_redirect(res: Response) -> String {
    assert_eq!(res.headers()["location"], "/activity?job=test-2");
    assert_eq!(res.headers()["cache-control"], "private, no-store");
    let mut cookies = res.headers().get_all("set-cookie").iter();
    let value = cookies.next().unwrap().to_str().unwrap();
    assert!(value.starts_with("__Host-pagehound=t-"));
    assert!(value.ends_with("; Path=/; Secure; HttpOnly; SameSite=Lax"));
    assert!(!value.contains("Max-Age"));
    assert!(
        cookies
            .next()
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("__Host-pagehound-open=; Max-Age=0;")
    );
    value.split(';').next().unwrap().into()
}
fn csrf(cookie: &str) -> String {
    format!(
        "{:x}",
        Sha256::digest(format!("form:{}", cookie.split_once('=').unwrap().1))
    )
}

#[tokio::test]
async fn only_native_sign_in_can_open_tools_and_refresh_keeps_that_decision() {
    let p = Pair::new().await;
    let preview = call(
        &p.app,
        "POST",
        "/v1/session",
        "",
        json!({"username":"reader","password":PASSWORD,"preview":true}),
        200,
    )
    .await;
    assert_eq!(preview["tools"], false);
    let token = preview["accessToken"].as_str().unwrap();
    call(&p.app, "POST", "/v1/tools", token, json!({}), 401).await;
    get(&p.app, "/v1/activity", token, 401).await;
    get(&p.app, "/v1/reading", token, 401).await;
    get(&p.app, "/v1/authors/x", token, 401).await;
    let listener = login(&p.app, "reader").await;
    call(&p.app, "POST", "/v1/tools", &listener, json!({}), 403).await;
    let signed = call(&p.app, "POST", "/v1/activate", token, Value::Null, 200).await;
    assert_eq!(signed["tools"], true);
    let grant = p.grant(signed["accessToken"].as_str().unwrap()).await;
    let rotated = call(
        &p.app,
        "POST",
        "/v1/refresh",
        "",
        json!({"refreshToken":signed["refreshToken"]}),
        200,
    )
    .await;
    assert_eq!(rotated["tools"], true);
    let cookie = p.tool_cookie(&grant).await;
    p.browser("/admin", &cookie, "", 403).await;
    p.browser("/settings", &cookie, "", 200).await;
    let c = p.store.connect().unwrap();
    c.execute("DELETE FROM native_devices", []).unwrap();
    let legacy = call(
        &p.app,
        "POST",
        "/v1/refresh",
        "",
        json!({"refreshToken":rotated["refreshToken"]}),
        200,
    )
    .await;
    assert_eq!(legacy["tools"], false);
    call(
        &p.app,
        "POST",
        "/v1/tools",
        legacy["accessToken"].as_str().unwrap(),
        json!({}),
        403,
    )
    .await;
}

#[tokio::test]
async fn one_browser_per_device_with_ordinary_form_protection() {
    let p = Pair::new().await;
    let previous = p.open_browser().await;
    let before = get(&p.app, "/v1/catalog", &p.token, 200).await;
    let first = p.grant(&p.token).await;
    let open = opening(&first);
    for path in [
        "/web/tools?target=//elsewhere",
        "/web/tools?target=/covers/x%2Fz",
        "/web/tools?target=/admin&a=x",
        "/web/tools?target=/settings&target=/admin",
    ] {
        p.browser(path, &open, "", 400).await;
    }
    for (header, value) in [
        ("cookie", previous.as_str()),
        ("cookie", &open),
        ("origin", "https://elsewhere"),
        ("sec-fetch-site", "cross-site"),
        ("sec-fetch-mode", "no-cors"),
        ("authorization", "other"),
    ] {
        let res = p
            .app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/web/tools")
                    .header("cookie", &open)
                    .header(header, value)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert!(res.status().is_client_error());
    }
    let head = Request::builder()
        .method("HEAD")
        .uri("/web/tools")
        .header("cookie", &open)
        .body(Body::empty())
        .unwrap();
    assert_eq!(p.app.clone().oneshot(head).await.unwrap().status(), 405);
    let (a, b) = tokio::join!(p.open(&first), p.open(&first));
    let (winner, other) = if a.status() == 303 { (a, b) } else { (b, a) };
    assert_eq!(winner.status(), 303);
    assert_eq!(other.status(), 401);
    let cookie = check_redirect(winner);
    let key = csrf(&cookie);
    let settings = p.browser("/settings", &cookie, "", 200).await.1;
    assert!(settings.contains("Other sessions (1)"));
    assert!(settings.contains(r#"href="/privacy">Privacy policy</a>"#));
    p.browser("/web/change", &cookie, "csrf=bad&op=revoke", 403)
        .await;
    p.browser(
        "/web/change",
        &cookie,
        &format!("csrf={key}&op=revoke"),
        303,
    )
    .await;
    p.browser(
        "/web/sign-in",
        &cookie,
        &format!("csrf={key}&username=manager&password=test"),
        403,
    )
    .await;
    p.browser("/admin", &cookie, "", 200).await;
    p.browser("/web/photo/missing", &previous, "", 401).await;
    for path in [
        "/web/audio/x/1",
        "/web/download/x/1",
        "/web/output/x",
        "/web/position",
        "/along/x",
        "/switch/x",
        "/listen/x",
        "/read/x",
    ] {
        p.browser(path, &cookie, "", 403).await;
    }
    p.close_grant(&p.reader, &first).await;
    p.browser("/admin", &cookie, "", 200).await;
    let next = p.grant(&p.token).await;
    p.browser("/web/photo/missing", &cookie, "", 401).await;
    p.close_grant(&p.token, &first).await;
    let cookie = p.tool_cookie(&next).await;
    p.close_grant(&p.token, &next).await;
    p.close_grant(&p.token, &next).await;
    p.browser("/web/photo/missing", &cookie, "", 401).await;
    let cookie = p.tool_cookie(&p.grant(&p.token).await).await;
    p.browser(
        "/web/sign-out",
        &cookie,
        &format!("csrf={}", csrf(&cookie)),
        303,
    )
    .await;
    p.browser("/web/photo/missing", &cookie, "", 401).await;
    assert_eq!(get(&p.app, "/v1/catalog", &p.token, 200).await, before);
    let cookie = p.tool_cookie(&p.grant(&p.token).await).await;
    call(&p.app, "POST", "/v1/logout", &p.token, Value::Null, 200).await;
    p.browser("/web/photo/missing", &cookie, "", 401).await;
    let c = p.store.connect().unwrap();
    assert!(
        !c.prepare("SELECT 1 FROM native_tools")
            .unwrap()
            .exists([])
            .unwrap()
    );
    assert!(
        !c.prepare("PRAGMA foreign_key_check")
            .unwrap()
            .exists([])
            .unwrap()
    );
}

#[tokio::test]
async fn web_browser_can_sign_out_the_whole_app_as_one_device() {
    let p = Pair::new().await;
    let app = p.tool_cookie(&p.grant(&p.token).await).await;
    let web = p.open_browser().await;
    let settings = p.browser("/settings", &web, "", 200).await.1;
    assert!(settings.contains("Other sessions (1)"));
    let path = format!("/book/{}", p.a["id"].as_str().unwrap());
    let play = format!("href=\"/listen/{}", p.a["id"].as_str().unwrap());
    assert!(p.browser(&path, &web, "", 200).await.1.contains(&play));
    assert!(!p.browser(&path, &app, "", 200).await.1.contains(&play));
    p.browser(
        "/web/change",
        &web,
        &format!("csrf={}&op=revoke", csrf(&web)),
        303,
    )
    .await;
    get(&p.app, "/v1/me", &p.token, 401).await;
    p.browser("/web/photo/missing", &app, "", 401).await;
    p.browser("/admin", &web, "", 200).await;
}

#[tokio::test]
async fn tools_expire_on_idle_disable_restore_and_login_sweep() {
    let p = Pair::new().await;
    let c = p.store.connect().unwrap();
    let first = p.grant(&p.token).await;
    c.execute("UPDATE native_tools SET deadline=0", []).unwrap();
    assert_eq!(p.open(&first).await.status(), 401);
    let grant = p.grant(&p.token).await;
    c.execute("UPDATE users SET active=0 WHERE username='manager'", [])
        .unwrap();
    assert_eq!(p.open(&grant).await.status(), 401);
    c.execute("UPDATE users SET active=1 WHERE username='manager'", [])
        .unwrap();
    let cookie = p.tool_cookie(&p.grant(&p.token).await).await;
    let backup = p._dir.path().join("tools.age");
    p.store.backup(&backup, PASSWORD.into()).unwrap();
    let restored = Store::new(&p._dir.path().join("restored"), true).unwrap();
    restored.restore(&backup, PASSWORD.into()).unwrap();
    for table in ["native_devices", "native_tools", "logins"] {
        assert!(
            !restored
                .connect()
                .unwrap()
                .prepare(&format!("SELECT 1 FROM {table}"))
                .unwrap()
                .exists([])
                .unwrap()
        );
    }
    c.execute(
        "UPDATE logins SET access_until=0 WHERE id IN (SELECT child FROM native_tools)",
        [],
    )
    .unwrap();
    p.browser("/web/photo/missing", &cookie, "", 401).await;
    p.browser(
        "/web/sign-in",
        &cookie,
        &format!("csrf={}&username=x&password=x", csrf(&cookie)),
        403,
    )
    .await;
    c.execute(
        "UPDATE logins SET expires=0 WHERE id IN (SELECT child FROM native_tools)",
        [],
    )
    .unwrap();
    sign_in(&p.app, "reader").await;
    assert!(
        !c.prepare("SELECT 1 FROM native_tools")
            .unwrap()
            .exists([])
            .unwrap()
    );
    get(&p.app, "/v1/me", &p.token, 200).await;
}

#[tokio::test]
async fn upload_renews_within_parent_cap_and_close_releases_draft() {
    let p = Pair::new().await;
    let c = p.store.connect().unwrap();
    let grant = p.grant(&p.token).await;
    let cookie = p.tool_cookie(&grant).await;
    let upload = async |cookie: &str, path: &str, body: String, code: u16| {
        let req = Request::builder()
            .method("POST")
            .uri(format!("/web/uploads{path}"))
            .header("host", "localhost")
            .header("origin", "https://localhost")
            .header("cookie", cookie)
            .header("x-pagehound-csrf", csrf(cookie))
            .header("content-type", "application/json")
            .body(Body::from(body))
            .unwrap();
        let res = p.app.clone().oneshot(req).await.unwrap();
        assert_eq!(res.status(), code);
        serde_json::from_slice::<Value>(&to_bytes(res.into_body(), 10000).await.unwrap())
            .unwrap_or(Value::Null)
    };
    let manifest =
        json!({"library":p.a["library"],"files":[{"name":"new.mp3","size":4}]}).to_string();
    let draft = upload(&cookie, "", manifest.clone(), 200).await;
    let cap = storage::now() + 600_000;
    c.execute(
        "UPDATE logins SET access_until=?1,expires=?2 WHERE id IN (SELECT child FROM native_tools)",
        rusqlite::params![storage::now() + 10_000, cap],
    )
    .unwrap();
    upload(
        &cookie,
        &format!("/{}/chunk/0", draft["id"].as_str().unwrap()),
        "1234".into(),
        204,
    )
    .await;
    assert_eq!(
        c.query_row(
            "SELECT access_until FROM logins WHERE id IN (SELECT child FROM native_tools)",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        cap
    );
    p.close_grant(&p.token, &grant).await;
    let cookie = p.tool_cookie(&p.grant(&p.token).await).await;
    upload(&cookie, "", manifest, 200).await;
}
