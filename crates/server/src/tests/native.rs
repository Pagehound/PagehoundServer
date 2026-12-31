use super::*;

mod art_meta;
mod conversions;
mod expiry;
mod library;
mod manage;
mod management;
mod private_libraries;
mod progress;
mod tools;
mod waveforms;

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
    get(&app, "/v1/appearance", t, 401).await;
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
        json!({"label":"Here","spine":0,"paragraph":3,"anchor":{"word":17}}),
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
async fn native_analysis_exposes_safe_causes_and_the_resumable_checkpoint() {
    let mut p = Pair::new().await;
    p.mapped().await;
    let start = Pair::op(
        &p.a,
        "analysis",
        p.a["analysis"]["revision"].as_i64().unwrap(),
        json!({"action":"again","job":"map-one"}),
    );
    let next = p.send(&start, 200).await;
    let id = next["job"].as_str().unwrap();
    let c = p.store.connect().unwrap();
    let status = |state: &str, note: &str| {
        c.execute(
            "UPDATE work SET state=?,note=? WHERE id=?",
            [state, note, id],
        )
        .unwrap();
    };
    status(
        "queued",
        "Waiting for NVIDIA memory. Analysis will start automatically when 3 GiB is free.",
    );
    let queued = p.item(&p.a).await;
    assert_eq!(queued["analysis"]["cause"], "gpu_memory");
    assert_eq!(queued["analysis"]["state"], "queued");
    status("running", "");
    c.execute("UPDATE work SET progress=19,cursor=1 WHERE id=?", [id])
        .unwrap();
    let before = get(&p.app, "/v1/catalog", &p.token, 200).await;
    let snapshot = before["snapshot"].as_str().unwrap();
    let rev = &before["items"][0]["analysis"]["revision"];
    // A completed window may advance the cursor within the same percent.
    c.execute("UPDATE work SET cursor=2 WHERE id=?", [id])
        .unwrap();
    let delta = get(
        &p.app,
        &format!("/v1/changes?since={snapshot}"),
        &p.token,
        200,
    )
    .await;
    let changes = delta["items"].as_array().unwrap();
    assert_eq!(changes.len(), 2);
    let checkpoint = json!({"cursor":2, "progress":19});
    for item in changes {
        assert_eq!(&item["analysis"]["revision"], rev);
        assert_eq!(item["analysis"]["checkpoint"], checkpoint);
        assert_eq!(item["analysis"].get("cause"), Some(&Value::Null));
    }
    for (note, cause) in [
        (
            "Speech model unavailable. Check the analysis settings and model file.",
            "model_start",
        ),
        (
            "NVIDIA could not start. Check GPU access and available memory, then retry.",
            "gpu_start",
        ),
        ("Not enough storage. Free some space and retry.", "storage"),
        ("private diagnostic /private/model.bin", "processing"),
        (
            "Speech recognition stopped. Retry to continue from the last saved passage.",
            "inference",
        ),
    ] {
        status("failed", note);
        let item = p.item(&p.e).await;
        let job = &item["analysis"];
        assert_eq!(item["mapId"], "map-one");
        assert_eq!(job["cause"], cause);
        assert_eq!(job["state"], "failed");
        assert_eq!(job["progress"], 19);
        assert_eq!(job["checkpoint"], checkpoint);
        assert!(!job.to_string().contains("private"));
    }
    p.app = http::router(p.store.clone()).unwrap();
    let failed = p.item(&p.a).await;
    let retry = Pair::op(
        &p.a,
        "analysis",
        failed["analysis"]["revision"].as_i64().unwrap(),
        json!({"action":"retry", "job":id}),
    );
    assert_eq!(p.send(&retry, 200).await["job"], id);
    let resumed = p.item(&p.a).await;
    assert_eq!(resumed["analysis"]["state"], "queued");
    assert_eq!(resumed["analysis"]["checkpoint"], checkpoint);
    assert_eq!(resumed["analysis"]["cause"], Value::Null);
    status("mismatch", "");
    let mismatch = p.item(&p.e).await;
    assert_eq!(mismatch["analysis"]["cause"], "mismatch");
    assert_eq!(mismatch["analysis"]["state"], "failed");
    assert_eq!(mismatch["mapId"], "map-one");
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
    c.execute(
        "UPDATE native_maps SET spine=json_insert(spine,'$[#]',json_object('words',0))",
        [],
    )
    .unwrap();
    get(&p.app, url, &p.token, 409).await;
    c.execute("UPDATE native_maps SET spine=json_remove(spine,'$[1]')", [])
        .unwrap();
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
impl Pair {
    async fn mode(&mut self, mode: &str) {
        let req = Self::op(
            &self.e,
            "follow",
            self.e["followRevision"].as_i64().unwrap(),
            json!({"mode":mode}),
        );
        self.send(&req, 200).await;
        self.refresh().await;
    }
    async fn refresh(&mut self) {
        self.e = self.item(&self.e).await;
        self.a = self.item(&self.a).await;
    }
    fn movement(&self, audio: bool, mut data: Value) -> Value {
        let (item, m) = if audio {
            (&self.a, &self.e)
        } else {
            (&self.e, &self.a)
        };
        data["otherBase"] = m["place"]["revision"].clone();
        data["mapId"] = item["mapId"].clone();
        data["followRevision"] = item["followRevision"].clone();
        Self::op(
            item,
            "place",
            item["place"]["revision"].as_i64().unwrap(),
            data,
        )
    }
    async fn player(&self) -> String {
        let id = play(&self.app, self.a["id"].as_str().unwrap(), &self.token).await;
        format!("/api/session/{}/sync", id["id"].as_str().unwrap())
    }
    async fn sync(&self, path: &str, sec: f64, status: u16) {
        call(
            &self.app,
            "POST",
            path,
            &self.token,
            json!({"currentTime":sec}),
            status,
        )
        .await;
    }
}
impl Pair {
    fn restore(&self, audio: bool) -> Value {
        let (book, mate) = if audio {
            (&self.a, &self.e)
        } else {
            (&self.e, &self.a)
        };
        self.movement(
            audio,
            json!({"action":"restore","previousRevision":book["previous"]["place"]["revision"],
            "otherGeneration":mate["generation"]}),
        )
    }
    async fn mark_read(&self) {
        let profile = get(&self.app, "/v1/me", &self.token, 200).await;
        let setting = json!({"kind":"finishPreference","id":storage::id(),"item":profile["userId"],"base":0,"markRead":true});
        self.send(&setting, 200).await;
    }
}

#[tokio::test]
async fn previous_direct_page_survives_following_prologue_to_the_end_and_a_restart() {
    let mut p = Pair::new().await;
    p.mapped().await;
    p.mode("together").await;
    p.mark_read().await;
    let page = p.movement(
        false,
        json!({"spine":0,"paragraph":1,"anchor":{"word":1,"quote":"first"}}),
    );
    let first = p.send(&page, 200).await;
    assert_eq!(first["otherPrevious"], Value::Null);
    let note = json!({"place":first["place"],"otherPlace":first["otherPlace"],"tied":true});
    let player = p.player().await;
    let end = p.a["tracks"][0]["seconds"].as_f64().unwrap();
    for sec in [2., 3., end, end] {
        p.sync(&player, sec, 200).await;
        p.refresh().await;
        assert_eq!(p.e["previous"], note);
        assert_eq!(p.e["place"]["finished"], sec == end);
    }
    for item in get(&p.app, "/v1/catalog", &p.reader, 200).await["items"]
        .as_array()
        .unwrap()
    {
        assert_eq!(item["previous"], Value::Null);
    }
    p.app = http::router(p.store.clone()).unwrap();
    p.refresh().await;
    assert_eq!(p.e["previous"], note);
    let undo = p.restore(false);
    for key in [
        "base",
        "otherBase",
        "pairRevision",
        "previousRevision",
        "followRevision",
        "otherGeneration",
        "generation",
    ] {
        let mut stale = undo.clone();
        stale[key] = json!(999);
        p.send(&stale, 409).await;
    }
    let count = || {
        p.store
            .connect()
            .unwrap()
            .query_row("SELECT count(*) FROM events", [], |r| r.get::<_, i64>(0))
            .unwrap()
    };
    let events = count();
    let ack = p.send(&undo, 200).await;
    assert_eq!(p.send(&undo, 200).await, ack);
    assert_eq!(count(), events);
    assert_eq!(ack["place"]["anchor"], first["place"]["anchor"]);
    assert_eq!(ack["place"]["finished"], false);
    assert_eq!(ack["otherPlace"]["seconds"], 1.);
    assert_eq!(ack["otherPlace"]["finished"], false);
    assert_eq!(ack["previous"], Value::Null);
    assert_eq!(ack["otherPrevious"]["place"]["finished"], true);
    assert_eq!(ack["tied"], true);
    p.refresh().await;
    assert_eq!(p.e["previous"], Value::Null);
    assert_eq!(p.a["previous"], ack["otherPrevious"]);
    let mut stale = p.restore(false);
    stale["previousRevision"] = undo["previousRevision"].clone();
    p.send(&stale, 409).await;
}

#[tokio::test]
async fn native_follows_keep_the_first_direct_audio_and_offer_no_tie_when_apart() {
    let mut p = Pair::new().await;
    p.mapped().await;
    p.mode("together").await;
    let first = p.send(&p.movement(true, json!({"seconds":1.})), 200).await;
    p.refresh().await;
    for word in [2, 3] {
        let page = p.movement(
            false,
            json!({"spine":0,"paragraph":word,"anchor":{"word":word}}),
        );
        let receipt = p.send(&page, 200).await;
        assert_eq!(receipt["otherPrevious"]["place"], first["place"]);
        assert_eq!(receipt["otherPrevious"]["otherPlace"], first["otherPlace"]);
        p.refresh().await;
        assert_eq!(p.a["previous"], receipt["otherPrevious"]);
    }
    p.mode("apart").await;
    assert_eq!(p.a["previous"]["tied"], false);
    let restore = p.restore(true);
    let ack = p.send(&restore, 200).await;
    assert_eq!(ack["place"]["seconds"], 1.);
    assert_eq!(ack["otherPlace"]["anchor"]["word"], 1);
    assert_eq!(ack["otherPrevious"]["place"]["anchor"]["word"], 3);
    assert_eq!(ack["tied"], false);
    p.refresh().await;
    // Her own page turn supersedes the note. A stale restore cannot replace it.
    let stale = p.restore(false);
    let direct = p.movement(false, json!({"spine":0,"paragraph":2,"anchor":{"word":2}}));
    assert_eq!(p.send(&direct, 200).await["previous"], Value::Null);
    p.send(&stale, 409).await;
    assert_eq!(p.item(&p.e).await["previous"], Value::Null);
}

#[tokio::test]
async fn web_turns_keep_audio_recovery_but_a_hold_or_new_map_invalidates_a_stale_restore() {
    let mut p = Pair::new().await;
    p.mapped().await;
    p.mode("together").await;
    let first = p.send(&p.movement(true, json!({"seconds":1.})), 200).await;
    let old = p.player().await;
    let cookie = p.open_browser().await;
    let html = p.browser("/", &cookie, "", 200).await.1;
    let csrf = html
        .split("data-csrf=\"")
        .nth(1)
        .unwrap()
        .split('"')
        .next()
        .unwrap();
    for base in 1..=2 {
        let form = format!(
            "csrf={csrf}&item={}&base={base}&spine=1&paragraph={}",
            p.e["id"].as_str().unwrap(),
            base + 1
        );
        p.browser("/web/position", &cookie, &form, 200).await;
        p.refresh().await;
        assert_eq!(p.a["previous"]["place"], first["place"]);
        assert_eq!(p.a["previous"]["tied"], true);
    }
    let restore = p.restore(true);
    p.sync(&old, 4., 409).await;
    p.refresh().await;
    assert_eq!(p.a["previous"], Value::Null);
    p.send(&restore, 409).await;
    let held = &p.a["held"][0];
    let keep = Pair::op(
        &p.a,
        "resolve",
        p.a["place"]["revision"].as_i64().unwrap(),
        json!({"held":held["id"],"heldRevision":held["revision"],"choice":"keep"}),
    );
    p.send(&keep, 200).await;
    p.store.connect().unwrap().execute_batch("
        INSERT INTO work(id,owner,item,ebook,kind,state,bitrate,channels,updated)
            SELECT 'replacement',owner,item,ebook,kind,state,bitrate,channels,updated+1 FROM work WHERE id='map-one';
        INSERT INTO native_maps SELECT 'replacement',ebook_generation,audio_generation,spine,pair FROM native_maps;
        INSERT INTO native_cues SELECT 'replacement',ms,word,spine,para FROM native_cues;").unwrap();
    p.send(&restore, 409).await;
    p.refresh().await;
    assert_eq!(p.a["mapId"], "replacement");
    assert_eq!(p.a["previous"]["tied"], false);
    let ack = p.send(&p.restore(true), 200).await;
    assert_eq!(ack["tied"], false);
    assert_eq!(ack["place"]["seconds"], 1.);
    assert_eq!(ack["otherPlace"]["anchor"]["word"], 1);
    assert_eq!(ack["otherPrevious"]["place"]["paragraph"], 3);
    p.store
        .connect()
        .unwrap()
        .execute("DELETE FROM pairs", [])
        .unwrap();
    assert_eq!(p.item(&p.e).await["previous"], Value::Null);
}

#[tokio::test]
async fn natural_completion_of_an_untouched_ebook_can_be_taken_back() {
    let mut p = Pair::new().await;
    p.mapped().await;
    p.mark_read().await;
    let player = p.player().await;
    let end = p.a["tracks"][0]["seconds"].as_f64().unwrap();
    p.sync(&player, end, 200).await;
    p.refresh().await;
    assert_eq!(p.e["place"]["finished"], true);
    assert_eq!(p.e["previous"]["place"]["revision"], 0);
    let restore = p.restore(false);
    let ack = p.send(&restore, 200).await;
    assert_eq!(ack["place"]["finished"], false);
    assert_eq!(ack["place"]["paragraph"], 0);
    assert_eq!(ack["tied"], false);
    p.sync(&player, end, 200).await;
    assert_eq!(p.item(&p.e).await["place"]["finished"], false);
}

#[tokio::test]
async fn native_prologue_follows_one_verified_move_and_preserves_independent_places() {
    let mut p = Pair::new().await;
    p.mapped().await;
    p.mode("together").await;
    let page = p.movement(
        false,
        json!({"spine":0,"paragraph":1,"anchor":{"word":1,"version":1}}),
    );
    let ack = p.send(&page, 200).await;
    assert_eq!(ack["otherPlace"]["seconds"], 1.);
    assert_eq!(p.send(&page, 200).await, ack);
    let live = p.player().await;
    p.sync(&live, 2., 200).await;
    p.refresh().await;
    assert_eq!(p.e["place"]["anchor"]["word"], 2);
    let page = p.movement(false, json!({"spine":0,"paragraph":3,"anchor":{"word":3}}));
    p.send(&page, 200).await;
    p.sync(&live, 1.5, 409).await;
    p.refresh().await;
    assert_eq!(p.a["place"]["seconds"], 3.);
    assert_eq!(p.a["held"].as_array().unwrap().len(), 1);
    let candidate = p.a["held"][0].clone();
    let stale = Pair::op(
        &p.a,
        "resolve",
        1,
        json!({"held":candidate["id"],"heldRevision":candidate["revision"],"choice":"accept"}),
    );
    p.send(&stale, 409).await;
    let resolve = Pair::op(
        &p.a,
        "resolve",
        3,
        json!({"held":candidate["id"],"heldRevision":candidate["revision"],"choice":"accept"}),
    );
    let receipt = p.send(&resolve, 200).await;
    assert_eq!(receipt, p.send(&resolve, 200).await);
    p.sync(&live, 1.5, 409).await;
    p.refresh().await;
    assert_eq!(p.a["held"], json!([]));
    assert_eq!(p.a["place"]["seconds"], 1.5);
    assert_eq!(p.e["place"]["anchor"]["word"], 3);
    let newer = p.player().await;
    p.sync(&newer, 2., 200).await;
    assert_eq!(p.item(&p.e).await["place"]["anchor"]["word"], 3);
}
#[tokio::test]
async fn native_map_turnover_allows_only_the_direct_observation_without_a_map() {
    let mut p = Pair::new().await;
    p.mapped().await;
    p.mode("together").await;
    let mut observation = p.movement(true, json!({"seconds":1.}));
    observation["mapId"] = json!("retired");
    p.send(&observation, 409).await;
    observation["mapId"] = json!("");
    observation["consent"] = json!(true);
    p.send(&observation, 409).await;
    observation["consent"] = json!(false);
    let ack = p.send(&observation, 200).await;
    assert_eq!(ack["place"]["seconds"], 1.);
    assert_eq!(ack["tied"], false);
    assert!(ack.get("otherPlace").is_none());
    p.refresh().await;
    assert_eq!(p.e["place"]["revision"], 0);
    let verified = p.movement(true, json!({"seconds":2.}));
    assert_eq!(
        p.send(&verified, 200).await["otherPlace"]["anchor"]["word"],
        2
    );
}

#[tokio::test]
async fn native_gaps_consent_boundary_marks_and_undo() {
    let mut p = Pair::new().await;
    p.mapped().await;
    let direct = p.movement(true, json!({"seconds":1.}));
    p.send(&direct, 200).await;
    p.refresh().await;
    assert_eq!(p.e["place"]["revision"], 0);
    let gap = p.movement(true, json!({"seconds":21.0,"consent":true}));
    assert_eq!(p.send(&gap, 200).await["tied"], false);
    p.refresh().await;
    assert_eq!(p.e["place"]["revision"], 0);
    let spoken = p.movement(true, json!({"seconds":2.,"consent":true}));
    let receipt = p.send(&spoken, 200).await;
    assert_eq!(receipt["otherPlace"]["anchor"]["word"], 2);
    p.refresh().await;
    let stale = p.movement(true, json!({"seconds":3.,"consent":true}));
    p.mode("together").await;
    p.send(&stale, 409).await;
    let near_end = p.movement(false, json!({"spine":0,"paragraph":7,"anchor":{"word":80}}));
    p.send(&near_end, 200).await;
    p.refresh().await;
    assert_eq!(p.a["place"]["seconds"], 2.);
    let mark = p.movement(
        false,
        json!({"spine":0,"paragraph":7,"finished":true,"action":"finish"}),
    );
    p.send(&mark, 200).await;
    p.refresh().await;
    assert_eq!(p.a["place"]["finished"], true);
    let undo = p.movement(
        false,
        json!({"spine":0,"paragraph":7,"anchor":{"word":80},"finished":false,"action":"undo"}),
    );
    p.send(&undo, 200).await;
    p.refresh().await;
    assert_eq!(p.a["place"]["finished"], false);
    assert_eq!(p.a["place"]["seconds"], 2.);
    let reset = p.movement(true, json!({"seconds":0.0,"action":"reset"}));
    p.send(&reset, 200).await;
    assert_eq!(p.item(&p.e).await["place"]["anchor"]["reset"], true);
}
#[tokio::test]
async fn native_import_hold_is_restartable_and_never_logs_playback() {
    let mut p = Pair::new().await;
    p.mapped().await;
    p.mode("together").await;
    let first = Pair::op(&p.a, "import", 0, json!({"seconds":2.0,"hold":true}));
    let saved = p.send(&first, 200).await;
    p.app = http::router(p.store.clone()).unwrap();
    assert_eq!(p.send(&first, 200).await, saved);
    p.refresh().await;
    assert_eq!(p.e["migrationHeld"], true);
    assert_eq!(p.e["place"]["revision"], 0);
    let mut second = Pair::op(
        &p.e,
        "import",
        0,
        json!({"spine":0,"paragraph":3,"anchor":{"word":3},"hold":false,"holdId":first["id"]}),
    );
    second["pairRevision"] = json!(7);
    p.send(&second, 409).await;
    assert_eq!(p.item(&p.a).await["migrationHeld"], true);
    second["pairRevision"] = p.e["pairRevision"].clone();
    p.send(&second, 200).await;
    p.refresh().await;
    assert_eq!(p.e["migrationHeld"], false);
    assert_eq!(p.a["place"]["seconds"], 2.);
    assert_eq!(p.e["place"]["anchor"]["word"], 3);
    assert_eq!(
        p.store
            .connect()
            .unwrap()
            .query_row("SELECT count(*) FROM events", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        0
    );
}
#[tokio::test]
async fn native_listener_finish_respects_account_and_independent_page() {
    let mut p = Pair::new().await;
    p.mapped().await;
    let live = p.player().await;
    let end = p.a["tracks"][0]["seconds"].as_f64().unwrap();
    p.sync(&live, end, 200).await;
    p.refresh().await;
    assert_eq!(p.a["place"]["finished"], true);
    assert_eq!(p.e["place"]["finished"], false);
    p.mark_read().await;
    p.sync(&live, 1., 200).await;
    p.sync(&p.player().await, end, 200).await;
    p.refresh().await;
    assert_eq!(p.e["place"]["finished"], true);
    let independent = p.movement(false, json!({"spine":0,"paragraph":3,"anchor":{"word":3}}));
    p.send(&independent, 200).await;
    p.sync(&p.player().await, 2., 200).await;
    p.sync(&p.player().await, end, 200).await;
    assert_eq!(p.item(&p.e).await["place"]["finished"], false);
}

#[tokio::test]
async fn interrupted_import_needs_current_revisions_to_replace_or_release() {
    let mut p = Pair::new().await;
    p.mapped().await;
    p.mode("together").await;
    let first = Pair::op(
        &p.e,
        "import",
        0,
        json!({"spine":0,"paragraph":1,"anchor":{"word":1},"hold":true}),
    );
    p.send(&first, 200).await;
    p.sync(&p.player().await, 2., 200).await;
    p.refresh().await;
    assert_eq!(p.e["place"]["anchor"]["word"], 1);
    let second = Pair::op(
        &p.a,
        "import",
        0,
        json!({"seconds":3.,"hold":false,"holdId":first["id"]}),
    );
    p.send(&second, 409).await;
    assert_eq!(p.item(&p.e).await["migrationHeld"], true);
    let mut release = Pair::op(
        &p.a,
        "import",
        1,
        json!({"action":"release","holdId":first["id"],"otherBase":0,"otherGeneration":p.e["generation"]}),
    );
    p.send(&release, 409).await;
    release["otherBase"] = json!(1);
    assert_eq!(p.send(&release, 200).await["place"]["seconds"], 2.);
    assert_eq!(p.item(&p.e).await["migrationHeld"], false);
    let mut replace = Pair::op(
        &p.a,
        "import",
        1,
        json!({"action":"replace","seconds":3.0,"otherBase":1,"otherGeneration":p.e["generation"]}),
    );
    p.send(&replace, 409).await;
    replace["confirmed"] = json!(true);
    assert_eq!(p.send(&replace, 200).await["place"]["seconds"], 3.);
    assert_eq!(p.item(&p.e).await["place"]["anchor"]["word"], 1);
}

#[tokio::test]
async fn charset_recovery_retries_old_missing_profiles_once() {
    use http::web::native::{init, profiles::index_next};
    use std::io::Write;
    let (_dir, store, root) = setup();
    for (title, body) in [("Recover", "<p>Spoken text</p>"), ("Broken", "<p>")] {
        let mut epub =
            zip::ZipWriter::new(File::create(root.join(format!("{title}.epub"))).unwrap());
        for (name, data) in [
            (
                "META-INF/container.xml",
                r#"<container><rootfiles><rootfile full-path="book.opf"/></rootfiles></container>"#
                    .to_string(),
            ),
            (
                "book.opf",
                format!(
                    r#"<package><metadata><title>{title}</title></metadata><manifest><item id="one" href="one.xhtml" media-type="application/xhtml+xml"/></manifest><spine><itemref idref="one"/></spine></package>"#
                ),
            ),
            (
                "one.xhtml",
                format!(r#"<html><head><meta charset="UTF-8"></head><body>{body}</body></html>"#),
            ),
        ] {
            epub.start_file(name, zip::write::SimpleFileOptions::default())
                .unwrap();
            epub.write_all(data.as_bytes()).unwrap();
        }
        epub.finish().unwrap();
    }
    store.scan(false).unwrap();
    let mut c = store.connect().unwrap();
    let _app = http::router(store.clone()).unwrap();
    c.execute_batch(
        "ALTER TABLE native_profile_retry RENAME TO native_charset_retry;
        INSERT INTO native_text SELECT id,digest,'[0]',NULL,'Existing' FROM items WHERE kind='epub';
        INSERT INTO native_charset_retry SELECT id FROM items WHERE title='Recover';",
    )
    .unwrap();
    c.execute("UPDATE items SET active=2 WHERE title='Recover'", [])
        .unwrap();
    init(&mut c).unwrap();
    assert!(index_next(&c).unwrap());
    init(&mut c).unwrap();
    assert!(!index_next(&c).unwrap());
    c.execute("UPDATE items SET active=1 WHERE title='Recover'", [])
        .unwrap();
    assert!(index_next(&c).unwrap());
    assert!(!index_next(&c).unwrap());
    init(&mut c).unwrap();
    assert!(!index_next(&c).unwrap());
    let count: i64 = c
        .query_row(
            "SELECT count(*) FROM native_text JOIN items ON id=item
        WHERE (title='Recover' AND profile IS NOT NULL)
        OR (title='Broken' AND profile IS NULL AND description='Existing')",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(count, 2);
}

#[tokio::test]
async fn mobile_spine_and_web_bookmarks_survive_non_linear_front_matter() {
    let mut p = Pair::new().await;
    let c = p.store.connect().unwrap();
    // Simulate a managed copy whose scanner digest is namespaced.
    c.execute(
        "UPDATE items SET digest='copy:'||digest WHERE kind='epub'",
        [],
    )
    .unwrap();
    assert!(http::web::native::profiles::index_next(&c).unwrap());
    assert!(!http::web::native::profiles::index_next(&c).unwrap());
    p.refresh().await;
    let profile = &p.e["textProfile"];
    assert_eq!(profile["version"], 1);
    assert_eq!(profile["spine"].as_array().unwrap().len(), 1);
    let words = pagehound_trial::text::words_for_index(
        include_str!("../../../analysis/fixtures/meadow.txt"),
        true,
    );
    assert_eq!(profile["spine"][0]["words"], words.len());
    let mark = Pair::op(
        &p.e,
        "bookmark",
        0,
        json!({"label":"Opening","spine":0,"paragraph":1}),
    );
    p.send(&mark, 200).await;
    let page = p.movement(false, json!({"spine":0,"paragraph":1,"anchor":{"word":2}}));
    p.send(&page, 200).await;
    assert_eq!(
        c.query_row("SELECT spine FROM marks", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        1
    );
    assert_eq!(
        c.query_row("SELECT spine FROM reading", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        1
    );
    p.refresh().await;
    assert_eq!(p.e["place"]["spine"], 0);
    assert_eq!(p.e["bookmarks"][0]["spine"], 0);
    c.execute("UPDATE reading SET spine=0,revision=revision+1", [])
        .unwrap();
    p.refresh().await;
    assert!(p.e["place"]["spine"].is_null());
    assert!(p.e["place"]["anchor"].is_null());
}

#[tokio::test]
async fn discarded_import_can_be_abandoned_from_fresh_catalog_only_by_its_owner() {
    let mut p = Pair::new().await;
    p.mapped().await;
    let first = Pair::op(&p.a, "import", 0, json!({"seconds":2.,"hold":true}));
    let identity = json!({"id":first["id"],"first":p.a["id"]});
    assert_eq!(p.send(&first, 200).await["migrationHold"], identity);
    // The originating installation has discarded its account and queue.
    p.token = sign_in(&p.app, "manager").await["accessToken"]
        .as_str()
        .unwrap()
        .to_owned();
    let catalog = get(&p.app, "/v1/catalog", &p.token, 200).await;
    for item in catalog["items"].as_array().unwrap() {
        assert_eq!(item["migrationHold"], identity);
    }
    for item in get(&p.app, "/v1/catalog", &p.reader, 200).await["items"]
        .as_array()
        .unwrap()
    {
        assert!(item["migrationHold"].is_null());
    }
    let mut release = Pair::op(
        &p.a,
        "import",
        0,
        json!({"action":"release","holdId":identity["id"],
        "otherGeneration":p.e["generation"],"otherBase":0}),
    );
    call(
        &p.app,
        "POST",
        "/v1/change",
        &p.reader,
        release.clone(),
        409,
    )
    .await;
    release["base"] = json!(1);
    release["holdId"] = json!(storage::id());
    p.send(&release, 409).await;
    release["holdId"] = identity["id"].clone();
    let ack = p.send(&release, 200).await;
    assert_eq!(p.send(&release, 200).await, ack);
    assert_eq!(ack["place"]["seconds"], 2.);
    let late = Pair::op(
        &p.e,
        "import",
        0,
        json!({"spine":0,"paragraph":1,"hold":false,"holdId":identity["id"]}),
    );
    p.send(&late, 409).await;
    p.refresh().await;
    assert_eq!(p.a["migrationHeld"], false);
    assert_eq!(p.e["migrationHeld"], false);
    assert_eq!(p.e["place"]["revision"], 0);
    assert_eq!(p.a["place"]["revision"], 1);
}

#[tokio::test]
async fn held_rewind_changes_delta_and_invalidates_only_stale_choices() {
    let mut p = Pair::new().await;
    p.mapped().await;
    let file = format!("/api/items/{}/file/1/download", p.a["id"].as_str().unwrap());
    let req = Request::builder()
        .uri(file)
        .header("authorization", format!("Bearer {}", p.token))
        .body(Body::empty())
        .unwrap();
    assert_eq!(p.app.clone().oneshot(req).await.unwrap().status(), 200);
    let at = storage::now();
    let post = async |n: i64, seconds: f64| {
        call(&p.app, "POST", "/api/session/local",&p.token,
          json!({"id":"phone","libraryItemId":p.a["id"],"startedAt":at,"updatedAt":at+n,"currentTime":seconds}),409).await;
    };
    p.send(&p.movement(true, json!({"seconds":2.})), 200).await;
    let delta = async |v: &Value| {
        let url = format!("/v1/changes?since={}", v["snapshot"].as_str().unwrap());
        let d = get(&p.app, &url, &p.token, 200).await;
        assert_eq!(d["items"].as_array().unwrap().len(), 2);
        let item = |id: &Value| {
            d["items"]
                .as_array()
                .unwrap()
                .iter()
                .find(|i| i["id"] == *id)
                .unwrap()
        };
        assert_eq!(item(&p.e["id"])["listeningHeld"], true);
        let audio = item(&p.a["id"]);
        assert_eq!(audio["place"]["seconds"], 2.);
        assert_eq!(audio["place"]["revision"], 1);
        assert_eq!(audio["held"].as_array().unwrap().len(), 1);
        let held = audio["held"][0].clone();
        (d, held)
    };
    let before = get(&p.app, "/v1/catalog", &p.token, 200).await;
    post(1, 40.).await;
    let (d, old) = delta(&before).await;
    assert_eq!(old["seconds"], 40.);
    post(3, 12.).await;
    post(2, 31.).await;
    post(1, 40.).await;
    let (_, new) = delta(&d).await;
    assert_eq!(new["id"], old["id"]);
    assert_eq!(new["seconds"], 12.);
    assert_eq!(new["revision"], 2);
    let choice = |c: &Value| {
        Pair::op(
            &p.a,
            "resolve",
            1,
            json!({"held":c["id"],"heldRevision":c["revision"],"choice":"accept"}),
        )
    };
    p.send(&choice(&old), 409).await;
    assert_eq!(p.send(&choice(&new), 200).await["place"]["seconds"], 12.);
    post(3, 12.).await;
    post(4, 18.).await;
    let audio = p.item(&p.a).await;
    assert_eq!(audio["held"], json!([]));
    assert_eq!(audio["place"]["seconds"], 12.);
}

#[tokio::test]
async fn held_live_sessions_follow_order_and_ignore_replays() {
    let mut p = Pair::new().await;
    p.mapped().await;
    let live = p.player().await;
    p.send(&p.movement(true, json!({"seconds":2.})), 200).await;
    for (time, sec) in [(1, 40.), (3, 12.), (2, 19.), (3, 12.), (1, 40.)] {
        call(
            &p.app,
            "POST",
            &live,
            &p.token,
            json!({"currentTime":sec,"updatedAt":time}),
            409,
        )
        .await;
    }
    let legacy = p.player().await;
    p.refresh().await;
    p.send(&p.movement(true, json!({"seconds":3.})), 200).await;
    for sec in [40., 12., 40.] {
        p.sync(&legacy, sec, 409).await;
    }
    let audio = p.item(&p.a).await;
    assert_eq!(audio["held"].as_array().unwrap().len(), 2);
    for i in audio["held"].as_array().unwrap() {
        assert_eq!(i["seconds"], 12.);
        assert_eq!(i["revision"], 2);
    }
}

#[tokio::test]
async fn explicit_choice_can_retie_unchanged_source_and_only_exact_ties_are_visible() {
    let mut p = Pair::new().await;
    p.mapped().await;
    p.mode("apart").await;
    p.send(&p.movement(true, json!({"seconds":1.})), 200).await;
    p.refresh().await;
    p.send(
        &p.movement(false, json!({"spine":0,"paragraph":2,"anchor":{"word":2}})),
        200,
    )
    .await;
    p.refresh().await;
    let choose = |p: &Pair| {
        p.movement(
            true,
            json!({"seconds":1.,"consent":true,"otherGeneration":p.e["generation"]}),
        )
    };
    p.send(&choose(&p), 409).await;
    p.mode("together").await;
    assert_eq!(p.e["tied"], false);
    assert_eq!(p.a["tied"], false);
    let receipt = p.send(&choose(&p), 200).await;
    assert_eq!(receipt["revision"], 1);
    assert_eq!(receipt["otherPlace"]["anchor"]["word"], 1);
    p.refresh().await;
    assert_eq!(p.e["tied"], true);
    assert_eq!(p.a["tied"], true);
    let c = p.store.connect().unwrap();
    for col in ["reading", "listening", "pair"] {
        c.execute(&format!("UPDATE native_tie SET {col}={col}-1"), [])
            .unwrap();
        assert_eq!(p.item(&p.a).await["tied"], false);
        c.execute(&format!("UPDATE native_tie SET {col}={col}+1"), [])
            .unwrap();
    }
    c.execute("UPDATE native_tie SET map='old'", []).unwrap();
    assert_eq!(p.item(&p.e).await["tied"], false);
    let before = get(&p.app, "/v1/catalog", &p.token, 200).await;
    // A confirmed choice can restore the tie without changing either place.
    let consent = choose(&p);
    let ack = p.send(&consent, 200).await;
    assert_eq!(ack["revision"], 1);
    assert!(ack.get("otherRevision").is_none());
    assert!(ack.get("otherPlace").is_none());
    assert_eq!(ack["tied"], true);
    assert_eq!(p.send(&consent, 200).await, ack);
    let d = get(
        &p.app,
        &format!("/v1/changes?since={}", before["snapshot"].as_str().unwrap()),
        &p.token,
        200,
    )
    .await;
    assert_eq!(d["items"].as_array().unwrap().len(), 2);
    assert!(
        d["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|i| i["tied"] == true)
    );
    let old = p.player().await;
    p.send(&p.movement(true, json!({"seconds":2.})), 200).await;
    assert_eq!(p.item(&p.e).await["tied"], true);
    p.sync(&old, 4., 409).await;
    assert_eq!(p.item(&p.e).await["tied"], false);
    p.refresh().await;
    let held = p.movement(true, json!({"seconds":2.}));
    assert_eq!(p.send(&held, 200).await["tied"], false);
}

impl Pair {
    async fn browser(&self, url: &str, cookie: &str, form: &str, code: u16) -> (String, String) {
        let mut req = Request::builder()
            .uri(url)
            .header("host", "localhost")
            .header("cookie", cookie);
        if !form.is_empty() {
            req = req
                .method("POST")
                .header("origin", "https://localhost")
                .header("content-type", "application/x-www-form-urlencoded");
        }
        let r = self
            .app
            .clone()
            .oneshot(req.body(Body::from(form.to_owned())).unwrap())
            .await
            .unwrap();
        assert_eq!(r.status(), code);
        let token = r
            .headers()
            .get("set-cookie")
            .map(|h| h.to_str().unwrap().split(';').next().unwrap().to_owned())
            .unwrap_or_default();
        let body = to_bytes(r.into_body(), 2_000_000).await.unwrap();
        (token, String::from_utf8(body.to_vec()).unwrap())
    }
    async fn open_browser(&self) -> String {
        self.open_browser_as("manager").await
    }
    async fn open_browser_as(&self, name: &str) -> String {
        let (cookie, html) = self.browser("/", "", "", 200).await;
        let csrf = html
            .split("name=\"csrf\" value=\"")
            .nth(1)
            .unwrap()
            .split('"')
            .next()
            .unwrap();
        self.browser(
            "/web/sign-in",
            &cookie,
            &format!("csrf={csrf}&username={name}&password={PASSWORD}"),
            303,
        )
        .await
        .0
    }
}

#[tokio::test]
async fn personal_settings_are_separate_from_server_tools_and_admin() {
    let p = Pair::new().await;
    let cookie = p.open_browser().await;
    let account = async || p.browser("/settings", &cookie, "", 200).await.1;
    let personal = |page: &str| {
        let (header, main) = page.split_once("</header>").unwrap();
        assert!(main.contains("Reading and listening"));
        assert!(main.contains("Appearance"));
        assert!(header.contains("id=\"theme-picker\""));
        let theme = header
            .split_once(r#"data-look="theme""#)
            .unwrap()
            .1
            .split_once("</a>")
            .unwrap()
            .0;
        assert!(theme.contains(r#"aria-label="Theme""#));
        let logout = main
            .split_once(r#"method="post" action="/web/sign-out""#)
            .unwrap()
            .1
            .split_once("</form>")
            .unwrap()
            .0;
        assert!(logout.contains(r#"name="csrf""#));
        assert!(logout.contains("Sign out</button>"));
        for action in [theme, logout] {
            assert!(action.contains(r#"<svg class="format""#));
            assert!(action.contains(r#"aria-hidden="true" stroke="currentColor""#));
        }
        for entry in [
            "href=\"/admin",
            "href=\"/server-tools",
            "href=\"/add-reader",
            "href=\"/epub",
        ] {
            assert!(!main.contains(entry));
        }
        assert!(!page.contains("href=\"/themes"));
        assert!(!page.contains("Install theme"));
    };
    let first = account().await;
    personal(&first);
    assert!(first.contains("href=\"/admin\""));
    let admin = p.browser("/admin?view=themes", &cookie, "", 200).await.1;
    assert!(admin.contains("href=\"/themes\""));
    assert!(
        p.browser("/themes", &cookie, "", 200)
            .await
            .1
            .contains("href=\"/admin?view=themes\"")
    );
    let c = p.store.connect().unwrap();
    let install = async |id: &str, destination: &str| {
        let csrf = first
            .split_once("data-csrf=\"")
            .unwrap()
            .1
            .split('"')
            .next()
            .unwrap();
        c.execute("INSERT INTO theme_preview SELECT id,?1,?1,'Test','#ffffff #000000 #000033','',9999999999999 FROM users WHERE username='manager'", [id]).unwrap();
        let request = Request::builder()
            .method("POST")
            .uri("/web/install")
            .header("host", "localhost")
            .header("origin", "https://localhost")
            .header("cookie", &cookie)
            .header("content-type", "application/x-www-form-urlencoded")
            .body(Body::from(format!("csrf={csrf}&nonce={id}")))
            .unwrap();
        let res = p.app.clone().oneshot(request).await.unwrap();
        assert_eq!(res.status(), 303);
        assert_eq!(res.headers()["location"], destination);
    };
    install("Green", "/admin?view=themes&notice=installed").await;
    c.execute_batch(
        "UPDATE users SET role='user' WHERE username='manager';
        INSERT INTO managers SELECT id FROM users WHERE username='manager';",
    )
    .unwrap();
    for entry in ["/themes", "/epub", "/add-reader", ""] {
        c.execute(
            "INSERT OR REPLACE INTO user_permissions(user,install,convert,invite)
            SELECT id,?1,?2,?3 FROM users WHERE username='manager'",
            rusqlite::params![entry == "/themes", entry == "/epub", entry == "/add-reader"],
        )
        .unwrap();
        if entry == "/themes" {
            install("Blue", "/server-tools?notice=installed").await;
        }
        let page = account().await;
        personal(&page);
        assert!(!page.contains("href=\"/admin\""));
        assert_eq!(page.contains("href=\"/server-tools\""), !entry.is_empty());
        p.browser("/admin", &cookie, "", 403).await;
        let tools = p
            .browser(
                "/server-tools",
                &cookie,
                "",
                if entry.is_empty() { 403 } else { 200 },
            )
            .await
            .1;
        for path in ["/themes", "/epub", "/add-reader"] {
            assert_eq!(tools.contains(&format!("href=\"{path}\"")), path == entry);
            p.browser(path, &cookie, "", if path == entry { 200 } else { 403 })
                .await;
        }
    }
}

#[tokio::test]
async fn series_cover_bursts_keep_every_visible_jacket() {
    let p = Pair::new().await;
    let cookie = p.open_browser().await;
    let c = p.store.connect().unwrap();
    // Twelve three-book stacks arrive together on a desktop library page.
    let mut jpeg = Vec::new();
    image::codecs::jpeg::JpegEncoder::new(&mut jpeg)
        .encode_image(&image::RgbImage::new(2, 2))
        .unwrap();
    for i in 0..36 {
        let id = format!("book-{i}");
        c.execute(
            "INSERT INTO items SELECT ?1,library,?1,1,0,title,author,kind,tracks FROM items WHERE id=?2",
            rusqlite::params![id, p.a["id"].as_str()],
        ).unwrap();
        let group = format!("series-{}", i / 3);
        let data = json!({"series":[{"id":group, "name":group, "sequence":i%3+1}]});
        c.execute(
            "INSERT INTO metadata VALUES(?,?,'{}',1,1,'test',?,NULL)",
            rusqlite::params![id, data.to_string(), jpeg],
        )
        .unwrap();
    }
    let html = p.browser("/series", &cookie, "", 200).await.1;
    let mut pending = tokio::task::JoinSet::new();
    for src in html.split("src=\"/web/cover/").skip(1) {
        let id = src.split('"').next().unwrap();
        let req = Request::get(format!("/web/cover/{id}"))
            .header("cookie", &cookie)
            .body(Body::empty())
            .unwrap();
        pending.spawn(p.app.clone().oneshot(req));
    }
    assert_eq!(pending.len(), 36);
    while let Some(result) = pending.join_next().await {
        let response = result.unwrap().unwrap();
        assert_eq!(response.status(), 200);
        assert_eq!(response.headers()["content-type"], "image/jpeg");
        assert_eq!(to_bytes(response.into_body(), 4096).await.unwrap(), jpeg);
    }
    p.browser("/web/cover/book-1", "", "", 401).await;
    p.browser("/web/cover/missing", &cookie, "", 404).await;
}

#[tokio::test]
async fn web_formats_count_books_and_keep_unpaired_editions_distinct() {
    let mut p = Pair::new().await;
    let cookie = p.open_browser().await;
    p.join().await;
    let c = p.store.connect().unwrap();
    // Different books. Only the originals are joined.
    c.execute_batch("INSERT INTO items SELECT 'extra-'||kind,library,'copy-'||digest,1,added,title||' II',author,kind,tracks FROM items;").unwrap();
    let visit = async |path: &str| p.browser(path, &cookie, "", 200).await.1;
    for (value, label, count, ebook, audio) in [
        ("", "All formats", 3, true, true),
        ("epub", "Ebooks", 2, true, false),
        ("audio", "Audiobooks", 2, false, true),
        ("both", "Both formats", 1, false, false),
        ("missing-audio", "Missing audiobook", 1, true, false),
        ("missing-ebook", "Missing ebook", 1, false, true),
    ] {
        let page = visit(&format!("/library?format={value}")).await;
        assert_eq!(page.matches(r#"class="tile""#).count(), count, "{value}");
        assert_eq!(page.contains("/book/extra-epub"), ebook);
        assert_eq!(page.contains("/book/extra-audio"), audio);
        assert!(page.contains(&format!(r#"value="{value}" selected>{label}</option>"#)));
        if !value.is_empty() {
            assert!(page.contains(&format!("<span>{label}</span>")));
        }
    }
    // A search matching just the ebook of the pair must not hide its mate.
    c.execute(
        "UPDATE items SET title='Solstice' WHERE id=?",
        [p.e["id"].as_str().unwrap()],
    )
    .unwrap();
    assert!(
        visit("/library?format=both&q=Solstice")
            .await
            .contains("1 result")
    );
    for f in ["missing-audio", "missing-ebook"] {
        let no = visit(&format!("/library?format={f}&q=Solstice")).await;
        assert!(no.contains("0 results") && no.contains("No books match."));
        let new = visit(&format!("/library?format={f}&state=new&view=list")).await;
        assert!(new.contains("<span>Not started</span>") && new.contains("1 result"));
        assert!(
            visit(&format!("/library?format={f}&state=current"))
                .await
                .contains("0 results")
        );
    }
    let unknown = visit("/library?format=unknown&state=unknown").await;
    assert!(unknown.contains("0 results") && unknown.contains(">Clear filters</a>"));
    assert!(
        !unknown.contains("<span>Audiobooks</span>") && !unknown.contains("<span>Finished</span>")
    );
    assert!(visit("/library?state=unknown").await.contains("3 results"));
}

#[tokio::test]
async fn web_missing_formats_skip_spare_copies_of_joined_books() {
    let mut p = Pair::new().await;
    let cookie = p.open_browser().await;
    p.join().await;
    let c = p.store.connect().unwrap();
    c.execute_batch(
        "UPDATE items SET title='The River',author='Homer';
        INSERT INTO items SELECT 'spare-'||kind,library,'copy-'||digest,1,added,' the  river',author,kind,tracks FROM items;",
    )
    .unwrap();
    let visit = async |path: &str| p.browser(path, &cookie, "", 200).await.1;
    // Each file is still its own entry when browsing.
    assert_eq!(
        visit("/library").await.matches(r#"class="tile""#).count(),
        3
    );
    for (format, kind) in [("missing-audio", "epub"), ("missing-ebook", "audio")] {
        let url = format!("/library?format={format}");
        let spare = format!("spare-{kind}");
        assert!(visit(&url).await.contains("0 results"), "{format}");
        for (data, count) in [
            (json!({"language":"en"}), 0),
            (json!({"translator":"Someone Else"}), 1),
            (json!({"volume":2}), 0),
            (json!({"title":"The Sea"}), 1),
            (json!({"author":"Virgil"}), 1),
        ] {
            c.execute(
                "INSERT OR REPLACE INTO metadata VALUES(?1,?2,'{}',1,1,'test',NULL,NULL)",
                rusqlite::params![spare, data.to_string()],
            )
            .unwrap();
            let page = visit(&url).await;
            assert!(page.contains(&format!("{count} result")), "{format} {data}");
            assert_eq!(page.contains(&format!("/book/{spare}")), count == 1);
        }
        c.execute("DELETE FROM metadata WHERE item=?", [&spare])
            .unwrap();
    }
    // Once separated, neither copy has the other format.
    let detach = Pair::op(
        &p.e,
        "separate",
        1,
        json!({"other":p.a["id"],"otherBase":1,"otherGeneration":p.a["generation"]}),
    );
    p.send(&detach, 200).await;
    for f in ["missing-audio", "missing-ebook"] {
        assert!(
            visit(&format!("/library?format={f}"))
                .await
                .contains("2 results")
        );
    }
}

#[tokio::test]
async fn copies_of_an_ebook_are_one_book_on_the_web_and_linked_for_apps() {
    let mut p = Pair::new().await;
    let cookie = p.open_browser().await;
    p.join().await;
    let c = p.store.connect().unwrap();
    // A second file with the same text, and one only another reader can open.
    c.execute_batch(
        "INSERT INTO libraries VALUES('other','Other','/other');
        INSERT INTO items SELECT 'copy',library,'copy',1,added,'Renamed',author,kind,tracks FROM items WHERE kind='epub';
        INSERT INTO items SELECT 'hidden','other','hidden',1,added,title,author,kind,tracks FROM items WHERE id='copy';",
    )
    .unwrap();
    let id = p.e["id"].as_str().unwrap();
    let tiles = async || {
        let page = p.browser("/library", &cookie, "", 200).await.1;
        page.matches(r#"class="tile""#).count()
    };
    assert_eq!(tiles().await, 2);
    let start = get(&p.app, "/v1/catalog", &p.reader, 200).await;
    assert_eq!(start["items"][0]["copies"], json!([]));
    let delta = format!("/v1/changes?since={}", start["snapshot"].as_str().unwrap());
    let link = |a: &str, b: &str| {
        c.execute("INSERT INTO same_text VALUES(?1,?2),(?2,?1)", [a, b])
            .unwrap()
    };
    // A copy the reader cannot open leaves no trace, not even an update.
    link(id, "hidden");
    let same = get(&p.app, &delta, &p.reader, 200).await;
    assert_eq!(same["items"], json!([]));
    assert_eq!(same["snapshot"], start["snapshot"]);
    link(id, "copy");
    assert_eq!(tiles().await, 1);
    let changed = get(&p.app, &delta, &p.reader, 200).await;
    let copies = |item: &str| {
        let list = changed["items"].as_array().unwrap();
        list.iter().find(|i| i["id"] == item).unwrap()["copies"].clone()
    };
    assert_eq!(copies(id), json!(["copy"]));
    assert_eq!(copies("copy"), json!([id]));
    // Either file opens a page that offers both.
    for item in [id, "copy"] {
        let page = p
            .browser(&format!("/book/{item}"), &cookie, "", 200)
            .await
            .1;
        assert_eq!(page.matches(r#"class="edition""#).count(), 3);
    }
}

#[tokio::test]
async fn web_missing_formats_follow_access_and_pair_changes() {
    let mut p = Pair::new().await;
    let manager = p.open_browser().await;
    let reader = p.open_browser_as("reader").await;
    p.join().await;
    let c = p.store.connect().unwrap();
    c.execute_batch(
        "INSERT INTO libraries VALUES('other','Other','/other');
        INSERT INTO grants SELECT id,'other' FROM users WHERE username='manager';",
    )
    .unwrap();
    for (kind, missing, visible, hidden) in [
        ("audio", "missing-audio", &p.e, &p.a),
        ("epub", "missing-ebook", &p.a, &p.e),
    ] {
        let url = format!("/library?format={missing}");
        let browse = async |cookie: &str| p.browser(&url, cookie, "", 200).await.1;
        c.execute("UPDATE items SET library='other' WHERE kind=?", [kind])
            .unwrap();
        assert!(browse(&manager).await.contains("0 results"));
        let page = browse(&reader).await;
        assert!(page.contains("1 result") && page.contains(visible["id"].as_str().unwrap()));
        assert!(!page.contains(hidden["id"].as_str().unwrap()));
        c.execute_batch("INSERT INTO grants SELECT id,'other' FROM users WHERE username='reader';")
            .unwrap();
        assert!(browse(&reader).await.contains("0 results"));
        c.execute_batch("DELETE FROM grants WHERE library='other' AND user=(SELECT id FROM users WHERE username='reader');").unwrap();
        assert!(browse(&reader).await.contains("1 result"));
        for active in [0, 2] {
            c.execute(
                "UPDATE items SET active=? WHERE kind=?",
                rusqlite::params![active, kind],
            )
            .unwrap();
            assert!(browse(&manager).await.contains("1 result"));
        }
        c.execute_batch(
            "UPDATE items SET active=1,library=(SELECT id FROM libraries WHERE name='Shelf');",
        )
        .unwrap();
        assert!(browse(&manager).await.contains("0 results"));
    }
    let detach = Pair::op(
        &p.e,
        "separate",
        1,
        json!({"other":p.a["id"],"otherBase":1,"otherGeneration":p.a["generation"]}),
    );
    p.send(&detach, 200).await;
    for f in ["missing-audio", "missing-ebook"] {
        assert!(
            p.browser(&format!("/library?format={f}"), &reader, "", 200)
                .await
                .1
                .contains("1 result")
        );
    }
}

#[tokio::test]
async fn web_genres_count_visible_books_and_link_both_formats() {
    let mut p = Pair::new().await;
    p.join().await;
    let cookie = p.open_browser().await;
    let visit = async |path: &str| p.browser(path, &cookie, "", 200).await.1;
    let sections = [
        ("/library", "Books", "M19 17H7"),
        ("/authors", "Authors", "M16 7A4"),
        ("/series", "Series", "M19 3H5"),
        ("/genres", "Genres", "M3 5Q3"),
    ];
    for (current, _, _) in sections {
        let page = visit(current).await;
        let tabs = page
            .split_once(r#"aria-label="Browse by">"#)
            .unwrap()
            .1
            .split_once("</nav>")
            .unwrap()
            .0;
        assert_eq!(tabs.matches("aria-current").count(), 1);
        assert_eq!(tabs.matches("<svg").count(), 4);
        for (url, label, path) in sections {
            let link = tabs
                .split_once(&format!(r#"href="{url}""#))
                .unwrap()
                .1
                .split_once("</a>")
                .unwrap()
                .0;
            assert_eq!(link.contains(r#"aria-current="page""#), current == url);
            assert!(link.contains(&format!(r#"aria-label="{label}" title="{label}""#)));
            assert!(link.contains(&format!(r#"d="{path}"#)));
            assert!(link.contains("aria-hidden=\"true\""));
            assert!(link.contains(&format!("<span>{label}</span>")));
        }
    }
    assert!(
        visit("/genres")
            .await
            .contains("No books in your library have genres yet.")
    );
    let c = p.store.connect().unwrap();
    let unusual = "Sci-Fi & 文学 / #1 + 50% <x>";
    let url =
        "/library?genre=Sci%2DFi%20%26%20%E6%96%87%E5%AD%A6%20%2F%20%231%20%2B%2050%25%20%3Cx%3E";
    for (item, genres) in [
        (
            &p.e,
            json!(["Mystery","  mystery ","","\t",null,1,{"other":"invalid"}]),
        ),
        (&p.a, json!(["Mystery", unusual, "Mystery"])),
    ] {
        c.execute(
            "INSERT INTO metadata VALUES(?,?,'{}',1,1,'test',NULL,NULL)",
            rusqlite::params![item["id"].as_str(), json!({"genres":genres}).to_string()],
        )
        .unwrap();
    }
    let page = p.movement(false, json!({"spine":0,"paragraph":1}));
    p.send(&page, 200).await;
    c.execute_batch("INSERT INTO preferences(user,mode) SELECT id,'contrast' FROM users WHERE username='manager';").unwrap();
    let index = visit("/genres").await;
    assert!(index.contains(r#"title="Genres" aria-current="page""#));
    assert!(index.contains(r#"data-theme="contrast""#));
    assert_eq!(index.matches(r#"class="group""#).count(), 2);
    assert_eq!(index.matches("<small>1 book</small>").count(), 2);
    assert_eq!(
        index
            .matches(&format!("/web/cover/{}", p.e["id"].as_str().unwrap()))
            .count(),
        2
    );
    assert!(index.find(">Mystery</h3>").unwrap() < index.find(url).unwrap());
    assert!(!index.contains("<x>"));
    for item in [&p.e, &p.a] {
        let book = visit(&format!("/book/{}", item["id"].as_str().unwrap())).await;
        assert_eq!(book.matches(url).count(), 1);
        assert_eq!(book.matches("/library?genre=Mystery").count(), 1);
    }
    // Only the audio carries this genre, but its paired page is in progress.
    let shelf = visit(&format!(
        "{url}&format=both&state=current&sort=recent&view=list"
    ))
    .await;
    assert!(shelf.contains("<h1>Sci-Fi &amp; 文学 / #1 + 50% &lt;x&gt;</h1>"));
    assert!(shelf.contains(r#"href="/genres">Genres</a>"#));
    assert!(shelf.contains(r#"name="genre" value="Sci-Fi &amp; 文学 / #1 + 50% &lt;x&gt;""#));
    assert!(shelf.contains(r#"class="books list""#));
    assert!(shelf.contains(&format!(
        r#"href="{url}&amp;sort=recent&amp;view=list">Clear filters"#
    )));
    assert_eq!(shelf.matches(r#"class="tile""#).count(), 1);
    assert_eq!(
        visit("/library?genre=MYSTERY")
            .await
            .matches(r#"class="tile""#)
            .count(),
        1
    );
    p.browser("/library?genre=Myst", &cookie, "", 404).await;
    // Removing access to one edition removes just its genres and the pair.
    c.execute_batch(
        "INSERT INTO libraries VALUES('private','Private','/private');
        UPDATE items SET library='private' WHERE kind='audio';",
    )
    .unwrap();
    let visible = visit("/genres").await;
    assert!(!visible.contains(url));
    assert_eq!(visible.matches("<small>1 book</small>").count(), 1);
    let unavailable = p.browser(url, &cookie, "", 404).await.1;
    assert!(unavailable.contains("Genre unavailable"));
    assert!(unavailable.contains(r#"href="/genres">Browse genres"#));
    assert!(!unavailable.contains("Sci-Fi"));
    c.execute("UPDATE items SET active=0 WHERE kind='epub'", [])
        .unwrap();
    assert!(
        visit("/genres")
            .await
            .contains("No books in your library have genres yet.")
    );
    p.browser("/library?genre=Mystery", &cookie, "", 404).await;
}

#[tokio::test]
async fn web_genre_shelf_preserves_filters_and_pages() {
    let p = Pair::new().await;
    let cookie = p.open_browser().await;
    let c = p.store.connect().unwrap();
    c.execute_batch("WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<25)
        INSERT INTO items SELECT 'volume-'||i,library,'digest-'||i,active,i,printf('Volume %02d',i),author,kind,tracks
        FROM n CROSS JOIN items WHERE kind='audio';
        INSERT INTO metadata SELECT id,json_object('genres',json_array('Stories','Stories')),'{}',1,1,'test',NULL,NULL
        FROM items WHERE id LIKE 'volume-%';
        INSERT INTO metadata SELECT id,json_object('genres','Short Stories'),'{}',1,1,'test',NULL,NULL
        FROM items WHERE kind='epub';
        INSERT INTO metadata SELECT id,json_object('genres',json_object('bad','Ignore this')),'{}',1,1,'test',NULL,NULL
        FROM items WHERE kind='audio' AND id NOT LIKE 'volume-%';").unwrap();
    let visit = async |path: &str| p.browser(path, &cookie, "", 200).await.1;
    let index = visit("/genres").await;
    assert!(index.contains("<small>25 books</small>"));
    assert!(index.contains(r#"data-size="3""#));
    assert!(!index.contains("Ignore this"));
    let page = visit("/library?genre=Stories&format=audio&view=list&sort=added").await;
    assert_eq!(page.matches(r#"class="tile""#).count(), 24);
    assert!(page.contains("Page 1 of 2"));
    let next_url = |page: &str| {
        page.split_once(">Next</a>")
            .unwrap()
            .0
            .rsplit_once("href=\"")
            .unwrap()
            .1
            .trim_end_matches('"')
            .replace("&amp;", "&")
    };
    let next = next_url(&page);
    for field in [
        "genre=Stories",
        "format=audio",
        "view=list",
        "sort=added",
        "page=1",
    ] {
        assert!(next.contains(field));
    }
    let last = visit(&next).await;
    assert_eq!(last.matches(r#"class="tile""#).count(), 1);
    assert!(last.contains("Volume 01"));
    assert!(last.contains("Page 2 of 2"));
    assert!(
        visit("/library?genre=Stories&format=epub")
            .await
            .contains("No books match.")
    );
    assert_eq!(
        visit("/library?genre=Short%20Stories")
            .await
            .matches(r#"class="tile""#)
            .count(),
        1
    );

    // Pair one recording. The missing filter now has exactly one page,
    // even though the other edition carries a different genre.
    c.execute(
        "INSERT INTO pairs SELECT id,'volume-1',1 FROM items WHERE kind='epub'",
        [],
    )
    .unwrap();
    let missing = "/library?genre=Stories&format=missing-ebook&view=list&sort=added";
    let one = visit(missing).await;
    assert!(one.contains("24 results") && !one.contains(">Next</a>"));
    assert!(!one.contains("Volume 01"));
    c.execute("DELETE FROM pairs", []).unwrap();
    let first = visit(missing).await;
    assert!(first.contains("25 results"));
    let next_missing = next_url(&first);
    assert_eq!(
        next_missing,
        next.replace("format=audio", "format=missing%2Debook")
    );
    let last = visit(&next_missing).await;
    assert!(last.contains("<span>Missing ebook</span>"));
    assert!(last.contains("Volume 01") && last.contains("Page 2 of 2"));
    assert!(!last.contains(r#"name="page""#));
    assert!(
        last.contains(
            r#"href="/library?genre=Stories&amp;sort=added&amp;view=list">Clear filters"#
        )
    );
}

#[tokio::test]
async fn web_highlight_and_native_positions_share_exact_gap_boundaries() {
    let mut p = Pair::new().await;
    p.mapped().await;
    let c = p.store.connect().unwrap();
    c.execute_batch(
        "DELETE FROM native_cues;
        INSERT INTO native_cues VALUES ('map-one',1000,1,0,1),('map-one',6000,13,0,1),
        ('map-one',6200,26,0,1),('map-one',11201,27,0,1),('map-one',11400,28,0,2);",
    )
    .unwrap();
    let doc = get(&p.app, "/v1/maps/map-one", &p.token, 200).await;
    assert_eq!(doc["gaps"][1], json!([6001, 6200]));
    assert_eq!(doc["gaps"][2], json!([6201, 11201]));
    assert_eq!(doc["gaps"][3][0], 11401);
    p.mode("together").await;
    let cookie = p.open_browser().await;
    let url = format!("/along/{}", p.e["id"].as_str().unwrap());
    let page = p.browser(&url, &cookie, "", 200).await.1;
    assert!(page.contains(
        r#"data-match="[[1000,6000,1,1],[6200,6200,1,1],[11201,11399,1,1],[11400,11400,1,2]]""#
    ));
    for (ms, ok) in [
        (5999, true),
        (6001, false),
        (6200, true),
        (6201, false),
        (11399, true),
        (11401, false),
    ] {
        let action = p.movement(true, json!({"seconds":ms as f64 / 1000.,"consent":true}));
        assert_eq!(p.send(&action, 200).await["tied"], ok, "at {ms}");
        p.refresh().await;
    }
}

#[tokio::test]
async fn web_read_along_observes_pair_overrides_holds_exact_tie_and_boundary() {
    let mut p = Pair::new().await;
    p.mapped().await;
    let cookie = p.open_browser().await;
    let c = p.store.connect().unwrap();
    c.execute_batch("INSERT INTO preferences(user,follow) SELECT id,'together' FROM users WHERE username='manager';
        INSERT INTO cues SELECT job,ms,1,para FROM native_cues;").unwrap();
    p.refresh().await;
    let url = format!("/along/{}", p.e["id"].as_str().unwrap());
    let along = async |p: &Pair| p.browser(&url, &cookie, "", 200).await.1;
    let first = Pair::op(&p.a, "import", 0, json!({"seconds":1.,"hold":true}));
    p.send(&first, 200).await;
    assert!(along(&p).await.contains("Resolve the pending places"));
    p.refresh().await;
    let second = Pair::op(
        &p.e,
        "import",
        0,
        json!({"spine":0,"paragraph":2,"anchor":{"word":2},"hold":false,"holdId":first["id"]}),
    );
    p.send(&second, 200).await;
    p.refresh().await;
    c.execute("UPDATE reading SET updated=updated+300000", [])
        .unwrap();
    let prompt = along(&p).await;
    assert!(prompt.contains("Where should narration start?"));
    assert!(!prompt.contains("data-seek"));
    assert_eq!(p.item(&p.a).await["place"]["seconds"], 1.);
    p.mode("apart").await;
    let locked = p.browser(&format!("{url}?at=2"), &cookie, "", 200).await.1;
    assert!(locked.contains("set to stay apart"));
    assert!(!locked.contains("data-seek"));
    p.mode("together").await;
    let rejoin = p.movement(true, json!({"seconds":1.,"consent":true}));
    p.send(&rejoin, 200).await;
    p.refresh().await;
    let playing = along(&p).await;
    assert!(playing.contains("data-at=\"1\""));
    assert!(!playing.contains("data-seek"));
    assert!(playing.contains("data-spine=\"1\""));
    assert!(playing.contains("Text settings"));
    assert!(playing.contains("Atkinson"));
    assert!(playing.contains("Literata"));
    assert!(playing.contains("Smaller text"));
    let explicit = p.browser(&format!("{url}?at=2"), &cookie, "", 200).await.1;
    assert!(explicit.contains("data-seek"));
    assert!(explicit.contains(&format!(
        "/read/{}?spine=1&amp;paragraph=2",
        p.e["id"].as_str().unwrap()
    )));
    assert!(!explicit.contains("data-transient"));
    for query in ["via=player&at=2", "at=2&spine=1&paragraph=2"] {
        let page = p
            .browser(&format!("{url}?{query}"), &cookie, "", 200)
            .await
            .1;
        assert!(page.contains("data-transient") && !page.contains("data-seek"));
    }
    let length = p.a["tracks"][0]["seconds"].as_f64().unwrap();
    let boundary = ((length - 15.) * 1000.).floor() as i64;
    // Exercise the same last safe millisecond using each source.
    for (ms, ok) in [(boundary, true), (boundary + 1, false)] {
        c.execute("UPDATE native_cues SET ms=? WHERE word=66", [ms])
            .unwrap();
        p.send(
            &p.movement(
                false,
                json!({"spine":0,"paragraph":5,"anchor":{"word":66,"offset":ms}}),
            ),
            200,
        )
        .await;
        p.refresh().await;
        let sec = boundary as f64 / 1000.;
        assert_eq!(p.a["place"]["seconds"], sec);
        assert_eq!(p.a["tied"], ok);
        let page = along(&p).await;
        assert!(page.contains(&format!("data-at=\"{sec}\"")));
        assert!(!page.contains("data-seek"));
        assert!(!page.contains("Where should narration start?"));
    }
    let old = p.player().await;
    p.send(&p.movement(true, json!({"seconds":2.})), 200).await;
    p.sync(&old, 40., 409).await;
    assert!(along(&p).await.contains("Resolve the pending places"));
    let book = format!("/book/{}", p.a["id"].as_str().unwrap());
    let html = p.browser(&book, &cookie, "", 200).await.1;
    assert!(html.contains("name=\"held_revision\" value=\"1\""));
    let csrf = html
        .split("name=\"csrf\" value=\"")
        .nth(1)
        .unwrap()
        .split('"')
        .next()
        .unwrap();
    p.refresh().await;
    let form = format!(
        "csrf={csrf}&item={}&base={}&key={}&op=accept",
        p.a["id"].as_str().unwrap(),
        p.a["place"]["revision"],
        p.a["held"][0]["id"].as_str().unwrap()
    );
    p.sync(&old, 12., 409).await;
    p.browser(
        "/web/change",
        &cookie,
        &format!("{form}&held_revision=1"),
        409,
    )
    .await;
    p.browser(
        "/web/change",
        &cookie,
        &format!("{form}&held_revision=2"),
        303,
    )
    .await;
    assert_eq!(p.item(&p.a).await["place"]["seconds"], 12.);
}

#[tokio::test]
async fn appearance_saves_keep_catalog_and_pending_paired_positions_valid() {
    let mut p = Pair::new().await;
    p.mapped().await;
    let mut c = p.store.connect().unwrap();
    // Upgrades must replace the old trigger, even if it already exists.
    c.execute_batch(
        "DROP TRIGGER native_preferences_INSERT;
        CREATE TRIGGER native_preferences_INSERT AFTER INSERT ON preferences
        BEGIN SELECT RAISE(ABORT,'obsolete insert trigger'); END;",
    )
    .unwrap();
    http::web::native::init(&mut c).unwrap();
    let before = get(&p.app, "/v1/catalog", &p.token, 200).await;
    let pending = p.movement(true, json!({"seconds":2.}));
    let path = "/v1/appearance";
    let mut a = get(&p.app, path, &p.token, 200).await;
    for mode in ["day", "contrast"] {
        a = call(
            &p.app,
            "PUT",
            path,
            &p.token,
            json!({"revision":a["revision"],"mode":mode,"theme":"paper","night":"same"}),
            200,
        )
        .await;
        assert_eq!(a["mode"], mode);
        assert_eq!(
            get(&p.app, "/v1/catalog", &p.token, 200).await["snapshot"],
            before["snapshot"]
        );
        assert_eq!(p.item(&p.a).await["followRevision"], p.a["followRevision"]);
    }
    let cookie = p.open_browser().await;
    let html = p.browser("/settings", &cookie, "", 200).await.1;
    let csrf = html
        .split("data-csrf=\"")
        .nth(1)
        .unwrap()
        .split('"')
        .next()
        .unwrap();
    // The non-WASM fallback submits all fields, even when only the style changed.
    let rev = a["revision"].as_str().unwrap();
    assert_eq!(before["finishRevision"], 0);
    p.browser("/web/settings",&cookie,&format!("csrf={csrf}&page=personal&mode=light&theme=paper&night=same&follow=ask&finishRevision=0&appearanceRevision={rev}"),303).await;
    let after = get(&p.app, "/v1/catalog", &p.token, 200).await;
    assert_eq!(after["finishRevision"], 0);
    assert_eq!(after["snapshot"], before["snapshot"]);
    assert_eq!(get(&p.app, path, &p.token, 200).await["mode"], "light");
    p.send(&pending, 200).await;
    let finish = json!({"kind":"finishPreference","id":storage::id(),"item":before["userId"],"base":0,"markRead":true});
    assert_eq!(p.send(&finish, 200).await["revision"], 1);
    // A stale reader form can't undo the other device's explicit preference.
    let reading = format!("csrf={csrf}&page=reading&follow=ask&finishRevision=");
    p.browser("/web/settings", &cookie, &format!("{reading}0"), 409)
        .await;
    p.browser("/web/settings", &cookie, &format!("{reading}1"), 303)
        .await;
    let profile = get(&p.app, "/v1/me", &p.token, 200).await;
    assert_eq!(profile["markRead"], false);
    assert_eq!(profile["finishRevision"], 2);
    assert_eq!(get(&p.app, path, &p.token, 200).await["mode"], "light");
    let mut revision = p.a["followRevision"].as_i64().unwrap();
    for (follow, increment) in [("apart", 1), ("apart", 0), ("ask", 1)] {
        let prefs = get(&p.app, "/v1/reading", &p.token, 200).await;
        let base = prefs["revision"].as_str().unwrap();
        p.browser(
            "/web/settings",
            &cookie,
            &format!("csrf={csrf}&page=personal&mode=day&theme=paper&follow={follow}&readingRevision={base}"),
            303,
        )
        .await;
        revision += increment;
        assert_eq!(p.item(&p.a).await["followRevision"], revision);
    }
}

#[tokio::test]
async fn appearance_round_trip_and_conflicts() {
    let p = Pair::new().await;
    let path = "/v1/appearance";
    get(&p.app, path, "", 401).await;
    let cookie = p.open_browser().await;
    p.browser(path, &cookie, "", 401).await;
    p.browser("/web/appearance", &cookie, "csrf=bad&revision=x", 403)
        .await;
    let c = p.store.connect().unwrap();
    c.execute_batch("INSERT INTO palettes VALUES('reef','Coast & Bay','#fffaff #172336 #036863','','internal source');
      INSERT INTO preferences(user,follow,highlight) SELECT id,'apart',1 FROM users WHERE username='manager';
      INSERT INTO native_finish SELECT id,1 FROM users WHERE username='manager';").unwrap();

    let a = get(&p.app, path, &p.token, 200).await;
    assert_eq!(a["defaultTheme"], "paper");
    assert_eq!(a["themes"][0]["id"], "paper");
    assert_eq!(a["themes"][1]["dark"]["generated"], true);
    assert_eq!(a["themes"][1]["light"]["generated"], false);
    assert_eq!(a["themes"][1]["dark"]["text"].as_str().unwrap().len(), 7);
    assert!(!a.to_string().contains("internal source"));
    let other = get(&p.app, path, &p.reader, 200).await;
    assert_ne!(other["revision"], a["revision"]);
    let html = p.browser("/settings", &cookie, "", 200).await.1;
    let attr = |s: &str| html.split(s).nth(1).unwrap().split('"').next().unwrap();
    let csrf = attr("data-csrf=\"");
    let rev = attr("data-appearance-revision=\"");
    assert_eq!(a["revision"], rev);
    let form = format!("csrf={csrf}&revision={rev}");
    assert_eq!(
        p.browser("/web/appearance", &cookie, &form, 200).await.1,
        "same"
    );
    let mut request = json!({"revision":rev,"mode":"dark","theme":"reef","night":"paper"});
    let saved = call(&p.app, "PUT", path, &p.token, request.clone(), 200).await;
    assert_ne!(saved["revision"], rev);
    call(&p.app, "PUT", path, &p.token, request.clone(), 409).await;
    p.browser(
        "/web/settings",
        &cookie,
        &format!("csrf={csrf}&page=appearance&mode=light&appearanceRevision={rev}"),
        409,
    )
    .await;
    let delta = p.browser("/web/appearance", &cookie, &form, 200).await.1;
    assert!(!delta.contains("href=\"/themes"));
    assert!(
        delta.contains("Coast &amp; Bay")
            && delta.contains("id=\"theme-picker\"")
            && delta.contains("data-night=\"paper\"")
    );
    assert!(
        p.browser("/settings", &cookie, "", 200)
            .await
            .1
            .contains("data-theme=\"dark\"")
    );
    let response = p
        .browser(
            "/web/settings",
            &cookie,
            &format!(
                "csrf={csrf}&page=appearance&mode=day&appearanceRevision={}",
                saved["revision"].as_str().unwrap()
            ),
            200,
        )
        .await
        .1;
    let changed = get(&p.app, path, &p.token, 200).await;
    assert_eq!(
        response,
        format!("saved:{}", changed["revision"].as_str().unwrap())
    );
    assert_eq!(changed["mode"], "day");
    assert_eq!(changed["theme"], "reef");
    assert_eq!(changed["night"], "paper");
    assert!(c.prepare("SELECT 1 FROM preferences p JOIN native_finish f USING(user) WHERE p.follow='apart' AND p.highlight AND f.mark").unwrap().exists([]).unwrap());
    assert_eq!(other, get(&p.app, path, &p.reader, 200).await);
    request["revision"] = other["revision"].clone();
    for (field, value, code) in [
        ("mode", "invalid", 400),
        ("theme", "missing", 400),
        ("night", "missing", 400),
        ("install", "yes", 422),
    ] {
        let mut invalid = request.clone();
        invalid[field] = json!(value);
        call(&p.app, "PUT", path, &p.reader, invalid, code).await;
    }
    assert_eq!(other, get(&p.app, path, &p.reader, 200).await);
    request["theme"] = json!("");
    request["night"] = json!("reef");
    call(&p.app, "PUT", path, &p.reader, request.clone(), 200).await;
    p.browser(
        "/web/settings",
        &cookie,
        &format!("csrf={csrf}&page=themes&theme=reef"),
        303,
    )
    .await;
    let custom = get(&p.app, path, &p.reader, 200).await;
    assert_eq!(custom["defaultTheme"], "reef");
    assert_eq!(custom["theme"], "");
    p.browser(
        "/web/settings",
        &cookie,
        &format!("csrf={csrf}&page=themes&theme=paper"),
        303,
    )
    .await;
    p.browser(
        "/web/settings",
        &cookie,
        &format!("csrf={csrf}&page=remove&id=reef"),
        303,
    )
    .await;
    assert_eq!(get(&p.app, path, &p.token, 200).await["theme"], "");
    let removed = get(&p.app, path, &p.reader, 200).await;
    assert_eq!(removed["night"], "");
    assert_eq!(removed["themes"].as_array().unwrap().len(), 1);
    request["revision"] = custom["revision"].clone();
    call(&p.app, "PUT", path, &p.reader, request, 409).await;
}

#[tokio::test]
async fn native_catalog_pages_pin_checkpoints_and_replay_later_ticks() {
    let mut p = Pair::new().await;
    p.join().await;
    let c = p.store.connect().unwrap();
    let a = p.a["id"].as_str().unwrap();
    let e = p.e["id"].as_str().unwrap();
    // Sort both halves after the filler so both are read after progress moved.
    c.execute("INSERT INTO work(id,owner,item,ebook,kind,state,bitrate,channels,updated) SELECT 'align-test',id,?,?,'align','running',0,0,42 FROM users WHERE username='manager'",[a,e]).unwrap();
    c.execute_batch("WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<614)
        INSERT INTO items SELECT '!'||i,library,'digest-'||i,active,added,title,author,kind,tracks FROM n CROSS JOIN items WHERE kind='audio';").unwrap();
    let tick = || {
        c.execute("UPDATE work SET cursor=cursor+1,progress=progress+1,note='working' WHERE id='align-test'",[]).unwrap()
    };
    let mut original_cursor = String::new();
    for count in [616, 614] {
        let path = if count == 614 {
            // All filler rows changed, the pair itself should enter only the next delta.
            c.execute_batch("UPDATE work SET cursor=0,progress=0 WHERE id='align-test'")
                .unwrap();
            let baseline = get(&p.app, "/v1/catalog", &p.token, 200).await;
            c.execute_batch("UPDATE items SET title='new title' WHERE id LIKE '!%'")
                .unwrap();
            format!(
                "/v1/changes?since={}",
                baseline["snapshot"].as_str().unwrap()
            )
        } else {
            "/v1/catalog".to_string()
        };
        let mut page = get(&p.app, &path, &p.token, 200).await;
        let snapshot = page["snapshot"].as_str().unwrap().to_owned();
        let mut found = std::collections::HashSet::new();
        let mut pages = 0;
        loop {
            pages += 1;
            assert_eq!(page["snapshot"], snapshot);
            for item in page["items"].as_array().unwrap() {
                let key = item["id"].as_str().unwrap();
                assert!(found.insert(key.to_owned()));
                if key == a || key == e {
                    assert_eq!(item["analysis"]["checkpoint"]["cursor"], 0);
                }
            }
            let Some(cursor) = page["cursor"].as_str() else {
                break;
            };
            let separator = if path.contains('?') { '&' } else { '?' };
            let next = format!("{path}{separator}cursor={cursor}");
            tick();
            if pages == 1 {
                get(&p.app, &next, &p.reader, 410).await;
                if count == 616 {
                    original_cursor = next.clone();
                }
            }
            page = get(&p.app, &next, &p.token, 200).await;
        }
        assert_eq!(pages, 13);
        assert_eq!(found.len(), count);
        let delta = get(
            &p.app,
            &format!("/v1/changes?since={snapshot}"),
            &p.token,
            200,
        )
        .await;
        assert_eq!(delta["items"].as_array().unwrap().len(), 2);
        for row in delta["items"].as_array().unwrap() {
            assert_eq!(row["analysis"]["checkpoint"]["cursor"], 12);
        }
    }
    get(&p.app, &original_cursor, &p.token, 410).await;
    let page = get(&p.app, "/v1/catalog", &p.token, 200).await;
    let next = format!("/v1/catalog?cursor={}", page["cursor"].as_str().unwrap());
    c.execute_batch("UPDATE work SET state='paused' WHERE id='align-test'")
        .unwrap();
    tick();
    get(&p.app, &next, &p.token, 410).await;

    let page = get(&p.app, "/v1/catalog", &p.token, 200).await;
    let next = format!("/v1/catalog?cursor={}", page["cursor"].as_str().unwrap());
    tick();
    c.execute(
        "DELETE FROM grants WHERE user=?",
        [page["userId"].as_str().unwrap()],
    )
    .unwrap();
    get(&p.app, &next, &p.token, 410).await;
}

#[tokio::test]
async fn native_catalog_split_pair_keeps_the_opening_delta_on_both_pages() {
    let mut p = Pair::new().await;
    p.join().await;
    let c = p.store.connect().unwrap();
    let audio = p.a["id"].as_str().unwrap();
    let ebook = p.e["id"].as_str().unwrap();
    c.execute("INSERT INTO work(id,owner,item,ebook,kind,state,bitrate,channels,updated) SELECT 'split',id,?,?,'align','running',0,0,42 FROM users WHERE username='manager'",[audio,ebook]).unwrap();
    let base = get(&p.app, "/v1/catalog", &p.token, 200).await;
    c.execute_batch("WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<49)
        INSERT INTO items SELECT '!'||i,library,'digest-'||i,active,added,title,author,kind,tracks FROM n CROSS JOIN items WHERE kind='audio';
        UPDATE work SET cursor=15, progress=4 WHERE id='split';").unwrap();
    let path = format!("/v1/changes?since={}", base["snapshot"].as_str().unwrap());
    let first = get(&p.app, &path, &p.token, 200).await;
    let cursor = first["cursor"].as_str().unwrap();
    c.execute_batch("UPDATE work SET cursor=16 WHERE id='split'")
        .unwrap();
    get(
        &p.app,
        &format!("/v1/catalog?cursor={cursor}"),
        &p.token,
        410,
    )
    .await;
    let next = get(&p.app, &format!("{path}&cursor={cursor}"), &p.token, 200).await;
    assert_eq!(first["snapshot"], next["snapshot"]);
    assert_eq!(first["items"][49]["pair"], next["items"][0]["id"]);
    assert_eq!(next["items"][0]["pair"], first["items"][49]["id"]);
    assert_eq!(first["items"][49]["analysis"], next["items"][0]["analysis"]);
    assert_eq!(next["items"][0]["analysis"]["checkpoint"]["cursor"], 15);
    let path = format!("/v1/changes?since={}", next["snapshot"].as_str().unwrap());
    let last = get(&p.app, &path, &p.token, 200).await;
    assert_eq!(last["items"].as_array().unwrap().len(), 2);
    for item in last["items"].as_array().unwrap() {
        assert_eq!(item["analysis"]["checkpoint"]["cursor"], 16);
    }
}

#[tokio::test]
async fn native_catalog_defers_initial_text_indexing_across_full_and_delta_pages() {
    let p = Pair::new().await;
    let c = p.store.connect().unwrap();
    let seed = p.e["id"].as_str().unwrap();
    // Audio sorts first. The EPUBs use the real test file and its non-linear spine.
    c.execute_batch("WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<101)
        INSERT INTO items SELECT '!'||i,library,'filler-'||i,active,added,title,author,kind,tracks FROM n CROSS JOIN items WHERE kind='audio';
        WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<4)
        INSERT INTO items SELECT 'z'||i,library,'epub-'||i,active,added,title,author,kind,tracks FROM n CROSS JOIN items WHERE kind='epub';").unwrap();
    let op = Pair::op(
        &p.e,
        "bookmark",
        0,
        json!({"label":"First linear chapter","spine":0,"paragraph":1}),
    );
    p.send(&op, 200).await;
    for full in [true, false] {
        let path = if full {
            "/v1/catalog".to_owned()
        } else {
            let base = get(&p.app, "/v1/catalog", &p.token, 200).await;
            c.execute_batch("UPDATE items SET title='Updated' WHERE id LIKE '!%'")
                .unwrap();
            format!("/v1/changes?since={}", base["snapshot"].as_str().unwrap())
        };
        let mut page = get(&p.app, &path, &p.token, 200).await;
        let snapshot = page["snapshot"].clone();
        let mut total = 0;
        let mut seen = false;
        for n in 0..3 {
            assert_eq!(page["snapshot"], snapshot);
            for item in page["items"].as_array().unwrap() {
                total += 1;
                if item["kind"] == "epub" {
                    assert!(full);
                    assert!(item.get("textProfile").is_none());
                    if item["id"] == seed {
                        seen = true;
                        assert_eq!(item["bookmarks"][0]["spine"], 0);
                    }
                }
            }
            if n == 2 {
                assert!(page["cursor"].is_null());
                break;
            }
            assert!(http::web::native::profiles::index_next(&c).unwrap());
            let sep = if full { '?' } else { '&' };
            page = get(
                &p.app,
                &format!("{path}{sep}cursor={}", page["cursor"].as_str().unwrap()),
                &p.token,
                200,
            )
            .await;
        }
        assert_eq!(seen, full);
        assert_eq!(total, if full { 107 } else { 101 });
        let changes = get(
            &p.app,
            &format!("/v1/changes?since={}", snapshot.as_str().unwrap()),
            &p.token,
            200,
        )
        .await;
        assert_eq!(changes["items"].as_array().unwrap().len(), 2);
        for item in changes["items"].as_array().unwrap() {
            assert_eq!(item["textProfile"]["version"], 1);
        }
    }
    let first = get(&p.app, "/v1/catalog", &p.token, 200).await;
    let next = format!("/v1/catalog?cursor={}", first["cursor"].as_str().unwrap());
    assert!(http::web::native::profiles::index_next(&c).unwrap());
    c.execute(
        "UPDATE native_text SET description='revision' WHERE item=?",
        [seed],
    )
    .unwrap();
    get(&p.app, &next, &p.token, 410).await;
}

#[tokio::test]
async fn switching_back_after_reading_returns_the_mapped_time_and_revision_for_the_next_save() {
    let mut p = Pair::new().await;
    p.mapped().await;
    p.mode("together").await;
    p.send(&p.movement(true, json!({"seconds":1.})), 200).await;
    let cookie = p.open_browser().await;
    let a = p.a["id"].as_str().unwrap();
    let e = p.e["id"].as_str().unwrap();
    let listen = format!("/switch/{a}?via=listen");
    let before = p.browser(&listen, &cookie, "", 200).await.1;
    assert!(before.contains("data-base=\"1\"") && before.contains("data-at=\"1\""));
    let page = p
        .browser(&format!("/switch/{e}?via=read&at=1"), &cookie, "", 200)
        .await
        .1;
    let csrf = page
        .split_once("data-csrf=\"")
        .unwrap()
        .1
        .split('"')
        .next()
        .unwrap();
    p.browser(
        "/web/position",
        &cookie,
        &format!("csrf={csrf}&item={e}&base=1&spine=1&paragraph=2"),
        200,
    )
    .await;
    let after = p.browser(&listen, &cookie, "", 200).await.1;
    let player = after
        .split_once("id=\"transport\"")
        .unwrap()
        .1
        .split('>')
        .next()
        .unwrap();
    assert!(
        player.contains("data-base=\"2\"") && player.contains("data-at=\"2\""),
        "{player}"
    );
    assert!(!player.contains("data-transient"));
    p.browser(
        "/web/position",
        &cookie,
        &format!("csrf={csrf}&item={a}&base=2&seconds=3"),
        200,
    )
    .await;
}

fn assert_library_exit(page: &str) {
    let toolbar = page
        .split_once(r#"class="sticky">"#)
        .unwrap()
        .1
        .split_once("<article")
        .unwrap()
        .0;
    let link = toolbar
        .split_once(r#"class="reader-library" href="/library" aria-label="Library""#)
        .unwrap()
        .1
        .split_once("</a>")
        .unwrap()
        .0;
    assert!(link.contains(r#"d="M3 4h4"#));
    assert!(link.contains("<span>Library</span>"));
}

#[tokio::test]
async fn paired_web_modes_stay_in_order_in_the_reader_and_player() {
    let mut p = Pair::new().await;
    let cookie = p.open_browser().await;
    let e = p.e["id"].as_str().unwrap().to_string();
    let a = p.a["id"].as_str().unwrap().to_string();
    let book = format!("/book/{e}");
    let before = p.browser(&book, &cookie, "", 200).await.1;
    assert!(!before.contains("aria-label=\"Read Along\""));
    assert!(before.contains(r#"d="M12 3V15 M7 10L12 15L17 10"#));
    let single = p
        .browser(&format!("/read/{e}?spine=1"), &cookie, "", 200)
        .await
        .1;
    assert_library_exit(&single);
    let activity = before
        .split_once(r#"href="/activity" aria-label="Activity""#)
        .unwrap()
        .1
        .split_once("</a>")
        .unwrap()
        .0;
    assert!(activity.contains(r#"d="M12 2a10 10 0 1 0 10 10H12V2m4 1v1m4 2v1m2 2v1""#));
    let rail = before
        .split_once(r#"aria-label="Main">"#)
        .unwrap()
        .1
        .split_once("</nav>")
        .unwrap()
        .0;
    for (label, path) in [
        ("Home", "M2 11L12"),
        ("Library", "M3 4h4"),
        ("Collections", "M3 10Q3"),
    ] {
        let link = rail
            .split_once(&format!(r#"aria-label="{label}""#))
            .unwrap()
            .1
            .split_once("</a>")
            .unwrap()
            .0;
        assert!(link.contains(&format!(r#"d="{path}"#)));
        assert!(link.contains(&format!("<span>{label}</span>")));
    }
    p.mapped().await;
    p.mode("together").await;
    for (url, active) in [
        (book, ""),
        (format!("/book/{a}"), ""),
        (format!("/read/{e}?spine=1"), "Read"),
        (format!("/listen/{a}"), "Listen"),
        (format!("/along/{e}?at=1"), "Read Along"),
    ] {
        let page = p.browser(&url, &cookie, "", 200).await.1;
        if !active.is_empty() {
            assert_eq!(page.matches(r#"class="mark-ribbon""#).count(), 1);
            assert!(page.contains(r#"aria-label="Bookmarks" aria-controls="bookmarks""#));
            assert_eq!(page.matches(">Add bookmark here</button>").count(), 1);
            assert_eq!(page.contains(r#"id="page-mark""#), active != "Listen");
            assert_eq!(page.contains(r#"id="audio-mark""#), active != "Read");
            let sheet = page.split_once(r#"id="bookmarks""#).unwrap().1;
            assert!(
                sheet
                    .split_once(r#"id="mark-actions""#)
                    .unwrap()
                    .1
                    .contains(r#"id="saved-marks""#)
            );
            if active != "Listen" {
                assert_library_exit(&page);
                let contents = page
                    .split_once(">Contents</summary>")
                    .unwrap()
                    .1
                    .split_once("</details>")
                    .unwrap()
                    .0;
                assert!(
                    contents.contains("data-show-marks") && contents.contains("data-find-section")
                );
            }
        }
        let modes = page
            .split_once("aria-label=\"Reading mode\">")
            .unwrap()
            .1
            .split_once("</nav>")
            .unwrap()
            .0;
        assert_eq!(modes.matches("<svg").count(), 3);
        assert!(modes.find("\"Read\"") < modes.find("\"Listen\""));
        assert!(modes.find("\"Listen\"") < modes.find("\"Read Along\""));
        for label in ["Read", "Listen", "Read Along"] {
            assert_eq!(
                modes
                    .matches(&format!(r#"class="word">{label}</span>"#))
                    .count(),
                1
            );
            let name = if active == label {
                format!(r#"<span aria-current="page" title="{label}""#)
            } else {
                format!(r#"aria-label="{label}""#)
            };
            assert_eq!(modes.matches(&name).count(), 1);
        }
        if active == "Read Along" {
            assert!(modes.contains("data-read-only"));
            assert!(modes.contains(&format!("/listen/{a}")));
        } else {
            assert!(modes.contains(&format!("/along/{e}")));
            assert!(modes.contains(&format!("data-voice-book=\"{a}\"")));
            assert_eq!(modes.contains("data-switch-read"), active == "Listen");
        }
    }
    let c = p.store.connect().unwrap();
    c.execute(
        "UPDATE work SET state='running',progress=37 WHERE id='map-one'",
        [],
    )
    .unwrap();
    let wait = p.browser(&format!("/along/{e}"), &cookie, "", 200).await.1;
    assert!(wait.contains("Matching narration") && wait.contains("View progress"));
    assert!(!wait.contains("data-match="));
    c.execute("UPDATE work SET state='mismatch' WHERE id='map-one'", [])
        .unwrap();
    let miss = p.browser(&format!("/along/{e}"), &cookie, "", 200).await.1;
    assert!(miss.contains("Analyze again"));
    assert!(!miss.contains("data-match="));
}
