use super::*;
use axum::{
    Router,
    body::{Body, to_bytes},
    http::Request,
};
use serde_json::{Value, json};
use std::{
    fs::{self, File},
    os::unix::fs::symlink,
    path::Path,
};
use tower::ServiceExt;

#[path = "../../analysis/fixtures/mod.rs"]
mod fixture;
const PASSWORD: &str = "generated-test-account";

fn setup() -> (tempfile::TempDir, Store, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("read-only");
    fs::create_dir(&path).unwrap();
    let s = Store::new(&dir.path().join("state"), true).unwrap();
    s.init().unwrap();
    s.library("Shelf", &path).unwrap();
    (dir, s, path)
}

// Silent MPEG-1 Layer III frames at 128 kbit/s and 44.1 kHz. The last byte
// differs to test same-size replacement without a binary in source control.
fn mp3(path: &Path, tag: u8) {
    let mut frame = [0; 417];
    frame[..4].copy_from_slice(&[0xff, 0xfb, 0x90, 0x00]);
    let mut data = frame.repeat(180);
    *data.last_mut().unwrap() = tag;
    fs::write(path, data).unwrap();
}
fn catalog(s: &Store) -> Vec<String> {
    s.connect()
        .unwrap()
        .prepare("SELECT id FROM items WHERE active=1 ORDER BY id")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
}
#[test]
fn scan_is_atomic_and_retired_ids_never_return() {
    let (dir, s, root) = setup();
    let a = root.join("Forest.mp3");
    let b = root.join("Renamed.mp3");
    mp3(&a, 1);
    symlink(&a, root.join("Link.mp3")).unwrap();
    assert_eq!(s.scan(true).unwrap().found, 1);
    assert!(catalog(&s).is_empty());
    let original = fs::read(&a).unwrap();
    assert_eq!(s.scan(false).unwrap().found, 1);
    assert_eq!(fs::read(&a).unwrap(), original);
    let old = catalog(&s);
    let hidden = dir.path().join("temporary");
    fs::rename(&a, &hidden).unwrap();
    mp3(&root.join("Unrelated.mp3"), 9);
    s.scan(false).unwrap();
    assert!(!catalog(&s).contains(&old[0]));
    fs::rename(&hidden, &a).unwrap();
    fs::remove_file(root.join("Unrelated.mp3")).unwrap();
    s.scan(false).unwrap();
    assert_eq!(catalog(&s), old);
    fs::rename(&a, &b).unwrap();
    s.scan(false).unwrap();
    assert_eq!(catalog(&s), old);
    mp3(&b, 2);
    let c = s.connect().unwrap();
    c.execute_batch(
        "CREATE TRIGGER interrupt BEFORE UPDATE ON items BEGIN SELECT RAISE(ABORT,'stop'); END;",
    )
    .unwrap();
    assert_eq!(s.scan(false).unwrap().unchanged, 1);
    drop(c);
    assert_eq!(catalog(&s), old);
    s.connect()
        .unwrap()
        .execute_batch("DROP TRIGGER interrupt")
        .unwrap();
    s.scan(false).unwrap();
    let replaced = catalog(&s);
    assert_ne!(old, replaced);
    mp3(&b, 1);
    s.scan(false).unwrap();
    let third = catalog(&s);
    assert_ne!(third, old);
    assert_ne!(third, replaced);
    fs::rename(&root, dir.path().join("unmounted")).unwrap();
    assert_eq!(s.scan(false).unwrap().unchanged, 1);
    assert_eq!(catalog(&s), third);
}

async fn call(
    app: &Router,
    method: &str,
    url: &str,
    token: &str,
    payload: Value,
    status: u16,
) -> Value {
    let mut req = Request::builder()
        .method(method)
        .uri(url)
        .header("content-type", "application/json");
    if !token.is_empty() {
        req = req.header("authorization", format!("Bearer {token}"));
    }
    let r = app
        .clone()
        .oneshot(req.body(Body::from(payload.to_string())).unwrap())
        .await
        .unwrap();
    assert_eq!(r.status(), status);
    let bytes = to_bytes(r.into_body(), 1 << 20).await.unwrap();
    serde_json::from_slice(&bytes).unwrap_or_default()
}
async fn login(app: &Router, name: &str) -> String {
    call(
        app,
        "POST",
        "/login",
        "",
        json!({"username":name,"password":PASSWORD}),
        200,
    )
    .await["user"]["accessToken"]
        .as_str()
        .unwrap()
        .to_owned()
}
async fn play(app: &Router, key: &str, token: &str) -> Value {
    call(
        app,
        "POST",
        &format!("/api/items/{key}/play"),
        token,
        json!({}),
        200,
    )
    .await
}

#[tokio::test]
async fn access_playback_revisions_and_restart() {
    let (dir, s, root) = setup();
    let private = dir.path().join("other");
    fs::create_dir(&private).unwrap();
    s.library("Other", &private).unwrap();
    let album = root.join("Garden");
    fs::create_dir(&album).unwrap();
    mp3(&album.join("02.mp3"), 2);
    assert_eq!(s.scan(false).unwrap().skipped, 1);
    assert!(catalog(&s).is_empty());
    mp3(&album.join("01.mp3"), 1);
    fixture::meadow(File::create(root.join("test.epub")).unwrap()).unwrap();
    assert_eq!(s.scan(false).unwrap().found, 2);
    let complete = catalog(&s);
    fs::remove_file(album.join("02.mp3")).unwrap();
    assert_eq!(s.scan(false).unwrap().unchanged, 1);
    assert_eq!(catalog(&s), complete);
    mp3(&album.join("02.mp3"), 2);
    s.scan(false).unwrap();
    for (name, lib, can_download) in [
        ("alice", "Shelf", true),
        ("bob", "Shelf", false),
        ("guest", "Other", true),
    ] {
        s.user(name, PASSWORD, &[lib.to_string()], can_download)
            .unwrap();
    }
    let app = http::router(s.clone()).unwrap();
    let alice = login(&app, "alice").await;
    let phone = login(&app, "alice").await;
    let bob = login(&app, "bob").await;
    let guest = login(&app, "guest").await;
    let get = async |url: &str, tok: &str, code: u16| {
        call(&app, "GET", url, tok, Value::Null, code).await
    };
    let libs = get("/api/libraries", &alice, 200).await;
    assert_eq!(libs["libraries"].as_array().unwrap().len(), 1);
    let lib = libs["libraries"][0]["id"].as_str().unwrap();
    assert_eq!(get("/ping", "", 200).await, json!({"success":true}));
    let index = format!("/api/libraries/{lib}/authors");
    get(&index, &guest, 404).await;
    assert!(get(&index, &alice, 200).await["authors"].is_array());
    assert!(get(&format!("{index}?limit=5&page=0"), &alice, 200).await["results"].is_array());
    assert!(get("/api/me/items-in-progress", &alice, 200).await["libraryItems"].is_array());
    let search = format!("/api/libraries/{lib}/search?q=ard");
    get(&search, &guest, 404).await;
    get(&search, "", 401).await;
    let results = get(&search, &alice, 200).await;
    let key = results["book"][0]["libraryItem"]["id"].as_str().unwrap();
    let detail = format!("/api/items/{key}");
    get(&detail, &guest, 404).await;
    let list = get(
        &format!("/api/libraries/{lib}/items?limit=1&page=1"),
        &alice,
        200,
    )
    .await;
    assert_eq!(list["total"], 2);
    assert_eq!(list["results"][0]["media"]["metadata"]["title"], "Meadow");
    let original = &results["book"][0]["libraryItem"];
    let ino = original["media"]["tracks"][0]["ino"].as_str().unwrap();
    assert_eq!(original["libraryFiles"][0]["ino"], ino);
    assert_ne!(ino, list["results"][0]["media"]["ebookFile"]["ino"]);
    get(&format!("{detail}/file/{ino}"), &alice, 200).await;
    get(
        &format!(
            "/api/items/{}/file/{ino}",
            list["results"][0]["id"].as_str().unwrap()
        ),
        &alice,
        404,
    )
    .await;
    let mark = call(
        &app,
        "POST",
        &format!("/api/me/item/{key}/bookmark"),
        &alice,
        json!({"time":2,"title":"Listen"}),
        200,
    )
    .await;
    assert_eq!(
        get("/api/me/bookmarks", &alice, 200).await["bookmarks"][0],
        mark
    );
    assert_eq!(
        get("/api/me/bookmarks", &bob, 200).await["bookmarks"],
        json!([])
    );
    let download = format!("{detail}/file/1/download");
    get(&download, &guest, 404).await;
    get(&download, &bob, 403).await;
    let image = ::image::RgbImage::new(8, 8);
    image.save(album.join("cover.jpg")).unwrap();
    let cover = format!("{detail}/cover");
    get(&format!("{cover}?width=300&token={alice}"), "", 200).await;
    get(&cover, &guest, 404).await;
    get(&cover, "", 401).await;
    get(&format!("{detail}?token={alice}"), "", 401).await;
    get(&format!("{cover}?token={guest}"), &alice, 401).await;
    get(&format!("{cover}?token={alice}&token={alice}"), "", 401).await;
    get(
        &format!("/api/me/item/listening-sessions/{key}"),
        &guest,
        404,
    )
    .await;
    get(
        &format!("/api/me/item/listening-sessions/{key}"),
        &alice,
        200,
    )
    .await;
    for (ids, expected) in [(vec![], 400), (vec![key; 501], 400), (vec![key], 200)] {
        let batch = call(
            &app,
            "POST",
            "/api/items/batch/get",
            &guest,
            json!({"libraryItemIds":ids}),
            expected,
        )
        .await;
        if expected == 200 {
            assert_eq!(batch["libraryItems"], json!([]))
        }
    }
    let first = play(&app, key, &alice).await;
    let stale = play(&app, key, &phone).await;
    assert!(first["audioTracks"][1]["startOffset"].as_f64().unwrap() > 4.);
    let sid = first["id"].as_str().unwrap();
    let stream = first["audioTracks"][1]["contentUrl"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(stream, format!("/public/session/{sid}/track/2"));
    let range = async |url: &str, auth: &str| {
        let mut req = Request::get(url).header("range", "bytes=1-65");
        if !auth.is_empty() {
            req = req.header("authorization", format!("Bearer {auth}"))
        }
        let res = app
            .clone()
            .oneshot(req.body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(res.status(), 206);
        assert_eq!(res.headers()["content-length"], "65");
        to_bytes(res.into_body(), 65).await.unwrap()
    };
    assert_eq!(
        range(&format!("{detail}/file/1?token={alice}"), "").await,
        fs::read(album.join("01.mp3")).unwrap()[1..66]
    );
    assert_eq!(
        range(&download, &alice).await,
        fs::read(album.join("01.mp3")).unwrap()[1..66]
    );
    assert_eq!(
        range(&stream, "").await,
        fs::read(album.join("02.mp3")).unwrap()[1..66]
    );
    let sync = async |t: &str, id: &str, seconds: f64, code: u16| {
        call(
            &app,
            "POST",
            &format!("/api/session/{id}/sync"),
            t,
            json!({"currentTime":seconds}),
            code,
        )
        .await
    };
    sync(&bob, sid, 2., 404).await;
    sync(&alice, sid, 6.375, 200).await;
    sync(&alice, sid, 6.375, 200).await;
    sync(&phone, stale["id"].as_str().unwrap(), 1.0, 409).await;
    let place = format!("/api/me/progress/{key}");
    assert_eq!(get(&place, &alice, 200).await["revision"], 1);
    get(&place, &bob, 404).await;
    sync(&alice, sid, 3.125, 200).await;
    // A delayed duplicate is indistinguishable from a deliberate return
    // to that exact time without a sequence. Preserve both observations.
    sync(&alice, sid, 6.375, 409).await;
    assert_eq!(get(&place, &alice, 200).await["revision"], 2);
    assert_eq!(
        s.connect()
            .unwrap()
            .query_row(
                "SELECT count(*) FROM playback_updates WHERE outcome='held' AND seconds=6.375",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
        1
    );
    let restored = http::router(s.clone()).unwrap();
    let next = play(&restored, key, &phone).await;
    assert_eq!(next["currentTime"], 3.125);
    s.disable("alice").unwrap();
    get(&stream, "", 404).await;
    get(&detail, &phone, 401).await;
    get(&detail, &bob, 200).await;
    let raw = play(&restored, key, &bob).await;
    let url = raw["audioTracks"][0]["contentUrl"]
        .as_str()
        .unwrap()
        .to_owned();
    get(&url, "", 200).await;
    fs::remove_file(album.join("01.mp3")).unwrap();
    symlink(album.join("02.mp3"), album.join("01.mp3")).unwrap();
    get(&url, "", 404).await;
}

#[test]
fn accepted_epub_restores_to_a_new_root_with_bookmarks_and_place() {
    let (dir, s, _) = setup();
    s.user("reader", PASSWORD, &["Shelf".into()], false)
        .unwrap();
    let root = s.0.join("editions");
    fs::create_dir(&root).unwrap();
    fixture::meadow(File::create(root.join("source.epub")).unwrap()).unwrap();
    let track =
        crate::catalog::inspect(&root, "source.epub".into(), "epub", &Default::default()).unwrap();
    let c = s.connect().unwrap();
    c.execute_batch(include_str!("http/catalog.sql")).unwrap();
    c.execute_batch(include_str!("http/web/schema.sql"))
        .unwrap();
    c.execute(
        "INSERT INTO items SELECT 'managed',id,?,1,100,'Meadow','Ann','epub',? FROM libraries",
        rusqlite::params![format!("copy:{}", track.digest), json!([track]).to_string()],
    )
    .unwrap();
    c.execute(
        "INSERT INTO reading_copies SELECT 'managed',?,id,'source.mobi' FROM libraries",
        [root.to_string_lossy()],
    )
    .unwrap();
    c.execute_batch(
        "INSERT INTO reading SELECT id,'managed',1,2,3,400,0 FROM users;
        INSERT INTO marks SELECT 'mark',id,'managed','note',0,1,2,400 FROM users;",
    )
    .unwrap();
    drop(c);
    let mut db = s.connect().unwrap();
    db.execute_batch(include_str!("http/catalog.sql")).unwrap();
    db.execute_batch(include_str!("http/web/schema.sql"))
        .unwrap();
    http::web::native::init(&mut db).unwrap();
    let generation = |db: &rusqlite::Connection| {
        db.query_row("SELECT generation FROM native_identity", [], |r| {
            r.get::<_, i64>(0)
        })
        .unwrap()
    };
    let before = generation(&db);
    drop(db);
    let path = dir.path().join("save.age");
    s.backup(&path, PASSWORD.into()).unwrap();
    fs::remove_dir_all(&s.0).unwrap();
    let restored = Store::new(&dir.path().join("new"), true).unwrap();
    restored.restore(&path, PASSWORD.into()).unwrap();
    restored.scan(false).unwrap();
    let c = restored.connect().unwrap();
    assert_ne!(before, generation(&c));
    let (newroot,tracks)=c.query_row("SELECT root,tracks FROM reading_copies JOIN items ON items.id=item WHERE active=1 AND item='managed'",[],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?))).unwrap();
    let decoded: Vec<crate::catalog::Track> = serde_json::from_str(&tracks).unwrap();
    assert_eq!(track.digest, decoded[0].digest);
    decoded[0].file(&newroot).unwrap();
    assert!(c.prepare("SELECT 1 FROM reading JOIN marks USING(item,user,spine,paragraph) WHERE item='managed' AND revision=3 AND label='note'").unwrap().exists([]).unwrap());
    assert!(!c.table_exists(None, "archived_copies").unwrap());
}
#[test]
fn backup_restores_but_invalidates_old_devices() {
    let (dir, s, root) = setup();
    mp3(&root.join("Sun.mp3"), 3);
    s.scan(false).unwrap();
    s.user("reader", PASSWORD, &["Shelf".to_string()], false)
        .unwrap();
    s.connect().unwrap().execute_batch("INSERT INTO logins SELECT 'x',id,'dummy','dummy',1234,1234 FROM users; INSERT INTO places(user,item,seconds,revision,started,updated) SELECT users.id,items.id,2.25,1,10,20 FROM users,items;").unwrap();
    let path = dir.path().join("save.age");
    s.backup(&path, PASSWORD.into()).unwrap();
    let other = Store::new(&dir.path().join("restored"), true).unwrap();
    assert!(other.restore(&path, "incorrect password".into()).is_err());
    assert!(other.connect().is_err());
    other.restore(&path, PASSWORD.into()).unwrap();
    let c = other.connect().unwrap();
    assert_eq!(catalog(&other), catalog(&s));
    assert_eq!(
        c.query_row("SELECT count(*) FROM logins", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        0
    );
    assert_eq!(
        c.query_row("SELECT seconds FROM places", [], |r| r.get::<_, f64>(0))
            .unwrap(),
        2.25
    );
    assert!(other.restore(&path, PASSWORD.into()).is_err());
}

#[tokio::test]
async fn offline_retry_is_idempotent_and_never_overwrites_another_device() {
    let (_dir, s, root) = setup();
    mp3(&root.join("Pond.mp3"), 8);
    s.scan(false).unwrap();
    let key = &catalog(&s)[0];
    s.user("reader", PASSWORD, &["Shelf".to_owned()], true)
        .unwrap();
    let app = http::router(s.clone()).unwrap();
    let reader = login(&app, "reader").await;
    let phone = login(&app, "reader").await;
    let url = format!("/api/items/{key}");
    let post = async |path: &str, payload: Value, status: u16| {
        call(&app, "POST", path, &reader, payload, status).await
    };
    call(
        &app,
        "GET",
        &format!("{url}/file/1/download"),
        &reader,
        Value::Null,
        200,
    )
    .await;
    let at = storage::now();
    let update = |seq: i64, seconds: f64| json!({"id":"local1","libraryItemId":key,"startedAt":at,"updatedAt":at+seq,"currentTime":seconds});
    let batch = json!({"sessions":[update(2,1.7),update(1,1.2)]});
    for _ in 0..2 {
        let result = post("/api/session/local-all", batch.clone(), 200).await;
        assert_eq!(result["results"][1]["progressSynced"], true);
    }
    let detail = call(
        &app,
        "GET",
        &format!("{url}?include=progress"),
        &phone,
        Value::Null,
        200,
    )
    .await;
    assert_eq!(detail["userMediaProgress"]["revision"], 2);
    assert_eq!(detail["userMediaProgress"]["currentTime"], 1.7);
    let start = play(&app, key, &phone).await;
    let sid = start["id"].as_str().unwrap();
    call(
        &app,
        "POST",
        &format!("/api/session/{sid}/sync"),
        &phone,
        json!({"currentTime":3.25}),
        200,
    )
    .await;
    for _ in 0..2 {
        post("/api/session/local", update(3, 2.), 409).await;
    }
    let me = call(&app, "GET", "/api/me", &phone, Value::Null, 200).await;
    assert_eq!(me["mediaProgress"][0]["currentTime"], 3.25);
    assert_eq!(
        s.connect()
            .unwrap()
            .query_row(
                "SELECT count(*) FROM offline_updates WHERE outcome='held'",
                [],
                |r| r.get::<_, i32>(0)
            )
            .unwrap(),
        1
    );
}

#[tokio::test]
async fn refresh_preserves_open_transfers_and_logout_revokes_them() {
    let (_dir, s, root) = setup();
    let path = root.join("Lake.mp3");
    mp3(&path, 2);
    s.scan(false).unwrap();
    s.user("dev", PASSWORD, &["Shelf".to_owned()], true)
        .unwrap();
    let app = http::router(s.clone()).unwrap();
    let auth = call(
        &app,
        "POST",
        "/login",
        "",
        json!({"username":"dev","password":PASSWORD}),
        200,
    )
    .await;
    let old = auth["user"]["accessToken"].as_str().unwrap();
    let refresh = auth["user"]["refreshToken"].as_str().unwrap();
    let file = format!("/api/items/{}/file/1/download", catalog(&s)[0]);
    let send = async |req: axum::http::request::Builder| {
        app.clone()
            .oneshot(req.body(Body::empty()).unwrap())
            .await
            .unwrap()
    };
    let get = || Request::get(&file).header("authorization", format!("Bearer {old}"));
    let handshake = send(
        Request::get("/socket.io/?EIO=4&transport=polling").header("cookie", "web=placeholder"),
    )
    .await;
    assert_eq!(handshake.status(), 401);
    assert_eq!(
        send(Request::head(&file).header("authorization", format!("Bearer {old}")))
            .await
            .status(),
        200
    );
    assert_eq!(
        send(get().header("range", "bytes=999999-")).await.status(),
        416
    );
    let count = || {
        s.connect()
            .unwrap()
            .query_row("SELECT count(*) FROM downloads", [], |r| r.get::<_, i64>(0))
            .unwrap()
    };
    assert_eq!(count(), 0);
    let cover =
        |token: &str| Request::get(format!("/api/items/{}/cover?token={token}", catalog(&s)[0]));
    assert_eq!(send(cover(old)).await.status(), 404);
    let first = send(get()).await;
    let second = send(get()).await;
    assert_eq!(count(), 1);
    let rotate = || Request::post("/auth/refresh").header("x-refresh-token", refresh);
    let next = send(rotate()).await;
    assert_eq!(next.status(), 200);
    let next: Value =
        serde_json::from_slice(&to_bytes(next.into_body(), 65536).await.unwrap()).unwrap();
    let fresh = next["user"]["accessToken"].as_str().unwrap();
    let range =
        |token: &str| Request::get(format!("{file}?token={token}")).header("range", "bytes=1-7");
    assert_eq!(send(range(old)).await.status(), 401);
    assert_eq!(send(range(fresh)).await.status(), 206);
    assert_eq!(send(rotate()).await.status(), 401);
    assert_eq!(send(get()).await.status(), 401);
    assert_eq!(
        to_bytes(first.into_body(), 100000).await.unwrap(),
        fs::read(path).unwrap()
    );
    call(&app, "POST", "/logout", fresh, Value::Null, 200).await;
    assert!(to_bytes(second.into_body(), 100000).await.is_err());
    assert_eq!(count(), 0);
}

#[test]
fn partial_catalog_still_publishes_healthy_books() {
    let (_dir, s, root) = setup();
    let missing = root.join("One.mp3");
    let broken = root.join("Two.mp3");
    let healthy = root.join("Three.mp3");
    mp3(&missing, 1);
    mp3(&broken, 2);
    s.scan(false).unwrap();
    fs::remove_file(&missing).unwrap();
    s.scan(false).unwrap();
    let kept = catalog(&s);
    assert_eq!(kept.len(), 1);
    fs::write(&broken, b"partial").unwrap();
    mp3(&healthy, 3);
    let preview = s.scan(true).unwrap();
    assert_eq!((preview.skipped, preview.unchanged), (1, 1));
    assert_eq!(catalog(&s), kept);
    s.scan(false).unwrap();
    let before = catalog(&s);
    assert!(before.contains(&kept[0]));
    assert_eq!(before.len(), 2);
    mp3(&healthy, 4);
    s.scan(false).unwrap();
    let after = catalog(&s);
    assert_eq!(after.len(), 2);
    assert_ne!(before, after);
    fs::remove_file(&broken).unwrap();
    fs::remove_file(&healthy).unwrap();
    assert_eq!(s.scan(true).unwrap().unchanged, 1);
    assert_eq!(s.scan(false).unwrap().unchanged, 1);
    assert_eq!(catalog(&s), after);
}

#[tokio::test]
async fn offline_download_uses_observed_place_and_independent_batch_outcomes() {
    let (_dir, s, root) = setup();
    mp3(&root.join("One.mp3"), 1);
    mp3(&root.join("Two.mp3"), 2);
    s.scan(false).unwrap();
    let items = catalog(&s);
    s.user("dev", PASSWORD, &["Shelf".to_string()], true)
        .unwrap();
    let app = http::router(s.clone()).unwrap();
    let phone = login(&app, "dev").await;
    let tablet = login(&app, "dev").await;
    let key = &items[0];
    let start = play(&app, key, &phone).await;
    let sync = format!("/api/session/{}/sync", start["id"].as_str().unwrap());
    let put = async |ts: i64, pos: f64, expected: u16| {
        call(
            &app,
            "POST",
            &sync,
            &phone,
            json!({"currentTime":pos,"updatedAt":ts}),
            expected,
        )
        .await
    };
    put(10, 1., 200).await;
    let item = format!("/api/items/{key}");
    let snapshot = call(&app, "GET", &item, &tablet, Value::Null, 200).await;
    assert_eq!(snapshot["userMediaProgress"]["currentTime"], 1.);
    put(20, 3., 200).await;
    put(15, 1.5, 409).await;
    put(30, 1., 200).await; // ordered, deliberate rewind
    put(40, 3., 200).await;
    for id in &items {
        call(
            &app,
            "GET",
            &format!("/api/items/{id}/file/1/download"),
            &tablet,
            Value::Null,
            200,
        )
        .await;
    }
    let at = storage::now();
    let local = |id: &str| json!({"id":id,"libraryItemId":id,"startedAt":at,"updatedAt":at+1,"currentTime":1.2});
    let batch = json!({"sessions":[local(key),local("retired"),local(&items[1])]});
    for _ in 0..2 {
        let v = call(
            &app,
            "POST",
            "/api/session/local-all",
            &tablet,
            batch.clone(),
            200,
        )
        .await;
        let r = &v["results"];
        assert_eq!(r[0]["success"], false);
        assert_eq!(r[1]["success"], false);
        assert_eq!(r[2]["success"], true);
    }
    let pos = async |key: &str| {
        call(
            &app,
            "GET",
            &format!("/api/me/progress/{key}"),
            &phone,
            Value::Null,
            200,
        )
        .await
    };
    assert_eq!(pos(key).await["currentTime"], 3.);
    assert_eq!(pos(&items[1]).await["revision"], 1);
}

#[tokio::test]
async fn download_follows_same_login_and_clean_redownload_only() {
    let (_dir, s, root) = setup();
    mp3(&root.join("84 Charing Cross Road.mp3"), 1);
    assert_eq!(s.scan(false).unwrap().found, 1);
    let key = &catalog(&s)[0];
    s.user("dev", PASSWORD, &["Shelf".to_string()], true)
        .unwrap();
    let app = http::router(s.clone()).unwrap();
    let login_a = login(&app, "dev").await;
    let login_b = login(&app, "dev").await;
    let item = format!("/api/items/{key}");
    let download = format!("{item}/file/1/download");
    let get = async |url: &str| call(&app, "GET", url, &login_a, Value::Null, 200).await;
    let listen = async |token: &str, seconds: f64| {
        let play = play(&app, key, token).await;
        let sid = play["id"].as_str().unwrap();
        let close = format!("/api/session/{sid}/close");
        let track = play["audioTracks"][0]["contentUrl"].as_str().unwrap();
        call(
            &app,
            "POST",
            &close,
            token,
            json!({"currentTime":seconds}),
            200,
        )
        .await;
        call(&app, "GET", track, "", Value::Null, 404).await;
    };
    let local = async |id: &str, at: i64, pos: f64, status: u16| {
        let v =
            json!({"id":id,"libraryItemId":key,"startedAt":at,"updatedAt":at+1,"currentTime":pos});
        call(&app, "POST", "/api/session/local", &login_a, v, status).await
    };
    get(&item).await;
    get(&download).await;
    local("skew", storage::now() - 1000, 0.1, 200).await;
    listen(&login_a, 1.).await;
    // Simulate one minute passing after a copy is rebased. No wall-clock sleep.
    let elapsed = || {
        s.connect()
            .unwrap()
            .execute("UPDATE downloads SET first_request=first_request-61000", [])
            .unwrap()
    };
    local("fast-clock-before-stream", storage::now() + 30000, 0.9, 409).await;
    elapsed();
    local("mine", storage::now(), 1.5, 200).await;
    let old = storage::now();
    listen(&login_b, 3.).await;
    get(&item).await;
    // Reading fresh metadata alone cannot rebase an old offline copy.
    local("stale", old, 1.6, 409).await;
    get(&download).await;
    local("old-after-reload", old - 1, 1.8, 409).await;
    local("unseen-fast-clock", storage::now() + 30000, 1.9, 409).await;
    assert_eq!(get(&item).await["userMediaProgress"]["currentTime"], 3.);
    elapsed();
    let duration = get(&item).await["media"]["duration"].as_f64().unwrap();
    local("unlikely", storage::now(), duration + 4., 400).await;
    local("fresh", storage::now(), duration + 0.15, 200).await;
    assert_eq!(
        get(&item).await["userMediaProgress"]["currentTime"],
        duration
    );
}

#[test]
fn returning_track_subset_never_retires_a_missing_album() {
    let (dir, s, root) = setup();
    let album = root.join("Garden");
    fs::create_dir(&album).unwrap();
    mp3(&album.join("01.mp3"), 1);
    mp3(&album.join("02.mp3"), 2);
    s.scan(false).unwrap();
    let id = &catalog(&s)[0];
    let c = s.connect().unwrap();
    c.execute(
        "INSERT INTO users(id,username,hash,download,active) VALUES('dev','dev','unused',0,1)",
        [],
    )
    .unwrap();
    c.execute(
        "INSERT INTO places(user,item,seconds,revision,started,updated) VALUES('dev',?,3.25,1,1,1)",
        [id],
    )
    .unwrap();
    mp3(&root.join("Elsewhere.mp3"), 3);
    let away = dir.path().join("away");
    fs::rename(&album, &away).unwrap();
    s.scan(false).unwrap();
    assert_eq!(catalog(&s).len(), 1);
    fs::create_dir(&album).unwrap();
    fs::rename(away.join("01.mp3"), album.join("01.mp3")).unwrap();
    assert_eq!(s.scan(false).unwrap().skipped, 1);
    assert_eq!(catalog(&s).len(), 1);
    fs::rename(away.join("02.mp3"), album.join("02.mp3")).unwrap();
    s.scan(false).unwrap();
    assert!(catalog(&s).contains(id));
    assert_eq!(
        c.query_row("SELECT seconds FROM places WHERE item=?", [id], |r| r
            .get::<_, f64>(0))
            .unwrap(),
        3.25
    );
    fs::remove_dir_all(&album).unwrap();
    s.scan(false).unwrap();
    fs::create_dir(&album).unwrap();
    mp3(&album.join("01.mp3"), 99);
    s.scan(false).unwrap();
    assert_eq!(catalog(&s).len(), 2);
    assert!(!catalog(&s).contains(id));
}

#[test]
fn older_state_and_backup_are_declined_before_install() {
    let (dir, s, _) = setup();
    let c = s.connect().unwrap();
    c.execute_batch("PRAGMA user_version=1; DROP TABLE snapshots;")
        .unwrap();
    assert!(s.connect().is_err());
    let target = Store::new(&dir.path().join("fresh"), true).unwrap();
    drop(c);
    let backup = dir.path().join("old.age");
    let old =
        age::Encryptor::with_user_passphrase(age::secrecy::SecretString::from(PASSWORD.to_owned()));
    let mut output = old.wrap_output(File::create(&backup).unwrap()).unwrap();
    std::io::copy(
        &mut File::open(s.0.join("library.sqlite")).unwrap(),
        &mut output,
    )
    .unwrap();
    output.finish().unwrap();
    let err = target.restore(&backup, PASSWORD.to_owned()).unwrap_err();
    assert_eq!(err.to_string(), "unsupported backup");
    target.init().unwrap();
}

#[tokio::test]
async fn held_session_cannot_borrow_a_new_logins_download() {
    let (_dir, s, root) = setup();
    mp3(&root.join("Cloud.mp3"), 8);
    s.scan(false).unwrap();
    let key = &catalog(&s)[0];
    s.user("reader", PASSWORD, &["Shelf".to_owned()], true)
        .unwrap();
    let app = http::router(s.clone()).unwrap();
    let a = login(&app, "reader").await;
    let other = login(&app, "reader").await;
    let download = async |token: &str| {
        let detail = format!("/api/items/{key}");
        call(&app, "GET", &detail, token, Value::Null, 200).await;
        call(
            &app,
            "GET",
            &format!("{detail}/file/1/download"),
            token,
            Value::Null,
            200,
        )
        .await;
    };
    download(&a).await;
    let sid = play(&app, key, &other).await;
    let url = format!("/api/session/{}/sync", sid["id"].as_str().unwrap());
    call(&app, "POST", &url, &other, json!({"currentTime":3.5}), 200).await;
    // The clock leads the server. Both messages clear even the new
    // download's timestamp cutoff, so session provenance is essential.
    let at = storage::now() + 30000;
    let send = async |token: &str, n: i64, pos: f64| {
        call(
            &app,
            "POST",
            "/api/session/local",
            token,
            json!({"id":"old-session",
            "libraryItemId":key,"startedAt":at,"updatedAt":at+n,"currentTime":pos}),
            409,
        )
        .await
    };
    send(&a, 1, 1.1).await;
    call(&app, "POST", "/logout", &a, Value::Null, 200).await;
    let fresh = login(&app, "reader").await;
    download(&fresh).await;
    // The server has never seen this second queued session before logout.
    let unseen = json!({"id":"unseen","libraryItemId":key,"startedAt":at,"updatedAt":at+1,"currentTime":1.3});
    call(&app, "POST", "/api/session/local", &fresh, unseen, 409).await;
    s.connect()
        .unwrap()
        .execute("UPDATE downloads SET first_request=first_request-61000", [])
        .unwrap();
    send(&fresh, 2, 1.2).await;
    send(&fresh, 2, 1.2).await;
    assert_eq!(play(&app, key, &other).await["currentTime"], 3.5);
    assert_eq!(
        s.connect()
            .unwrap()
            .query_row(
                "SELECT count(*) FROM offline_updates WHERE outcome='held'",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
        3
    );
}

#[tokio::test]
async fn late_observation_does_not_stop_next_update_or_enable_a_stale_copy() {
    let (_dir, s, root) = setup();
    mp3(&root.join("A.mp3"), 1);
    mp3(&root.join("B.mp3"), 2);
    s.scan(false).unwrap();
    let keys = catalog(&s);
    s.user("reader", PASSWORD, &["Shelf".to_owned()], true)
        .unwrap();
    let app = http::router(s.clone()).unwrap();
    let reader = login(&app, "reader").await;
    let download = async |token: &str, key: &str| {
        call(
            &app,
            "GET",
            &format!("/api/items/{key}"),
            token,
            Value::Null,
            200,
        )
        .await;
        call(
            &app,
            "GET",
            &format!("/api/items/{key}/file/1/download"),
            token,
            Value::Null,
            200,
        )
        .await;
    };
    download(&reader, &keys[0]).await;
    download(&reader, &keys[1]).await;
    let at = storage::now();
    for (n, status) in [(2, 200), (1, 409), (3, 200), (1, 409)] {
        let update = json!({"id":"same","libraryItemId":keys[0],"startedAt":at,"updatedAt":at+n,"currentTime":n});
        call(&app, "POST", "/api/session/local", &reader, update, status).await;
    }
    assert_eq!(play(&app, &keys[0], &reader).await["currentTime"], 3.);
    // No session receipts of any kind yet for the second recording.
    call(&app, "POST", "/logout", &reader, Value::Null, 200).await;
    let phone = login(&app, "reader").await;
    let pos = play(&app, &keys[1], &phone).await;
    let sync = format!("/api/session/{}/sync", pos["id"].as_str().unwrap());
    call(&app, "POST", &sync, &phone, json!({"currentTime":3.5}), 200).await;
    let fresh = login(&app, "reader").await;
    download(&fresh, &keys[1]).await;
    let old = json!({"id":"unseen","libraryItemId":keys[1],"startedAt":at+30000,"updatedAt":at+30001,"currentTime":1.2});
    call(&app, "POST", "/api/session/local", &fresh, old, 409).await;
    assert_eq!(play(&app, &keys[1], &phone).await["currentTime"], 3.5);
}

#[test]
fn landing_uses_only_the_configured_public_origin() {
    let page = http::connection_page(Some("https://books.example.org")).unwrap();
    assert!(page.contains(r#"value="https://books.example.org""#));
    assert!(!page.contains("{{address}}"));
    assert!(page.contains(
        r#"href="https://play.google.com/store/apps/details?id=codes.noli.sniffreader""#
    ));
    assert!(
        http::connection_page(None)
            .unwrap()
            .contains("address of this page")
    );
    for url in [
        "http://example.org",
        "https://name@example.org",
        "https://example.org/api",
        "https://example.org?token=test",
        "https://example.org\"",
    ] {
        assert!(http::connection_page(Some(url)).is_err());
    }
}

#[tokio::test]
async fn old_browser_cookies_do_not_block_the_public_connection_page() {
    let (_dir, store, _) = setup();
    let app = http::router(store).unwrap();
    let request = async |method: &str, path: &str| {
        let req = Request::builder()
            .method(method)
            .uri(path)
            .header("cookie", "old_site=fixture; preference=dark")
            .body(Body::empty())
            .unwrap();
        let res = app.clone().oneshot(req).await.unwrap();
        assert_eq!(res.headers()["cache-control"], "private, no-store");
        res
    };
    let page = request("GET", "/?from=bookmark").await;
    assert_eq!(page.status(), 200);
    let policy = page.headers()["content-security-policy"].to_str().unwrap();
    assert!(policy.contains("default-src 'none'"));
    assert!(policy.contains("img-src 'self'"));
    let content = to_bytes(page.into_body(), 65536).await.unwrap();
    let html = std::str::from_utf8(&content).unwrap();
    assert!(html.contains("Sign in"));
    assert!(html.contains(r#"<div class="row"><a class="muted" href="/connect">Connect app</a>"#));
    assert!(html.contains(r#"href="/privacy">Privacy policy</a>"#));
    let privacy = request("GET", "/privacy").await;
    assert_eq!(privacy.status(), 200);
    assert!(!privacy.headers().contains_key("set-cookie"));
    let policy = to_bytes(privacy.into_body(), 65536).await.unwrap();
    let policy = std::str::from_utf8(&policy).unwrap();
    assert!(policy.contains("<h1>Pagehound Server privacy policy</h1>"));
    assert!(policy.contains("<h2>Your choices and deletion</h2>"));
    assert!(policy.contains("contact@noli.codes"));
    assert!(!policy.contains("<script"));
    let guide = request("GET", "/connect").await;
    let guide = to_bytes(guide.into_body(), 65536).await.unwrap();
    let guide = std::str::from_utf8(&guide).unwrap();
    assert!(guide.contains("Connect app"));
    assert!(guide.contains(r#"src="/google-play.png""#));
    assert!(html.contains(r#"rel="apple-touch-icon" href="/pagehound.png""#));
    for (path, mime, magic) in [
        (
            "/favicon.ico",
            "image/x-icon",
            b"\x00\x00\x01\x00".as_slice(),
        ),
        ("/pagehound.png", "image/png", b"\x89PNG"),
        ("/pagehound.webp", "image/webp", b"RIFF"),
        ("/google-play.png", "image/png", b"\x89PNG"),
    ] {
        assert!(html.contains(path) || guide.contains(path));
        let asset = request("GET", path).await;
        assert_eq!(asset.status(), 200);
        assert_eq!(asset.headers()["content-type"], mime);
        assert_eq!(asset.headers()["x-content-type-options"], "nosniff");
        assert!(
            to_bytes(asset.into_body(), 256 * 1024)
                .await
                .unwrap()
                .starts_with(magic)
        );
        assert_eq!(request("HEAD", path).await.status(), 200);
        assert_eq!(request("POST", path).await.status(), 405);
    }
    let head = request("HEAD", "/").await;
    assert_eq!(head.status(), 200);
    assert!(to_bytes(head.into_body(), 65536).await.unwrap().is_empty());
    for path in [
        "/status",
        "/api/libraries",
        "/socket.io/?EIO=4&transport=polling",
    ] {
        assert_eq!(request("GET", path).await.status(), 401);
    }
    assert_eq!(request("POST", "/login").await.status(), 401);
}

#[tokio::test]
async fn fresh_abs_import_is_atomic_and_preserves_accounts_and_listening_places() {
    use std::os::unix::fs::MetadataExt;
    let (dir, s, root) = setup();
    let folder = root.join("audio");
    fs::create_dir(&folder).unwrap();
    let path = folder.join("Meadow.mp3");
    mp3(&path, 4);
    s.scan(false).unwrap();
    let item = &catalog(&s)[0];
    let m = path.metadata().unwrap();
    let mtime = m.mtime() * 1000 + m.mtime_nsec() / 1_000_000;
    let track = json!([{"metadata":{"path":"/books/Meadow.mp3","size":m.len(),"mtimeMs":mtime},"exclude":false}]);
    let source = dir.path().join("abs.sqlite");
    let db = rusqlite::Connection::open(&source).unwrap();
    db.execute_batch("CREATE TABLE users(id TEXT, username TEXT, type TEXT, isActive INTEGER,isLocked INTEGER,permissions TEXT,pash TEXT);
        CREATE TABLE books(id TEXT, audioFiles TEXT, duration REAL);
        CREATE TABLE libraryItems(id TEXT,mediaId TEXT,isMissing INTEGER,isInvalid INTEGER);
        CREATE TABLE mediaProgresses(userId TEXT,currentTime REAL,isFinished INTEGER,hideFromContinueListening INTEGER,createdAt TEXT,updatedAt TEXT,finishedAt TEXT,mediaItemId TEXT,duration REAL,mediaItemType TEXT);
        INSERT INTO libraryItems VALUES('i','b',0,0);").unwrap();
    let duration: f64 = s
        .connect()
        .unwrap()
        .query_row(
            "SELECT json_extract(tracks,'$[0].secs') FROM items",
            [],
            |r| r.get(0),
        )
        .unwrap();
    db.execute(
        "INSERT INTO books VALUES('b',?,?)",
        rusqlite::params![track.to_string(), duration],
    )
    .unwrap();
    let legacy = bcrypt::hash(PASSWORD, 4).unwrap();
    let permissions = json!({"download":true,"accessAllLibraries":true,"accessAllTags":true,
        "accessExplicitContent":true,"librariesAccessible":[],"itemTagsSelected":[]});
    for (name, role, locked, seconds, done) in [
        ("first", "root", 0, duration + 0.2, true),
        ("second", "user", 0, 1.75, false),
        ("disabled", "user", 1, 0., false),
    ] {
        let id = storage::id();
        db.execute(
            "INSERT INTO users VALUES(?,?,?,1,?,?,?)",
            rusqlite::params![id, name, role, locked, permissions.to_string(), legacy],
        )
        .unwrap();
        if locked == 0 {
            db.execute("INSERT INTO mediaProgresses VALUES(?,?,?,0,'2026-01-02 00:00:00.000 +00:00','2026-01-02 00:00:01.123 +00:00',?,'b',?,'book')",
                rusqlite::params![id,seconds,done,done.then_some("2026-01-02 00:00:01.123 +00:00"),duration]).unwrap();
        }
    }
    let import = |preview| {
        s.import_abs(
            &source,
            "Shelf",
            Path::new("/books"),
            Path::new("audio"),
            preview,
        )
    };
    let c = s.connect().unwrap();
    let empty = || {
        assert_eq!(
            c.query_row("SELECT count(*) FROM users", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            0
        )
    };
    db.execute("UPDATE books SET duration=duration+0.2", [])
        .unwrap();
    let report = import(true).unwrap();
    assert_eq!(
        (report.total, report.enabled, report.places, report.finished),
        (3, 2, 2, 1)
    );
    empty();
    db.execute("UPDATE libraryItems SET isMissing=1", [])
        .unwrap();
    assert!(import(false).is_err());
    empty();
    db.execute("UPDATE libraryItems SET isMissing=0", [])
        .unwrap();
    db.execute("UPDATE users SET permissions=json_set(permissions,'$.accessAllTags',json('false')) WHERE username='second'",[]).unwrap();
    assert!(import(false).is_err());
    empty();
    db.execute("UPDATE users SET permissions=?", [permissions.to_string()])
        .unwrap();
    import(false).unwrap();
    assert!(import(false).is_err());
    let app = http::router(s.clone()).unwrap();
    for (name, pass) in [("disabled", PASSWORD), ("first", "wrong")] {
        call(
            &app,
            "POST",
            "/login",
            "",
            json!({"username":name,"password":pass}),
            401,
        )
        .await;
    }
    for (name, role, seconds, done) in [
        ("first", "root", duration + 0.2, true),
        ("second", "user", 1.75, false),
    ] {
        let token = login(&app, name).await;
        let me = call(&app, "GET", "/api/me", &token, Value::Null, 200).await;
        assert_eq!(me["type"], role);
        let p = &me["mediaProgress"][0];
        assert_eq!(p["currentTime"], seconds);
        assert_eq!(p["isFinished"], done);
        assert_eq!(p["finishedAt"].is_number(), done);
        assert_eq!(p["lastUpdate"], 1767312001123_i64);
        let session = play(&app, item, &token).await;
        assert_eq!(session["startTime"], seconds);
        if done {
            assert_eq!(p["progress"], 1.);
            for action in ["sync", "sync", "close"] {
                let url = format!("/api/session/{}/{action}", session["id"].as_str().unwrap());
                call(
                    &app,
                    "POST",
                    &url,
                    &token,
                    json!({"currentTime":seconds}),
                    200,
                )
                .await;
                let state = call(&app, "GET", "/api/me", &token, Value::Null, 200).await;
                let place = &state["mediaProgress"][0];
                assert_eq!(place["revision"], 1);
                assert_eq!(place["currentTime"], seconds);
                assert_eq!(place["isFinished"], true);
                assert!(place["finishedAt"].is_number());
            }
            let replay = play(&app, item, &token).await;
            let sync = format!("/api/session/{}/sync", replay["id"].as_str().unwrap());
            for (pos, expected) in [(1.5, false), (1.6, false)] {
                call(&app, "POST", &sync, &token, json!({"currentTime":pos}), 200).await;
                let check = call(&app, "GET", "/api/me", &token, Value::Null, 200).await;
                let place = &check["mediaProgress"][0];
                assert_eq!(place["currentTime"], pos);
                assert_eq!(place["isFinished"], expected);
                assert_eq!(place["finishedAt"].is_number(), expected);
            }
        }
        assert!(
            c.query_row(
                "SELECT hash LIKE '$argon2id$%' FROM users WHERE username=?",
                [name],
                |r| r.get::<_, bool>(0)
            )
            .unwrap()
        );
        login(&app, name).await;
    }
    assert_eq!(
        db.query_row("SELECT count(*) FROM users WHERE pash=?", [legacy], |r| r
            .get::<_, i64>(
            0
        ))
        .unwrap(),
        3
    );
}

#[tokio::test]
async fn listener_series_filters_apply_before_counts_and_paging() {
    let (_dir, s, root) = setup();
    for (name, tag) in [("Amber", 1), ("Blue", 2), ("Copper", 3), ("Delta", 4)] {
        mp3(&root.join(format!("{name}.mp3")), tag);
    }
    s.scan(false).unwrap();
    s.user("dev", PASSWORD, &["Shelf".into()], true).unwrap();
    let app = http::router(s.clone()).unwrap();
    let token = login(&app, "dev").await;
    let c = s.connect().unwrap();
    let lib: String = c
        .query_row("SELECT id FROM libraries", [], |r| r.get(0))
        .unwrap();
    let ids = catalog(&s);
    for (i, id) in ids.iter().enumerate() {
        let mut groups = vec![];
        if i == 0 || i == 2 {
            groups.push(json!({"id":"blue","name":"Blue","sequence":"1"}));
        }
        if i < 2 {
            groups.push(json!({"id":"red","name":"Red","sequence":if i==0 {"10"} else {"2"}}));
        }
        let data = json!({"series":groups,"author":if i==0 {"Robin"} else {"Sky"}});
        c.execute(
            "INSERT INTO metadata VALUES(?,?,'{}',1,1,'test',NULL,NULL)",
            rusqlite::params![id, data.to_string()],
        )
        .unwrap();
    }
    let get = async |query: &str, status| {
        call(
            &app,
            "GET",
            &format!("/api/libraries/{lib}/items?{query}"),
            &token,
            Value::Null,
            status,
        )
        .await
    };
    let page = get("filter=series.cmVk&sort=sequence&limit=1&page=0", 200).await;
    assert_eq!(page["total"], 2);
    assert_eq!(page["results"][0]["id"], ids[1]);
    let page = get("filter=series.cmVk&sort=sequence&limit=1&page=1", 200).await;
    assert_eq!(page["results"][0]["id"], ids[0]);
    assert_eq!(page["results"][0]["series"]["id"], "red");
    assert_eq!(
        page["results"][0]["media"]["metadata"]["series"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    let reverse = get("filter=series.cmVk&sort=sequence&desc=1", 200).await;
    assert_eq!(reverse["results"][0]["id"], ids[0]);
    assert_eq!(reverse["sortDesc"], true);
    let blue = get("filter=series.Ymx1ZQ%253D%253D", 200).await;
    assert_eq!(blue["total"], 2);
    assert!(
        blue["results"]
            .as_array()
            .unwrap()
            .iter()
            .all(|v| v["id"] == ids[0] || v["id"] == ids[2])
    );
    assert_eq!(get("filter=series.Ymx1ZQ&q=Sky", 200).await["total"], 1);
    assert_eq!(
        get("filter=series.bm8tc2VyaWVz", 200).await["results"][0]["id"],
        ids[3]
    );
    assert_eq!(get("filter=series.bWlzc2luZw==", 200).await["total"], 0);
    use base64::{Engine, engine::general_purpose::STANDARD};
    let author = page["results"][0]["media"]["metadata"]["authors"][0]["id"]
        .as_str()
        .unwrap();
    let robin = get(&format!("filter=authors.{}", STANDARD.encode(author)), 200).await;
    assert_eq!(robin["total"], 1);
    assert_eq!(robin["results"][0]["id"], ids[0]);
    c.execute(
        "INSERT INTO collections SELECT 'mine',id,'Favorites' FROM users WHERE username='dev'",
        [],
    )
    .unwrap();
    c.execute("INSERT INTO membership VALUES('mine',?,1)", [&ids[2]])
        .unwrap();
    let collection = "filter=collections.bWluZQ==";
    let mine = get(collection, 200).await;
    assert_eq!(mine["total"], 1);
    assert_eq!(mine["results"][0]["id"], ids[2]);
    s.user("other", PASSWORD, &["Shelf".into()], true).unwrap();
    let other = login(&app, "other").await;
    assert_eq!(
        call(
            &app,
            "GET",
            &format!("/api/libraries/{lib}/items?{collection}"),
            &other,
            Value::Null,
            200
        )
        .await["total"],
        0
    );
    get("filter=series.!!!", 400).await;
    assert_eq!(get("limit=1", 200).await["total"], 4);
}

#[tokio::test]
async fn distinct_recordings_and_shared_directories_respect_grants() {
    let (dir, s, root) = setup();
    let elsewhere = dir.path().join("elsewhere");
    fs::create_dir(&elsewhere).unwrap();
    s.library("Other", &elsewhere).unwrap();
    for (name, tag) in [("Amber", 1), ("Blue", 2)] {
        mp3(&root.join(format!("{name}.mp3")), tag);
    }
    s.scan(false).unwrap();
    s.user("dev", PASSWORD, &["Shelf".into()], true).unwrap();
    s.user("elsewhere", PASSWORD, &["Other".into()], true)
        .unwrap();
    let app = http::router(s.clone()).unwrap();
    let dev = login(&app, "dev").await;
    let guest = login(&app, "elsewhere").await;
    let c = s.connect().unwrap();
    let lib: String = c
        .query_row("SELECT id FROM libraries WHERE name='Shelf'", [], |r| {
            r.get(0)
        })
        .unwrap();
    c.execute(
        "INSERT INTO profiles VALUES(?,'River','Life story',x'ffd8ff',NULL)",
        [&lib],
    )
    .unwrap();
    c.execute(
        "INSERT INTO shelves VALUES('group',?,'Palette','',1)",
        [&lib],
    )
    .unwrap();
    for (i, id) in catalog(&s).iter().enumerate() {
        let data=json!({"author":"River","series":[{"id":"series","name":"Story","sequence":i.to_string()}]}).to_string();
        c.execute(
            "INSERT INTO metadata VALUES(?,?,'{}',1,1,'test',NULL,NULL)",
            rusqlite::params![id, data],
        )
        .unwrap();
        c.execute(
            "INSERT INTO shelf_books VALUES('group',?,?)",
            rusqlite::params![id, i as i64],
        )
        .unwrap();
    }
    let get =
        async |url: &str, t: &str, status| call(&app, "GET", url, t, Value::Null, status).await;
    for suffix in ["series", "collections"] {
        let path = format!("/api/libraries/{lib}/{suffix}");
        get(&path, &guest, 404).await;
        let rows = get(&path, &dev, 200).await;
        let books = rows["results"][0]["books"].as_array().unwrap();
        assert_eq!(books.len(), 2);
        let file = |i: usize| {
            books[i]["media"]["tracks"][0]["ino"]
                .as_str()
                .unwrap()
                .to_owned()
        };
        assert_ne!(file(0), file(1));
        let key = books[0]["id"].as_str().unwrap();
        get(&format!("/api/items/{key}/file/{}", file(1)), &dev, 404).await;
        get(&format!("/api/items/{key}/file/{}", file(0)), &dev, 200).await;
    }
    let index = format!("/api/libraries/{lib}/authors?limit=1&page=0");
    let rows = get(&index, &dev, 200).await;
    assert_eq!(rows["results"][0]["numBooks"], 2);
    let img = rows["results"][0]["imagePath"].as_str().unwrap();
    get(img, &guest, 404).await;
    get(img, &dev, 200).await;
    assert_eq!(
        get(&index.replace("page=0", "page=1"), &dev, 200).await["results"],
        json!([])
    );
    get("/api/collections/group", &guest, 404).await;
    get("/api/collections/group", &dev, 200).await;
}

fn web_analysis_form(page: &str, op: &str) -> String {
    let form = page
        .split("<form ")
        .skip(1)
        .filter_map(|s| s.split_once("</form>").map(|(form, _)| form))
        .find(|form| form.contains("name=\"analysis_revision\""))
        .expect("missing analysis controls");
    assert!(form.contains(&format!("name=\"op\" value=\"{op}\"")));
    let mut fields = form
        .split("<input type=\"hidden\" name=\"")
        .skip(1)
        .map(|field| {
            let (key, rest) = field.split_once("\" value=\"").unwrap();
            let (value, _) = rest.split_once('"').unwrap();
            format!("{key}={value}")
        })
        .collect::<Vec<_>>();
    if op != "start" {
        fields.push(format!("op={op}"));
    }
    fields.join("&")
}

#[tokio::test]
async fn browser_sign_in_cookie_scope_and_optimistic_progress() {
    let (_d, s, root) = setup();
    mp3(&root.join("Water.mp3"), 1);
    fixture::meadow(File::create(root.join("test.epub")).unwrap()).unwrap();
    s.scan(false).unwrap();
    s.user("dev", PASSWORD, &["Shelf".into()], true).unwrap();
    let app = http::router(s.clone()).unwrap();
    let visit = async |path: &str, cookie: &str, form: &str, origin: &str| {
        let mut r = Request::builder()
            .uri(path)
            .header("host", "localhost")
            .header("cookie", cookie);
        if !form.is_empty() {
            r = r
                .method("POST")
                .header("origin", origin)
                .header("content-type", "application/x-www-form-urlencoded");
        }
        let res = app
            .clone()
            .oneshot(r.body(Body::from(form.to_string())).unwrap())
            .await
            .unwrap();
        let status = res.status().as_u16();
        let token = res
            .headers()
            .get("set-cookie")
            .map(|v| v.to_str().unwrap().to_string())
            .unwrap_or_default();
        let body = to_bytes(res.into_body(), 2_000_000).await.unwrap();
        (status, token, String::from_utf8_lossy(&body).to_string())
    };
    let (_, ticket, html) = visit("/", "", "", "").await;
    let csrf = html
        .split("name=\"csrf\" value=\"")
        .nth(1)
        .unwrap()
        .split('"')
        .next()
        .unwrap();
    let form = format!("csrf={csrf}&username=dev&password={PASSWORD}");
    let ticket = ticket.split(';').next().unwrap();
    assert_eq!(
        visit("/web/sign-in", ticket, &form, "https://other.example")
            .await
            .0,
        403
    );
    let origin = "https://localhost";
    let (code, token, _) = visit("/web/sign-in", ticket, &form, origin).await;
    assert_eq!(code, 303);
    for field in ["Secure", "HttpOnly", "SameSite=Lax", "Path=/"] {
        assert!(token.contains(field));
    }
    let cookie = token.split(';').next().unwrap();
    assert_ne!(ticket, cookie);
    let db = s.connect().unwrap();
    db.execute_batch("INSERT INTO palettes VALUES('ink','Ink','','#191921 #ecedef #8fb9d0','manual');
            INSERT INTO preferences(user,mode,theme) SELECT id,'day','ink' FROM users WHERE username='dev';").unwrap();
    let mut previous = String::new();
    for (path, expected) in [("/library", 200), ("/book/unavailable", 404)] {
        let res = app
            .clone()
            .oneshot(
                Request::get(path)
                    .header("cookie", format!("{cookie}; __Host-pagehound-day=dark"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), expected);
        let policy = res.headers()["content-security-policy"]
            .to_str()
            .unwrap()
            .to_owned();
        assert!(!policy.contains("unsafe-inline"));
        let body = String::from_utf8(to_bytes(res.into_body(), 2_000_000).await.unwrap().to_vec())
            .unwrap();
        let head = body.split_once("</head>").unwrap().0;
        let nonce = head
            .split_once("nonce=\"")
            .unwrap()
            .1
            .split('"')
            .next()
            .unwrap();
        assert_ne!(nonce, previous);
        previous = nonce.to_owned();
        assert!(policy.contains(&format!("style-src 'self' 'nonce-{nonce}'")));
        assert!(head.contains("data-theme=\"dark\""));
        assert!(head.contains("--custom-bg:#191921"));
    }
    db.execute_batch("DELETE FROM preferences; DELETE FROM palettes;")
        .unwrap();
    let (_, _, html) = visit("/library", cookie, "", "").await;
    let csrf = html
        .split("data-csrf=\"")
        .nth(1)
        .unwrap()
        .split('"')
        .next()
        .unwrap();
    assert!(html.contains("Meadow"));
    assert_eq!(visit("/api/me", cookie, "", "").await.0, 401);
    let item = |kind: &str| {
        s.connect()
            .unwrap()
            .query_row("SELECT id FROM items WHERE kind=?", [kind], |r| {
                r.get::<_, String>(0)
            })
            .unwrap()
    };
    let audio = item("audio");
    let epub = item("epub");
    let range = app
        .clone()
        .oneshot(
            Request::get(format!("/web/audio/{audio}/1"))
                .header("cookie", cookie)
                .header("Range", "bytes=0-1")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(range.status(), 206);
    assert_eq!(
        visit(&format!("/edit/{audio}"), cookie, "", "").await.0,
        403
    );
    let (status, _, reader) = visit(&format!("/read/{epub}"), cookie, "", "").await;
    assert_eq!(status, 200);
    assert!(reader.contains(r#"type="range" min="10" max="32" step="1""#));
    assert!(reader.contains(r#"aria-label="Smaller text""#));
    for face in ["serif", "sans", "literata", "atkinson", "book"] {
        assert!(reader.contains(&format!(r#"name="face" value="{face}""#)));
    }
    let css = visit("/library.css", "", "", "").await.2;
    let license = visit("/font-license", "", "", "").await.2;
    for name in ["Literata", "Atkinson Hyperlegible Next"] {
        assert!(license.contains(name));
        assert!(css.contains(name));
    }
    for name in ["literata", "atkinson", "literata-italic", "atkinson-italic"] {
        let path = format!("/{name}.woff2");
        assert!(css.contains(&format!("url({path})")));
        let font = app
            .clone()
            .oneshot(Request::get(path).body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(font.status(), 200);
        assert_eq!(font.headers()["content-type"], "font/woff2");
        assert!(
            to_bytes(font.into_body(), 1_000_000)
                .await
                .unwrap()
                .starts_with(b"wOF2")
        );
    }
    for (id, place) in [(&audio, "seconds=2"), (&epub, "spine=0&paragraph=1")] {
        let save = format!("item={id}&base=0&{place}");
        assert_ne!(visit("/web/position", cookie, &save, origin).await.0, 200);
        let save = format!("{save}&csrf={csrf}");
        let (code, _, rev) = visit("/web/position", cookie, &save, origin).await;
        assert_eq!((code, rev.as_str()), (200, "1"));
        assert_eq!(visit("/web/position", cookie, &save, origin).await.0, 409);
    }
    let create = format!("csrf={csrf}&op=create&label=Autumn");
    assert_eq!(visit("/web/change", cookie, &create, origin).await.0, 303);
    assert!(
        visit("/collections", cookie, "", "")
            .await
            .2
            .contains("Autumn")
    );
    // Reader settings are private; installation and shared jobs are gated on every request.
    for path in ["/admin", "/themes", "/epub"] {
        assert_eq!(visit(path, cookie, "", "").await.0, 403, "{path}");
    }
    let change = async |url: &str, form: &str| {
        visit(url, cookie, &format!("csrf={csrf}&{form}"), origin)
            .await
            .0
    };
    assert_eq!(
        visit(&format!("/covers/{audio}"), cookie, "", "").await.0,
        403
    );
    assert_eq!(
        change(
            "/web/art/search",
            &format!("kind=covers&item={audio}&source=open&query=test")
        )
        .await,
        403
    );
    assert_eq!(
        change(
            "/web/art/save",
            &format!("kind=covers&item={audio}&revision=0&nonce=")
        )
        .await,
        403
    );
    let join = format!("op=join&item={epub}&key={audio}");
    assert_eq!(change("/web/change", &join).await, 403);
    assert_eq!(
        change("/web/settings", "page=general&name=Reader").await,
        403
    );
    let settings = visit("/settings", cookie, "", "").await.2;
    let reading = settings
        .split("name=\"readingRevision\" value=\"")
        .nth(1)
        .unwrap()
        .split('"')
        .next()
        .unwrap();
    assert_eq!(
        change(
            "/web/settings",
            &format!("page=personal&mode=day&follow=apart&highlight=on&readingRevision={reading}")
        )
        .await,
        303
    );
    assert!(
        visit("/settings", cookie, "", "")
            .await
            .2
            .contains("data-mode=\"day\"")
    );
    // Quick appearance edits must not reset the reader's sync or highlighting policy.
    let page = visit(&format!("/book/{audio}"), cookie, "", "").await.2;
    for (name, excluded) in [("theme", "mode"), ("mode", "theme")] {
        assert!(page.contains(&format!(r#"aria-controls="{name}-picker""#)));
        let dialog = page
            .split_once(&format!(r#"id="{name}-picker""#))
            .unwrap()
            .1
            .split_once("</dialog>")
            .unwrap()
            .0;
        assert!(dialog.contains(&format!(r#"name="{name}""#)));
        assert!(!dialog.contains(&format!(r#"name="{excluded}""#)));
    }
    let search = page
        .split_once(r#"<details class="quicksearch">"#)
        .unwrap()
        .1
        .split_once("</details>")
        .unwrap()
        .0;
    assert!(search.contains(r#"id="find""#) && search.contains(r#"role="search""#));
    assert_eq!(change("/web/settings", "page=appearance").await, 400);
    for (field, mode, theme) in [
        ("theme=paper", "day", "paper"),
        ("mode=light", "light", "paper"),
        ("theme=", "light", ""),
    ] {
        assert_eq!(
            change("/web/settings", &format!("page=appearance&{field}")).await,
            200
        );
        assert!(s.connect().unwrap().prepare("SELECT 1 FROM preferences WHERE mode=? AND theme=? AND follow='apart' AND highlight=1").unwrap().exists([mode,theme]).unwrap());
    }
    assert_eq!(
        change("/web/settings", "page=appearance&mode=light&theme=missing").await,
        400
    );
    assert_eq!(
        change("/web/settings", "page=appearance&mode=bogus&theme=paper").await,
        400
    );
    assert_eq!(
        change("/web/settings", "page=appearance&mode=dark&theme=paper").await,
        200
    );
    assert!(s.connect().unwrap().prepare("SELECT 1 FROM preferences WHERE mode='dark' AND theme='paper' AND follow='apart' AND highlight=1").unwrap().exists([]).unwrap());
    s.connect()
        .unwrap()
        .execute(
            "INSERT INTO palettes VALUES('forest','Forest','','#101e17 #fefefe #aaffaa','fixture')",
            [],
        )
        .unwrap();
    assert_eq!(
        change("/web/settings", "page=appearance&theme=paper&night=forest").await,
        200
    );
    assert_eq!(
        change("/web/settings", "page=appearance&mode=day").await,
        200
    );
    assert_eq!(
        change("/web/settings", "page=appearance&theme=&night=unknown").await,
        400
    );
    assert_eq!(
        change("/web/settings", "page=reading&follow=apart&highlight=on").await,
        303
    );
    let account = visit("/settings", cookie, "", "").await.2;
    for token in [
        r#"data-night="forest""#,
        r#"data-mode="day""#,
        r#"data-theme-id="paper""#,
        r#"data-auto="Light""#,
    ] {
        assert!(account.contains(token))
    }
    assert!(!account.contains("Install theme"));
    let mark = format!("op=bookmark&item={audio}&seconds=1.5");
    assert_eq!(change("/web/change", &mark).await, 303);
    let db = s.connect().unwrap();
    let mark_id = db
        .query_row("SELECT id FROM marks", [], |r| r.get::<_, String>(0))
        .unwrap();
    for op in ["unmark", "restore", "unmark"] {
        assert_eq!(
            change(
                "/web/change",
                &format!("op={op}&item={audio}&key={mark_id}")
            )
            .await,
            303
        );
    }
    db.execute("UPDATE removed_marks SET until=0", []).unwrap();
    assert_eq!(
        change(
            "/web/change",
            &format!("op=restore&item={audio}&key={mark_id}")
        )
        .await,
        409
    );
    assert_eq!(change("/web/change", &mark).await, 303);
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM marks WHERE id NOT IN (SELECT id FROM removed_marks)",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        1
    );
    let first = db
        .query_row("SELECT id FROM marks", [], |r| r.get::<_, String>(0))
        .unwrap();
    assert_eq!(
        change(
            "/web/change",
            &format!("op=bookmark&item={epub}&spine=1&paragraph=2")
        )
        .await,
        303
    );
    let (status, _, reused) = visit(
        "/web/change",
        cookie,
        &format!("csrf={csrf}&{mark}&inline=true"),
        origin,
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(reused, first);
    db.execute("UPDATE users SET role='admin' WHERE username='dev'", [])
        .unwrap();
    assert_eq!(change("/web/settings", "page=remove&id=forest").await, 303);
    assert_eq!(
        change(
            "/web/settings",
            "page=reading&theme=forest&night=forest&follow=apart&highlight=on"
        )
        .await,
        303
    );
    assert!(
        visit("/settings", cookie, "", "")
            .await
            .2
            .contains(r#"data-night="""#)
    );
    assert_eq!(
        change("/web/settings", "page=appearance&theme=paper&night=same").await,
        200
    );
    assert!(
        visit("/settings", cookie, "", "")
            .await
            .2
            .contains(r#"data-night="same""#)
    );
    assert_eq!(change("/web/change", &join).await, 303);
    assert!(
        visit(&format!("/covers/{audio}"), cookie, "", "")
            .await
            .2
            .contains(&format!("/covers/{epub}"))
    );
    assert_eq!(
        change(
            "/web/art/save",
            &format!("kind=covers&item={audio}&revision=0&nonce=missing")
        )
        .await,
        409
    );
    let both = visit("/library?format=both", cookie, "", "").await;
    assert_eq!(both.0, 200);
    assert_eq!(both.2.matches("class=\"tile\"").count(), 1);
    // A stack counts a paired work once. Stars are private and independent of progress.
    let group: String = db
        .query_row("SELECT id FROM collections WHERE name='Autumn'", [], |r| {
            r.get(0)
        })
        .unwrap();
    for id in [&audio, &epub] {
        assert_eq!(
            change("/web/change", &format!("op=add&key={group}&item={id}")).await,
            303
        );
    }
    let stacks = visit("/collections", cookie, "", "").await.2;
    assert!(stacks.contains(r#"data-size="1""#) && stacks.contains("1 book"));
    assert!(stacks.contains(&format!("/web/cover/{epub}")));
    let player = visit(&format!("/listen/{audio}"), cookie, "", "").await.2;
    assert!(player.contains("seektrack"));
    for invalid in ["0", "6", "-1"] {
        assert_eq!(
            change(
                "/web/change",
                &format!("op=rate&item={audio}&stars={invalid}")
            )
            .await,
            400
        );
    }
    assert_eq!(
        change(
            "/web/change",
            &format!("op=rate&item={audio}&stars=4&inline=true")
        )
        .await,
        200
    );
    assert_eq!(
        db.query_row("SELECT count(*) FROM ratings WHERE stars=4", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        2
    );
    s.user("other-reader", PASSWORD, &["Shelf".into()], false)
        .unwrap();
    let (_, ticket, login) = visit("/", "", "", "").await;
    let login_key = login
        .split(r#"name="csrf" value=""#)
        .nth(1)
        .unwrap()
        .split('"')
        .next()
        .unwrap();
    let (status, session, _) = visit(
        "/web/sign-in",
        ticket.split(';').next().unwrap(),
        &format!("csrf={login_key}&username=other-reader&password={PASSWORD}"),
        origin,
    )
    .await;
    assert_eq!(status, 303);
    let other_reader = session.split(';').next().unwrap();
    let private = visit(&format!("/book/{epub}"), other_reader, "", "").await;
    assert_eq!(private.0, 200);
    assert!(
        !private
            .2
            .contains(r#"title="Rate 4 stars" aria-pressed="true""#)
    );
    assert!(
        !visit("/collections", other_reader, "", "")
            .await
            .2
            .contains("Autumn")
    );
    let rated = visit(&format!("/book/{epub}"), cookie, "", "").await.2;
    assert!(rated.contains(r#"title="Rate 4 stars" aria-pressed="true""#));
    let other_key = private
        .2
        .split("data-csrf=\"")
        .nth(1)
        .unwrap()
        .split('"')
        .next()
        .unwrap();
    let finish_url = format!("/book/{audio}?notice=finished");
    let prompt = async || {
        visit(&finish_url, other_reader, "", "")
            .await
            .2
            .contains("id=\"finished\"")
    };
    assert!(!prompt().await);
    assert_eq!(
        visit(
            "/web/position",
            other_reader,
            &format!("csrf={other_key}&op=finish&item={audio}&base=0"),
            origin
        )
        .await
        .0,
        200
    );
    assert!(prompt().await);
    assert_eq!(
        visit(
            "/web/change",
            other_reader,
            &format!("csrf={other_key}&op=rate&item={epub}&stars=5"),
            origin
        )
        .await
        .0,
        303
    );
    assert!(!prompt().await);
    assert_eq!(
        visit(
            "/web/change",
            other_reader,
            &format!("csrf={other_key}&op=unrate&item={audio}"),
            origin
        )
        .await
        .0,
        303
    );
    assert_eq!(
        change("/web/change", &format!("op=unrate&item={epub}")).await,
        303
    );
    assert_eq!(
        db.query_row("SELECT count(*) FROM ratings", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        0
    );
    assert_eq!(
        db.query_row("SELECT revision FROM places WHERE item=? AND user=(SELECT id FROM users WHERE username='dev')", [&audio], |r| {
            r.get::<_, i64>(0)
        })
        .unwrap(),
        1
    );
    for view in [
        "general",
        "library",
        "analysis",
        "conversion",
        "themes",
        "permissions",
    ] {
        assert_eq!(
            visit(&format!("/admin?view={view}"), cookie, "", "")
                .await
                .0,
            200
        );
    }
    let controls = async |job: &str, op: &str| {
        let path = if op == "start" {
            format!("/book/{audio}")
        } else {
            format!("/activity?job={job}")
        };
        web_analysis_form(&visit(&path, cookie, "", "").await.2, op)
    };
    let submit = async |form: &str| visit("/web/work", cookie, form, origin).await.0;
    let start = controls("", "start").await;
    assert_eq!(submit(&start).await, 303);
    assert_eq!(submit(&start).await, 409);
    let id = db
        .query_row("SELECT id FROM work WHERE kind='align'", [], |r| {
            r.get::<_, String>(0)
        })
        .unwrap();
    for op in ["pause", "resume"] {
        assert_eq!(submit(&controls(&id, op).await).await, 303);
    }
    // A failed recognition keeps the checkpoint, even when the job is retried.
    db.execute(
        "UPDATE work SET state='failed',progress=66,cursor=1,note='private diagnostic /private/model.bin' WHERE id=?",
        [&id],
    )
    .unwrap();
    for path in [format!("/book/{audio}"), format!("/activity?job={id}")] {
        let failure = visit(&path, cookie, "", "").await.2;
        assert!(failure.contains("Needs attention") && failure.contains("Retry"));
        assert_eq!(failure.matches(r#"name="op" value="resume""#).count(), 1);
        assert!(!failure.contains("private diagnostic"));
        assert!(failure.contains(&id) && !failure.contains("Analyze again"));
        assert!(failure.contains(&format!("{id}-failed")) && failure.contains("66%"));
    }
    assert_eq!(submit(&controls(&id, "resume").await).await, 303);
    assert!(
        db.prepare("SELECT 1 FROM work WHERE id=? AND state='queued' AND cursor=1 AND progress=66")
            .unwrap()
            .exists([&id])
            .unwrap()
    );
    db.execute("UPDATE work SET state='mismatch' WHERE id=?", [&id])
        .unwrap();
    for path in [format!("/book/{audio}"), format!("/activity?job={id}")] {
        let mismatch = visit(&path, cookie, "", "").await.2;
        assert_eq!(mismatch.matches("Analyze again").count(), 1);
        assert!(!mismatch.contains("Retry"));
    }
    // A fresh attempt must not destroy a working alignment, even on cancel.
    db.execute("UPDATE work SET state='ready' WHERE id=?", [&id])
        .unwrap();
    db.execute("INSERT INTO cues VALUES(?,2000,0,1)", [&id])
        .unwrap();
    for path in [format!("/book/{audio}"), format!("/activity?job={id}")] {
        assert!(
            visit(&path, cookie, "", "")
                .await
                .2
                .contains("Analyze again")
        );
    }
    let start = controls("", "start").await;
    assert_eq!(submit(&start).await, 303);
    assert_eq!(submit(&start).await, 409);
    let fresh: String = db
        .query_row("SELECT id FROM work WHERE state='queued'", [], |r| r.get(0))
        .unwrap();
    assert_ne!(fresh, id);
    assert_eq!(submit(&controls(&fresh, "cancel").await).await, 303);
    assert!(
        db.prepare(
            "SELECT 1 FROM cues c JOIN work w ON w.id=c.job WHERE w.state='ready' AND c.job=?"
        )
        .unwrap()
        .exists([&id])
        .unwrap()
    );
    assert_eq!(submit(&controls("", "start").await).await, 303);
    let id: String = db
        .query_row("SELECT id FROM work WHERE state='queued'", [], |r| r.get(0))
        .unwrap();
    db.execute(
        "UPDATE work SET state='running',claim='active' WHERE id=?",
        [&id],
    )
    .unwrap();
    assert_eq!(
        change("/web/change", &format!("op=split&item={audio}&key={epub}")).await,
        303
    );
    assert!(
        db.prepare("SELECT 1 FROM work WHERE state='canceled' AND claim=''")
            .unwrap()
            .exists([])
            .unwrap()
    );
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM places JOIN reading USING(user) WHERE seconds=2 AND paragraph=1",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        1
    );
    db.execute(
        "INSERT OR REPLACE INTO server_options VALUES('registration','legacy')",
        [],
    )
    .unwrap();
    assert!(!visit("/", "", "", "").await.2.contains("Create account"));
    assert_eq!(visit("/register", "", "", "").await.0, 404);
    assert_eq!(
        visit("/register", cookie, &format!("csrf={csrf}"), origin)
            .await
            .0,
        404
    );
    let close = format!("csrf={csrf}");
    assert_eq!(visit("/web/sign-out", cookie, &close, origin).await.0, 303);
    assert_eq!(
        visit(&format!("/web/audio/{audio}/1"), cookie, "", "")
            .await
            .0,
        401
    );
    assert!(!visit("/library", cookie, "", "").await.2.contains("Meadow"));
}

#[tokio::test]
async fn managed_books_are_private_atomic_and_survive_scans_and_restore() {
    use sha2::{Digest, Sha256};
    let (temp, s, root) = setup();
    let path = root.join("Water.mp3");
    mp3(&path, 1);
    s.scan(false).unwrap();
    let original = catalog(&s)[0].clone();
    s.user("dev", PASSWORD, &["Shelf".into()], true).unwrap();
    let app = http::router(s.clone()).unwrap();
    let db = s.connect().unwrap();
    let lib: String = db
        .query_row("SELECT id FROM libraries", [], |r| r.get(0))
        .unwrap();
    let raw = format!("{}{}", storage::id(), storage::id());
    let cookie = format!("__Host-pagehound={raw}");
    let csrf = format!("{:x}", Sha256::digest(format!("form:{raw}")));
    let login = |db: &rusqlite::Connection| {
        db.execute(
            "INSERT INTO logins SELECT 'browser',id,?,'r',9999999999999,9999999999999 FROM users",
            [format!("web:{:x}", Sha256::digest(&raw))],
        )
        .unwrap();
    };
    login(&db);
    let post = async |path: &str, data: Vec<u8>, expected: u16| {
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!("/web/uploads{path}"))
                    .method("POST")
                    .header("host", "localhost")
                    .header("origin", "https://localhost")
                    .header("cookie", &cookie)
                    .header("x-pagehound-csrf", &csrf)
                    .header(
                        "content-type",
                        if path.contains("chunk") {
                            "application/octet-stream"
                        } else {
                            "application/json"
                        },
                    )
                    .body(Body::from(data))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status().as_u16(), expected, "{path}");
        serde_json::from_slice::<Value>(&to_bytes(res.into_body(), 100000).await.unwrap())
            .unwrap_or(Value::Null)
    };
    let start = async |name: &str, n: usize, expected: u16| {
        let data = json!({"library":lib,"files":[{"name":name,"size":n}]})
            .to_string()
            .into_bytes();
        let response = post("", data, expected).await;
        format!("/{}", response["id"].as_str().unwrap_or_default())
    };
    start("Secret.mp3", 30, 403).await;
    db.execute(
        "INSERT INTO user_permissions(user,upload) SELECT id,1 FROM users",
        [],
    )
    .unwrap();
    start("../wrong.mp3", 2, 400).await;
    start("too-big.epub", 129 << 20, 400).await;
    let draft = start("broken.epub", 4, 200).await;
    start("busy.epub", 4, 429).await;
    post(&format!("{draft}/chunk/1"), vec![1; 4], 409).await;
    post(&format!("{draft}/chunk/0"), vec![1; 4], 204).await;
    post(&format!("{draft}/check"), vec![], 422).await;
    post(&format!("{draft}/cancel"), vec![], 204).await;
    assert_eq!(fs::read_dir(s.0.join("uploads")).unwrap().count(), 0);
    let audio = fs::read(&path).unwrap();
    let check = async |name: &str, bytes: &[u8]| {
        let d = start(name, bytes.len(), 200).await;
        for (i, part) in bytes.chunks(8 << 20).enumerate() {
            post(&format!("{d}/chunk/{}", i * (8 << 20)), part.to_vec(), 204).await;
        }
        post(&format!("{d}/check"), vec![], 200).await;
        d
    };
    let publish = async |d: &str, expected: u16, restoring: bool| {
        post(
            &format!("{d}/publish"),
            json!({"title":"Meadow","author":"Ann Author","restoring":restoring})
                .to_string()
                .into_bytes(),
            expected,
        )
        .await
    };
    let dup = start("Ocean.mp3", audio.len(), 200).await;
    post(&format!("{dup}/chunk/0"), audio.clone(), 204).await;
    post(&format!("{dup}/check"), vec![], 409).await;
    post(&format!("{dup}/cancel"), vec![], 204).await;
    db.execute("UPDATE items SET active=2", []).unwrap();
    db.execute(
        r#"INSERT INTO metadata(item,data,original,revision,updated,source)
            SELECT id,'{"title":"Meadow","author":"Ann Author"}','{}',1,1,'Manual' FROM items"#,
        [],
    )
    .unwrap();
    let d = check("Ocean.mp3", &audio).await;
    let review = post(&format!("{d}/check"), vec![], 200).await;
    assert_eq!(review["restoring"], true);
    assert_eq!(review["title"], "Meadow");
    assert_eq!(review["author"], "Ann Author");
    publish(&d, 409, false).await;
    db.execute(
        "INSERT INTO marks SELECT 'bookmark',id,?,'Bookmark',2,0,0,1 FROM users",
        [&original],
    )
    .unwrap();
    db.execute("UPDATE user_permissions SET upload=0", [])
        .unwrap();
    publish(&d, 403, true).await;
    db.execute("UPDATE user_permissions SET upload=1", [])
        .unwrap();
    assert_eq!(publish(&d, 200, true).await["item"], original);
    let ep = temp.path().join("story.epub");
    // Nine image-only spine entries precede the readable chapter.
    use std::io::{Read, Write};
    let mut original_epub = std::io::Cursor::new(Vec::new());
    fixture::meadow(&mut original_epub).unwrap();
    let mut input = zip::ZipArchive::new(original_epub).unwrap();
    let mut output = zip::ZipWriter::new(File::create(&ep).unwrap());
    let opts =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    for i in 0..input.len() {
        let mut entry = input.by_index(i).unwrap();
        output.start_file(entry.name().unwrap(), opts).unwrap();
        let mut body = String::new();
        entry.read_to_string(&mut body).unwrap();
        if entry.name().unwrap() == "EPUB/package.opf" {
            body=body.replace("<manifest>",r#"<manifest><item id="front" href="front.xhtml" media-type="application/xhtml+xml"/>"#)
               .replace(r#"<itemref idref="nav" linear="no"/>"#,&r#"<itemref idref="front"/>"#.repeat(9));
        }
        output.write_all(body.as_bytes()).unwrap();
    }
    output.start_file("EPUB/front.xhtml", opts).unwrap();
    output
        .write_all(b"<html><body><img/></body></html>")
        .unwrap();
    output.finish().unwrap();
    let d = check("Story.epub", &fs::read(&ep).unwrap()).await;
    let epub = publish(&d, 200, false).await["item"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(
        db.prepare("SELECT 1 FROM pairs WHERE ebook=? AND audio=?")
            .unwrap()
            .exists(rusqlite::params![epub, original])
            .unwrap()
    );
    fs::copy(&ep, root.join("Back.epub")).unwrap();
    let report = s.scan(false).unwrap();
    assert_eq!((report.skipped, report.unchanged), (0, 0));
    assert_eq!(catalog(&s).len(), 2);
    // Multiple tracks are inspected, sorted, then streamed in the same
    // order before and after restore. Include a file crossing chunk boundaries.
    let mut long = audio.repeat(120);
    *long.last_mut().unwrap() = 4;
    let mut short = audio.clone();
    *short.last_mut().unwrap() = 3;
    let manifest = json!({"library":lib,"files":[{"name":"02 Lake.mp3","size":long.len()},{"name":"01 Lake.mp3","size":short.len()}]});
    let id = post("", manifest.to_string().into_bytes(), 200).await["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let mut offset = 0;
    for file in [&long, &short] {
        for part in file.chunks(8 << 20) {
            post(&format!("/{id}/chunk/{offset}"), part.to_vec(), 204).await;
            offset += part.len();
        }
    }
    let preview = post(&format!("/{id}/check"), vec![], 200).await;
    assert_eq!(preview["files"], json!(["01 Lake.mp3", "02 Lake.mp3"]));
    let pair = publish(&format!("/{id}"), 200, false).await["item"]
        .as_str()
        .unwrap()
        .to_owned();
    let backup = temp.path().join("upload.age");
    s.backup(&backup, PASSWORD.into()).unwrap();
    let other = Store::new(&temp.path().join("restore"), true).unwrap();
    other.restore(&backup, PASSWORD.into()).unwrap();
    let from = other.0.clone();
    let moved = temp.path().join("relocated");
    fs::rename(from, &moved).unwrap();
    let other = Store::new(&moved, false).unwrap();
    let pending = other.0.join("uploads/.book-incomplete");
    fs::create_dir(&pending).unwrap();
    File::create(pending.join(".pending")).unwrap();
    let restored = http::router(other.clone()).unwrap();
    storage::uploads::cleanup(&other, &other.connect().unwrap()).unwrap();
    assert!(!pending.exists());
    let c = other.connect().unwrap();
    login(&c);
    assert!(
        c.prepare("SELECT 1 FROM marks WHERE item=?")
            .unwrap()
            .exists([&original])
            .unwrap()
    );
    for router in [&app, &restored] {
        for (index, expected) in [(1, &short), (2, &long)] {
            let res = router
                .clone()
                .oneshot(
                    Request::builder()
                        .uri(format!("/web/audio/{pair}/{index}"))
                        .header("cookie", &cookie)
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(res.status().as_u16(), 200);
            assert_eq!(
                to_bytes(res.into_body(), 10 << 20).await.unwrap().as_ref(),
                expected.as_slice()
            );
        }
        for path in [format!("/web/audio/{original}/1"), format!("/read/{epub}")] {
            let res = router
                .clone()
                .oneshot(
                    Request::builder()
                        .uri(&path)
                        .header("cookie", &cookie)
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(res.status().as_u16(), 200, "{path}");
            let data = to_bytes(res.into_body(), 2_000_000).await.unwrap();
            if path.starts_with("/web/audio") {
                assert_eq!(data.as_ref(), audio.as_slice());
            } else {
                assert!(
                    String::from_utf8_lossy(&data).contains(
                        include_str!("../../analysis/fixtures/meadow.txt")
                            .lines()
                            .next()
                            .unwrap()
                    )
                )
            }
        }
    }
}
#[test]
fn command_line_role_changes_protect_owner_and_revoke_sessions() {
    let (_d, s, _) = setup();
    let c = s.connect().unwrap();
    c.execute_batch("INSERT INTO users VALUES('1','first','fake',1,1,'user'),('2','second','fake',1,1,'user'),('3','third','fake',0,1,'user');").unwrap();
    s.disable("third").unwrap();
    s.promote("first").unwrap();
    assert!(s.disable("first").is_err());
    c.execute_batch(include_str!("http/web/schema.sql"))
        .unwrap();
    c.execute_batch("INSERT INTO managers VALUES('2');INSERT INTO user_permissions(user,invite) VALUES('2',1);INSERT INTO logins VALUES('session','2','a','r',1234,1234)").unwrap();
    s.promote("second").unwrap();
    for table in ["managers", "user_permissions", "logins"] {
        assert!(
            !c.prepare(&format!("SELECT 1 FROM {table}"))
                .unwrap()
                .exists([])
                .unwrap()
        );
    }
    c.execute("UPDATE users SET role='root' WHERE id='1'", [])
        .unwrap();
    assert!(s.disable("first").is_err());
    s.disable("second").unwrap();
}

mod native;
