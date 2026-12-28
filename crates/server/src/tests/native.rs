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
struct Pair {
    _dir: tempfile::TempDir,
    store: Store,
    app: Router,
    token: String,
    reader: String,
    e: Value,
    a: Value,
}
impl Pair {
    async fn new() -> Self {
        let (dir, store, root) = setup();
        fixture::meadow(File::create(root.join("meadow.epub")).unwrap()).unwrap();
        let target = root.join("story.mp3");
        mp3(&target, 12);
        fs::write(&target, fs::read(&target).unwrap().repeat(15)).unwrap();
        store.scan(false).unwrap();
        for name in ["manager", "reader"] {
            store.user(name, PASSWORD, &["Shelf".into()], true).unwrap();
        }
        let app = http::router(store.clone()).unwrap();
        let c = store.connect().unwrap();
        c.execute("UPDATE users SET role='admin' WHERE username='manager'", [])
            .unwrap();
        let token = sign_in(&app, "manager").await["accessToken"]
            .as_str()
            .unwrap()
            .to_owned();
        let reader = sign_in(&app, "reader").await["accessToken"]
            .as_str()
            .unwrap()
            .to_owned();
        let v = get(&app, "/v1/catalog", &token, 200).await;
        let [e, a] = ["epub", "audio"].map(|kind| {
            v["items"]
                .as_array()
                .unwrap()
                .iter()
                .find(|i| i["kind"] == kind)
                .unwrap()
                .clone()
        });
        Self {
            _dir: dir,
            store,
            app,
            token,
            reader,
            e,
            a,
        }
    }
    fn op(item: &Value, kind: &str, base: i64, mut data: Value) -> Value {
        data["id"] = json!(storage::id());
        data["item"] = item["id"].clone();
        data["generation"] = item["generation"].clone();
        data["kind"] = json!(kind);
        data["base"] = json!(base);
        data["pairRevision"] = item["pairRevision"].clone();
        data
    }
    async fn item(&self, b: &Value) -> Value {
        get(
            &self.app,
            &format!("/v1/items/{}", b["id"].as_str().unwrap()),
            &self.token,
            200,
        )
        .await
    }
    async fn send(&self, op: &Value, status: u16) -> Value {
        call(
            &self.app,
            "POST",
            "/v1/change",
            &self.token,
            op.clone(),
            status,
        )
        .await
    }
    async fn join(&mut self) {
        let op = Self::op(
            &self.e,
            "join",
            0,
            json!({"other":self.a["id"],"otherBase":0}),
        );
        self.send(&op, 200).await;
        self.e = self.item(&self.e).await;
        self.a = self.item(&self.a).await;
        assert_eq!(self.e["pair"], self.a["id"]);
    }
}
#[tokio::test]
async fn native_conditional_writes_are_durable_and_private() {
    let mut p = Pair::new().await;
    let stale = Pair::op(&p.e, "rating", 0, json!({"stars":1}));
    let mixed = Pair::op(&p.e, "follow", 0, json!({"mode":"apart"}));
    p.send(&mixed, 200).await;
    p.join().await;
    assert_eq!(p.a["follow"], "apart");
    p.send(&stale, 409).await;
    for stars in 1..=6 {
        let mut op = Pair::op(
            &p.e,
            "rating",
            stars - 1,
            json!({"stars":stars%6,"otherBase":stars-1}),
        );
        let receipt = p.send(&op, 200).await;
        assert_eq!(receipt["revision"], stars);
        assert_eq!(receipt, p.send(&op, 200).await);
        op["stars"] = json!(7);
        p.send(&op, 409).await;
        let a = p.item(&p.a).await;
        assert_eq!(a["rating"], stars % 6);
        assert_eq!(a["ratingRevision"], stars);
        assert_eq!(
            get(&p.app, "/v1/catalog", &p.reader, 200).await["items"][0]["rating"],
            0
        );
    }
    let mark = Pair::op(
        &p.e,
        "bookmark",
        0,
        json!({"label":"Here","spine":1,"paragraph":3,"anchor":{"word":17}}),
    );
    let r = p.send(&mark, 200).await;
    assert_eq!(r["bookmark"], mark["id"]);
    let e = p.item(&p.e).await;
    assert_eq!(e["bookmarks"][0]["anchor"]["word"], 17);
    assert_eq!(e["place"]["revision"], 0);
    p.send(
        &Pair::op(&p.e, "unbookmark", 1, json!({"bookmark":r["bookmark"]})),
        200,
    )
    .await;
    assert_eq!(p.item(&p.e).await["bookmarks"], json!([]));
    let edit = Pair::op(
        &p.e,
        "metadata",
        0,
        json!({"title":"New title","series":"Story","number":"2","genres":["Mystery"]}),
    );
    call(&p.app, "POST", "/v1/change", &p.reader, edit.clone(), 403).await;
    p.send(&edit, 200).await;
    assert_eq!(p.item(&p.e).await["title"], "New title");
    let key = storage::id();
    for (index, action) in ["create", "add", "rename", "remove", "delete"]
        .iter()
        .enumerate()
    {
        let op = json!({"id":storage::id(),"item":key,"kind":"collection","base":index,"action":action,"name":format!("Shelf {index}"),"member":p.e["id"]});
        assert_eq!(p.send(&op, 200).await["revision"], index + 1);
    }
}
#[tokio::test]
async fn native_jobs_reject_stale_controls_and_duplicate_starts() {
    let mut p = Pair::new().await;
    p.join().await;
    let start = Pair::op(&p.a, "analysis", 0, json!({"action":"start"}));
    let job = call(&p.app, "POST", "/v1/change", &p.reader, start.clone(), 200).await;
    assert_eq!(p.item(&p.e).await["analysis"]["state"], "requested");
    let approve = Pair::op(
        &p.a,
        "analysis",
        1,
        json!({"action":"approve","job":job["job"]}),
    );
    call(
        &p.app,
        "POST",
        "/v1/change",
        &p.reader,
        approve.clone(),
        403,
    )
    .await;
    p.send(&approve, 200).await;
    p.send(&start, 409).await;
    p.store
        .connect()
        .unwrap()
        .execute("UPDATE work SET progress=19", [])
        .unwrap();
    let pause = Pair::op(
        &p.a,
        "analysis",
        2,
        json!({"action":"pause","job":job["job"]}),
    );
    p.send(&pause, 200).await;
    let cancel = Pair::op(
        &p.e,
        "analysis",
        3,
        json!({"action":"cancel","job":job["job"]}),
    );
    p.send(&cancel, 200).await;
    let retry = Pair::op(
        &p.a,
        "analysis",
        4,
        json!({"action":"again","job":job["job"]}),
    );
    let next = p.send(&retry, 200).await;
    assert_ne!(next["job"], job["job"]);
    assert_eq!(p.send(&retry, 200).await, next);
    let wrong = Pair::op(
        &p.a,
        "analysis",
        5,
        json!({"action":"cancel","job":job["job"]}),
    );
    p.send(&wrong, 409).await;
    let mut stale = Pair::op(
        &p.e,
        "separate",
        1,
        json!({"other":p.a["id"],"otherBase":1,"otherGeneration":"changed"}),
    );
    p.send(&stale, 409).await;
    stale["otherGeneration"] = p.a["generation"].clone();
    p.send(&stale, 200).await;
    assert_eq!(p.item(&p.a).await["pair"], Value::Null);
}
impl Pair {
    async fn mapped(&mut self) {
        self.join().await;
        let c = self.store.connect().unwrap();
        let e = self.e["id"].as_str().unwrap();
        let a = self.a["id"].as_str().unwrap();
        c.execute("INSERT INTO work(id,owner,item,ebook,kind,state,bitrate,channels,updated) SELECT 'map-one',id,?,?,'align','ready',0,0,42 FROM users WHERE username='manager'",[a,e]).unwrap();
        // A job from before mobile offsets existed must not be advertised.
        assert!(self.item(&self.e).await["mapId"].is_null());
        let spine = json!([{"words":100,"sha256":"example"}]);
        c.execute(
            "INSERT INTO native_maps VALUES('map-one',?,?,?,1)",
            rusqlite::params![
                self.e["generation"].as_str(),
                self.a["generation"].as_str(),
                spine.to_string()
            ],
        )
        .unwrap();
        c.execute_batch("INSERT INTO native_cues VALUES('map-one',1000,1,0,1),('map-one',2000,2,0,2),('map-one',3000,3,0,3),('map-one',55000,66,0,5),('map-one',65000,80,0,7);").unwrap();
        self.e = self.item(&self.e).await;
        self.a = self.item(&self.a).await;
    }
}
#[tokio::test]
async fn native_map_tracks_access_gaps_and_pair_versions() {
    let mut p = Pair::new().await;
    p.mapped().await;
    assert_eq!(p.a["mapId"], "map-one");
    let url = "/v1/maps/map-one";
    let doc = get(&p.app, url, &p.token, 200).await;
    assert_eq!(doc["version"], 1);
    assert_eq!(doc["ebookGeneration"], p.e["generation"]);
    assert_eq!(doc["tracks"][0]["sha256"], p.a["tracks"][0]["sha256"]);
    assert_eq!(doc["anchors"][2], json!([3000, 3, 0, 3]));
    assert_eq!(doc["gaps"][1], json!([3001, 55000]));
    let c = p.store.connect().unwrap();
    c.execute("UPDATE users SET download=0 WHERE username='reader'", [])
        .unwrap();
    get(&p.app, url, &p.reader, 403).await;
    c.execute("UPDATE native_cues SET word=70 WHERE ms=2000", [])
        .unwrap();
    get(&p.app, url, &p.token, 409).await;
    c.execute("DELETE FROM pairs", []).unwrap();
    get(&p.app, url, &p.token, 404).await;
    c.execute(
        "INSERT INTO pairs VALUES(?,?,1)",
        [p.e["id"].as_str(), p.a["id"].as_str()],
    )
    .unwrap();
    get(&p.app, url, &p.token, 409).await;
}
