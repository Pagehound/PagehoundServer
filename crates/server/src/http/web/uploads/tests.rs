use super::*;
use axum::{
    body::{Body, to_bytes},
    http::Request,
};
use std::io::Cursor;
use tower::ServiceExt;

struct Library {
    _dir: TempDir,
    store: Store,
    c: Connection,
    app: Router,
    private: String,
}
const SHARED: &str = "shelf";
fn audio(n: u8) -> Vec<u8> {
    let mut frame = [0; 417];
    frame[..4].copy_from_slice(&[0xff, 0xfb, 0x90, 0]);
    let mut data = frame.repeat(180);
    *data.last_mut().unwrap() = n;
    data
}
fn ebook() -> Vec<u8> {
    epub_with("")
}
fn epub_with(extra: &str) -> Vec<u8> {
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let opf = format!(
        r#"<package xmlns="http://www.idpf.org/2007/opf" version="3.0">
        <metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:title>Meadow</dc:title>
        <dc:creator>Ann Author</dc:creator><dc:language>en</dc:language>{extra}</metadata>
        <manifest><item id="text" href="chapter.xhtml" media-type="application/xhtml+xml"/></manifest>
        <spine><itemref idref="text"/></spine></package>"#
    );
    for (name, body) in [
        ("mimetype", "application/epub+zip"),
        (
            "META-INF/container.xml",
            r#"<container><rootfiles><rootfile full-path="package.opf"/></rootfiles></container>"#,
        ),
        ("package.opf", &opf),
        (
            "chapter.xhtml",
            r#"<html xmlns="http://www.w3.org/1999/xhtml"><body><p>The river wound through the meadow.</p></body></html>"#,
        ),
    ] {
        zip.start_file(
            name,
            zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored),
        )
        .unwrap();
        zip.write_all(body.as_bytes()).unwrap();
    }
    zip.finish().unwrap().into_inner()
}
fn title(lib: &str) -> Value {
    json!({"library":lib,"title":"Meadow","author":"Ann Author","restoring":false})
}
fn publish_request(v: &Value, action: &str) -> Value {
    json!({"decisionId":v["decisionId"],"operationId":id(),"library":v["library"],"action":action,
        "title":v["title"],"author":v["author"],"restoring":v["restoring"]})
}
impl Library {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(&dir.path().join("state"), true).unwrap();
        store.init().unwrap();
        let app = crate::http::router(store.clone()).unwrap();
        let c = store.connect().unwrap();
        c.execute_batch(
            "
            INSERT INTO libraries VALUES('shelf','Household','/fictional-shelf');
            INSERT INTO users(id,username,hash,download) VALUES('a','Alice','',1),('b','Bob','',1);
            INSERT INTO grants VALUES('a','shelf'),('b','shelf');
            INSERT INTO user_permissions(user,upload) VALUES('a',1),('b',1);
            UPDATE library_policy SET enabled=1;",
        )
        .unwrap();
        for (key, user) in [
            ("alice", "a"),
            ("alice-elsewhere", "a"),
            ("bob", "b"),
            ("legacy", "a"),
        ] {
            c.execute(
                "INSERT INTO logins VALUES(?1,?2,?3,?1,?4,?4)",
                params![key, user, digest(key), now() + HOUR],
            )
            .unwrap();
            c.execute("INSERT INTO native_devices VALUES(?)", [key])
                .unwrap();
            if key != "legacy" {
                c.execute("INSERT INTO private_sessions VALUES(?)", [key])
                    .unwrap();
            }
        }
        let private = libraries::own(&c, "a").unwrap();
        Self {
            _dir: dir,
            store,
            c,
            app,
            private,
        }
    }
    fn number(&self, sql: &str) -> i64 {
        self.c.query_row(sql, [], |r| r.get(0)).unwrap()
    }
    async fn request(&self, login: &str, path: &str, data: Vec<u8>, status: u16) -> Value {
        let r = self
            .app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/v1/uploads{path}"))
                    .header("authorization", format!("Bearer {login}"))
                    .header(
                        "content-type",
                        if path.contains("/chunk/") {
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
        let code = r.status();
        let bytes = to_bytes(r.into_body(), 1 << 20).await.unwrap();
        assert_eq!(code, status, "{path}: {}", String::from_utf8_lossy(&bytes));
        serde_json::from_slice(&bytes).unwrap_or_default()
    }
    async fn post(&self, login: &str, key: &str, op: &str, body: Value, status: u16) -> Value {
        self.request(
            login,
            &format!("/{key}/{op}"),
            body.to_string().into_bytes(),
            status,
        )
        .await
    }
    async fn begin(&self, login: &str, library: &str, bytes: &[u8], status: u16) -> String {
        let name = if bytes.starts_with(b"PK") {
            "Personal book.epub"
        } else {
            "Recording list.mp3"
        };
        let manifest = json!({"library":library,"files":[{"name":name,"size":bytes.len()}]});
        self.request(login, "", manifest.to_string().into_bytes(), status)
            .await["id"]
            .as_str()
            .unwrap_or_default()
            .into()
    }
    async fn stage(&self, login: &str, library: &str, bytes: Vec<u8>) -> String {
        let key = self.begin(login, library, &bytes, 200).await;
        self.request(login, &format!("/{key}/chunk/0"), bytes, 204)
            .await;
        self.post(login, &key, "check", Value::Null, 200).await;
        key
    }
    async fn review(&self, login: &str, key: &str, library: &str) -> Value {
        self.post(login, key, "review", title(library), 200).await
    }
    async fn add(&self, login: &str, library: &str, bytes: Vec<u8>) -> Value {
        let key = self.stage(login, library, bytes).await;
        let v = self.review(login, &key, library).await;
        let action = if library == SHARED {
            "publish"
        } else {
            "keep_private"
        };
        self.post(login, &key, "publish", publish_request(&v, action), 200)
            .await
    }
}

#[tokio::test]
async fn private_choice_survives_changed_or_revoked_match_double_tap_and_restart() {
    let mut p = Library::new();
    let shared = p.add("bob", SHARED, audio(1)).await;
    let key = p.stage("alice", &p.private, ebook()).await;
    p.post("alice-elsewhere", &key, "review", title(&p.private), 404)
        .await;
    p.post("alice", &key, "publish", title(&p.private), 409)
        .await;
    let mut info = title(&p.private);
    info["author"] = json!("Someone Else");
    let other = p.post("alice", &key, "review", info, 200).await;
    assert!(other["match"].is_null());
    let v = p.review("alice", &key, &p.private).await;
    assert_eq!(v["match"]["item"], shared["item"]);
    assert_eq!(v["match"]["duplicate"], false);
    p.post(
        "alice",
        &key,
        "publish",
        publish_request(&other, "keep_private"),
        409,
    )
    .await;
    let mut bad = publish_request(&v, "share");
    bad["title"] = json!("New book");
    p.post("alice", &key, "publish", bad, 409).await;
    p.post(
        "alice",
        &key,
        "publish",
        publish_request(&v, "publish"),
        409,
    )
    .await;
    p.c.execute(
        "UPDATE items SET title='Different' WHERE library='shelf'",
        [],
    )
    .unwrap();
    p.post("alice", &key, "publish", publish_request(&v, "share"), 409)
        .await;
    p.c.execute("DELETE FROM grants WHERE user='a'", [])
        .unwrap();
    p.post("alice", &key, "publish", publish_request(&v, "share"), 403)
        .await;
    let f = publish_request(&v, "keep_private");
    let (result, retry) = tokio::join!(
        p.post("alice", &key, "publish", f.clone(), 200),
        p.post("alice", &key, "publish", f.clone(), 200)
    );
    assert_eq!(result, retry);
    assert_eq!(p.number("SELECT count(*) FROM items"), 2);
    assert_eq!(p.number("SELECT count(*) FROM upload_reservations"), 0);
    assert_eq!(
        p.number("SELECT used FROM library_usage WHERE user='a'"),
        ebook().len() as i64
    );
    assert_eq!(p.number("SELECT count(*) FROM items WHERE tracks LIKE '%Personal book%' OR tracks LIKE '%Recording list%'"),0);
    p.c.execute("DELETE FROM logins WHERE id='alice'", [])
        .unwrap();
    p.app = crate::http::router(p.store.clone()).unwrap();
    assert_eq!(
        p.post("alice-elsewhere", &key, "publish", f.clone(), 200)
            .await,
        result
    );
    let mut different = f.clone();
    different["action"] = json!("share");
    p.post("alice-elsewhere", &key, "publish", different, 409)
        .await;
    p.post("bob", &key, "publish", f.clone(), 404).await;
    p.post("legacy", &key, "publish", f.clone(), 426).await;
    p.c.execute("UPDATE native_identity SET generation=generation+1", [])
        .unwrap();
    p.post("alice-elsewhere", &key, "publish", f, 404).await;
}

#[tokio::test]
async fn reverse_match_shares_only_reviewed_recording_and_rechecks_access_on_replay() {
    let p = Library::new();
    let book = p.add("bob", SHARED, ebook()).await;
    let key = p.stage("alice", &p.private, audio(1)).await;
    let v = p.review("alice", &key, &p.private).await;
    assert_eq!(v["match"]["name"], "Household");
    assert_eq!(v["match"]["kind"], "epub");
    assert_eq!(v["match"]["item"], book["item"]);
    p.post(
        "alice",
        &key,
        "publish",
        publish_request(&v, "open_shared"),
        409,
    )
    .await;
    p.c.execute("UPDATE metadata SET revision=revision+1", [])
        .unwrap();
    p.post("alice", &key, "publish", publish_request(&v, "share"), 409)
        .await;
    let fresh = p.review("alice", &key, &p.private).await;
    let f = publish_request(&fresh, "share");
    p.post("alice", &key, "publish", f.clone(), 200).await;
    assert_eq!(
        p.number("SELECT count(*) FROM items WHERE library='shelf'"),
        2
    );
    assert_eq!(p.number("SELECT used FROM library_usage WHERE user='a'"), 0);
    assert_eq!(
        p.number("SELECT count(*) FROM managed_editions WHERE contributor='a'"),
        1
    );
    assert_eq!(p.number("SELECT count(*) FROM pairs"), 1);
    p.c.execute("DELETE FROM grants WHERE user='a'", [])
        .unwrap();
    p.post("alice", &key, "publish", f, 403).await;
}

#[tokio::test]
async fn grant_change_preserves_chunks_and_reservations_follow_destination_and_cancel() {
    let p = Library::new();
    let bytes = audio(4);
    let size = bytes.len() as i64;
    p.begin("legacy", SHARED, &bytes, 426).await;
    p.begin("bob", &p.private, &bytes, 403).await;
    p.c.execute("UPDATE library_policy SET quota=?", [size - 1])
        .unwrap();
    p.begin("alice", &p.private, &bytes, 413).await;
    let key = p.begin("alice", SHARED, &bytes, 200).await;
    p.c.execute("DELETE FROM grants WHERE user='a'", [])
        .unwrap();
    // A new begin runs the sweeper without discarding this viable draft.
    p.c.execute("UPDATE library_policy SET quota=?", [size])
        .unwrap();
    p.begin("alice", &p.private, &bytes, 429).await;
    p.request("alice", &format!("/{key}/chunk/0"), bytes, 204)
        .await;
    let v = p.post("alice", &key, "check", Value::Null, 200).await;
    assert!(v["library"].is_null());
    assert_eq!(v["destinations"].as_array().unwrap().len(), 1);
    p.post("alice", &key, "review", title(SHARED), 403).await;
    let private = p.review("alice", &key, &p.private).await;
    assert_eq!(p.number("SELECT bytes FROM upload_reservations"), size);
    assert!(libraries::quota(&p.c, "a", 1).is_err());
    p.c.execute("INSERT INTO grants VALUES('a','shelf')", [])
        .unwrap();
    let shared = p.review("alice", &key, SHARED).await;
    assert_eq!(p.number("SELECT count(*) FROM upload_reservations"), 0);
    p.post(
        "alice",
        &key,
        "publish",
        publish_request(&private, "keep_private"),
        409,
    )
    .await;
    p.c.execute("UPDATE library_policy SET quota=0", [])
        .unwrap();
    p.post("alice", &key, "review", title(&p.private), 413)
        .await;
    p.post(
        "alice",
        &key,
        "publish",
        publish_request(&shared, "publish"),
        409,
    )
    .await;
    p.c.execute("UPDATE library_policy SET quota=NULL", [])
        .unwrap();
    let private = p.review("alice", &key, &p.private).await;
    p.c.execute("UPDATE library_policy SET quota=0", [])
        .unwrap();
    p.post(
        "alice",
        &key,
        "publish",
        publish_request(&private, "keep_private"),
        413,
    )
    .await;
    assert_eq!(p.number("SELECT count(*) FROM items"), 0);
    p.post("alice", &key, "cancel", Value::Null, 204).await;
    assert_eq!(p.number("SELECT count(*) FROM upload_reservations"), 0);
    p.post("alice", &key, "review", title(SHARED), 404).await;
}

#[tokio::test]
async fn hidden_copies_never_hint_and_visible_duplicates_offer_open_or_private() {
    let p = Library::new();
    let bob = libraries::own(&p.c, "b").unwrap();
    p.add("bob", &bob, ebook()).await;
    p.add("bob", &bob, audio(2)).await;
    let key = p.stage("alice", &p.private, ebook()).await;
    let v = p.review("alice", &key, &p.private).await;
    assert!(v["match"].is_null() && v["existing"].is_null());
    let published = p.add("bob", SHARED, ebook()).await;
    let v = p.review("alice", &key, &p.private).await;
    assert_eq!(v["match"]["duplicate"], true);
    p.post("alice", &key, "publish", publish_request(&v, "share"), 409)
        .await;
    let open = publish_request(&v, "open_shared");
    assert_eq!(
        p.post("alice", &key, "publish", open.clone(), 200).await,
        published
    );
    assert_eq!(p.post("alice", &key, "publish", open, 200).await, published);
    assert_eq!(p.number("SELECT used FROM library_usage WHERE user='a'"), 0);
    let mine = p.add("alice", &p.private, ebook()).await;
    assert_ne!(mine, published);
    assert_eq!(
        p.number("SELECT used FROM library_usage WHERE user='a'"),
        ebook().len() as i64
    );
    let key = p.stage("alice", &p.private, ebook()).await;
    let v = p.review("alice", &key, &p.private).await;
    assert_eq!(v["existing"]["item"], mine["item"]);
    assert!(v["match"].is_null());
    p.post(
        "alice",
        &key,
        "publish",
        publish_request(&v, "keep_private"),
        409,
    )
    .await;
    let shared = p.review("alice", &key, SHARED).await;
    assert_eq!(shared["existing"]["item"], published["item"]);
    p.post("alice", &key, "cancel", Value::Null, 204).await;
}

#[tokio::test]
async fn duplicate_race_and_missing_copy_need_fresh_explicit_review() {
    let p = Library::new();
    let bytes = audio(10);
    let key = p.stage("alice", SHARED, bytes.clone()).await;
    let before = p.review("alice", &key, SHARED).await;
    let saved = p.add("bob", SHARED, bytes).await;
    p.post(
        "alice",
        &key,
        "publish",
        publish_request(&before, "publish"),
        409,
    )
    .await;
    p.c.execute("UPDATE items SET active=2,title='Original'", [])
        .unwrap();
    let missing = p.review("alice", &key, SHARED).await;
    assert_eq!(missing["restoring"], true);
    assert_eq!(missing["title"], "Original");
    let private = p.review("alice", &key, &p.private).await;
    assert_eq!(private["restoring"], false);
    assert!(private["match"].is_null());
    p.post(
        "alice",
        &key,
        "publish",
        publish_request(&missing, "publish"),
        409,
    )
    .await;
    let missing = p.review("alice", &key, SHARED).await;
    let mut invalid = publish_request(&missing, "publish");
    invalid["restoring"] = json!(false);
    p.post("alice", &key, "publish", invalid, 409).await;
    assert_eq!(
        p.post(
            "alice",
            &key,
            "publish",
            publish_request(&missing, "publish"),
            200
        )
        .await,
        saved
    );
    assert_eq!(p.number("SELECT count(*) FROM items WHERE active=1"), 1);
}

#[tokio::test]
async fn browser_requires_review_supports_lookup_and_uses_explicit_defaults() {
    let p = Library::new();
    let raw = format!("{}{}", id(), id());
    p.c.execute(
        "INSERT INTO logins VALUES('browser','a',?,'web-refresh',?2,?2)",
        params![access(&raw), now() + HOUR],
    )
    .unwrap();
    let cookie = std::cell::RefCell::new(raw);
    let read = async |url: &str| {
        let raw = cookie.borrow().clone();
        let response = p
            .app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(url)
                    .header("cookie", format!("{COOKIE}={raw}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
        String::from_utf8(
            to_bytes(response.into_body(), 1 << 20)
                .await
                .unwrap()
                .to_vec(),
        )
        .unwrap()
    };
    let shared = read("/upload").await;
    assert!(shared.contains("data-default=\"shelf\""));
    let private = read("/upload?scope=private").await;
    assert!(private.contains(&format!("data-default=\"{}\"", p.private)));
    assert!(private.contains("Keep private") && private.contains("JavaScript and WebAssembly"));
    p.c.execute_batch(
        "INSERT INTO libraries VALUES('s2','Archive','/fictional-archive');
        INSERT INTO grants VALUES('a','s2');",
    )
    .unwrap();
    assert!(read("/upload").await.contains("data-default=\"\""));
    p.c.execute("UPDATE library_policy SET default_private=1", [])
        .unwrap();
    assert!(
        read("/upload")
            .await
            .contains(&format!("data-default=\"{}\"", p.private))
    );
    let named = read("/upload?scope=library%3As2").await;
    assert!(named.contains(r#"data-default="s2""#));
    assert!(named.contains(r#"href="/library?scope=library%3As2""#));
    p.c.execute_batch(
        "DELETE FROM grants WHERE library='s2';
        UPDATE library_policy SET enabled=2;",
    )
    .unwrap();
    for url in ["/upload", "/upload?scope=private"] {
        let paused = read(url).await;
        assert!(paused.contains("data-default=\"\""));
        assert!(paused.contains("Private uploads are unavailable"));
        assert!(paused.contains("id=\"upload-picker\""));
        assert!(!paused.contains("id=\"upload-picker\" hidden"));
        assert!(!paused.contains(&p.private));
    }
    p.c.execute_batch(
        "UPDATE library_policy SET enabled=1,default_private=0;
        UPDATE library_permissions SET private_upload=0 WHERE user='a';",
    )
    .unwrap();
    assert!(
        read("/upload?scope=private")
            .await
            .contains("data-default=\"\"")
    );
    assert!(
        read("/upload")
            .await
            .contains("id=\"upload-picker\" hidden")
    );
    p.c.execute(
        "UPDATE library_permissions SET private_upload=1 WHERE user='a'",
        [],
    )
    .unwrap();
    let post = async |path: &str, data: Vec<u8>, code: u16| {
        let raw = cookie.borrow().clone();
        let r = p
            .app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!("/web/uploads{path}"))
                    .method("POST")
                    .header("cookie", format!("{COOKIE}={raw}"))
                    .header("host", "localhost")
                    .header("origin", "https://localhost")
                    .header("x-pagehound-csrf", csrf(&raw))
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
        assert_eq!(r.status(), code, "{path}");
        serde_json::from_slice::<Value>(&to_bytes(r.into_body(), 1 << 20).await.unwrap())
            .unwrap_or_default()
    };
    let data = ebook();
    let manifest = json!({"library":p.private,"files":[{"name":"My book.epub","size":data.len()}]});
    let draft = post("", manifest.to_string().into_bytes(), 200).await;
    let url = |prefix: &str| format!("/{}/{prefix}", draft["id"].as_str().unwrap());
    post(&url("chunk/0"), data, 204).await;
    post(&url("check"), vec![], 200).await;
    post(
        &url("publish"),
        title(&p.private).to_string().into_bytes(),
        409,
    )
    .await;
    let v = post(
        &url("review"),
        title(&p.private).to_string().into_bytes(),
        200,
    )
    .await;
    let f = publish_request(&v, "keep_private");
    let body = json!({"operationId":f["operationId"]})
        .to_string()
        .into_bytes();
    post(&url("result"), body.clone(), 404).await;
    let result = post(&url("publish"), f.to_string().into_bytes(), 200).await;
    assert_eq!(post(&url("result"), body.clone(), 200).await, result);
    let resume = |html: &str| {
        html.split_once("data-resume=\"")
            .unwrap()
            .1
            .split('"')
            .next()
            .unwrap()
            .to_owned()
    };
    p.c.execute("DELETE FROM logins WHERE id='browser'", [])
        .unwrap();
    let new = format!("{}{}", id(), id());
    p.c.execute(
        "INSERT INTO logins VALUES('relogin','a',?,'another-refresh',?2,?2)",
        params![access(&new), now() + HOUR],
    )
    .unwrap();
    cookie.replace(new);
    assert_eq!(resume(&private), resume(&read("/upload").await));
    assert_eq!(post(&url("result"), body.clone(), 200).await, result);
    p.c.execute("UPDATE native_identity SET generation=generation+1", [])
        .unwrap();
    assert_ne!(resume(&private), resume(&read("/upload").await));
    post(&url("result"), body, 404).await;
}

#[tokio::test]
async fn ambiguous_weak_ineligible_and_hidden_candidates_are_silent() {
    let p = Library::new();
    p.add("bob", SHARED, audio(1)).await;
    let key = p.stage("alice", &p.private, ebook()).await;
    let candidate = async || p.review("alice", &key, &p.private).await["match"].clone();
    assert!(candidate().await.is_object());
    let mut weak = title(&p.private);
    weak["author"] = json!("");
    assert!(p.post("alice", &key, "review", weak, 200).await["match"].is_null());
    p.c.execute("UPDATE user_permissions SET upload=0 WHERE user='a'", [])
        .unwrap();
    assert!(candidate().await.is_null());
    p.c.execute("UPDATE user_permissions SET upload=1 WHERE user='a'", [])
        .unwrap();
    p.c.execute(
        "INSERT INTO metadata(item,data,original,revision,updated,source)
        SELECT id,'{}','{}',1,1,'File' FROM items",
        [],
    )
    .unwrap();
    for conflict in [
        json!({"language":"fr"}),
        json!({"translator":"Jane"}),
        json!({"abridged":true}),
    ] {
        p.c.execute("UPDATE metadata SET data=?", [conflict.to_string()])
            .unwrap();
        assert!(candidate().await.is_null());
    }
    p.c.execute_batch("DELETE FROM metadata; UPDATE items SET active=2;")
        .unwrap();
    assert!(candidate().await.is_null());
    p.c.execute("UPDATE items SET active=1", []).unwrap();
    p.add("bob", SHARED, audio(2)).await;
    assert!(candidate().await.is_null());
    p.c.execute("DELETE FROM grants WHERE user='a'", [])
        .unwrap();
    let v = p.review("alice", &key, &p.private).await;
    assert!(v["match"].is_null());
    let f = publish_request(&v, "keep_private");
    p.c.execute(
        "INSERT INTO sharing_receipts SELECT generation,'a',?,'hash','{}' FROM native_identity",
        [f["operationId"].as_str().unwrap()],
    )
    .unwrap();
    p.post("alice", &key, "publish", f, 409).await;
    p.c.execute("UPDATE library_policy SET enabled=2", [])
        .unwrap();
    p.post(
        "alice",
        &key,
        "publish",
        publish_request(&v, "keep_private"),
        403,
    )
    .await;
    assert_eq!(p.number("SELECT count(*) FROM upload_reservations"), 0);
    p.c.execute("UPDATE library_policy SET enabled=1", [])
        .unwrap();
    p.post("alice", &key, "review", title(&p.private), 404)
        .await;
    let fresh = p.begin("alice", &p.private, &ebook(), 200).await;
    p.post("alice", &fresh, "cancel", Value::Null, 204).await;
}

#[tokio::test]
async fn embedded_series_and_translation_evidence_apply_before_and_after_commit() {
    let p = Library::new();
    p.add("bob", SHARED, audio(1)).await;
    p.c.execute(r#"INSERT INTO metadata(item,data,original,revision,updated,source)
        SELECT id,'{"series":[{"id":"x","name":"North","sequence":"1"}]}','{}',1,1,'File' FROM items"#,[]).unwrap();
    for (sequence, extra) in [
        ("2", ""),
        ("1", "<dc:language>fr</dc:language>"),
        (
            "1",
            r##"<dc:contributor id="translator">Reader</dc:contributor><meta refines="#translator" property="role">trl</meta>"##,
        ),
    ] {
        let meta = format!(
            r#"<meta name="calibre:series" content="North"/><meta name="calibre:series_index" content="{sequence}"/>{extra}"#
        );
        let key = p.stage("alice", &p.private, epub_with(&meta)).await;
        let v = p.review("alice", &key, &p.private).await;
        assert!(v["match"].is_null());
        p.post(
            "alice",
            &key,
            "publish",
            publish_request(&v, "keep_private"),
            200,
        )
        .await;
    }
    assert_eq!(p.number("SELECT count(*) FROM editions WHERE data->>'$.language'='mul' AND json_array_length(data,'$.languages')=2"), 1);
    assert_eq!(
        p.number("SELECT count(*) FROM joined_books WHERE user='a'"),
        0
    );
    assert_eq!(
        p.number(
            "SELECT count(DISTINCT data->>'$.series[0].id') FROM editions WHERE library<>'shelf'"
        ),
        1
    );
    assert_eq!(
        p.number(
            "SELECT count(*) FROM editions WHERE library<>'shelf' AND data->>'$.series[0].id'='x'"
        ),
        0
    );
}

#[tokio::test]
async fn ordered_audio_uses_source_names_for_review_only() {
    let p = Library::new();
    let stage = async |first: u8, second: u8| {
        let last = audio(second);
        let start = audio(first);
        let manifest = json!({"library":p.private,"files":[
            {"name":"02 Private notes.mp3","size":last.len()},
            {"name":"01 Private notes.mp3","size":start.len()}
        ]});
        let draft = p
            .request("alice", "", manifest.to_string().into_bytes(), 200)
            .await;
        let key = draft["id"].as_str().unwrap().to_owned();
        let offset = last.len();
        p.request("alice", &format!("/{key}/chunk/0"), last, 204)
            .await;
        p.request("alice", &format!("/{key}/chunk/{offset}"), start, 204)
            .await;
        let inspected = p.post("alice", &key, "check", Value::Null, 200).await;
        assert_eq!(
            inspected["files"],
            json!(["01 Private notes.mp3", "02 Private notes.mp3"])
        );
        assert_eq!(inspected["title"], "");
        key
    };
    let key = stage(1, 2).await;
    let v = p.review("alice", &key, SHARED).await;
    let saved = p
        .post(
            "alice",
            &key,
            "publish",
            publish_request(&v, "publish"),
            200,
        )
        .await;
    let (root, tracks): (String, String) =
        p.c.query_row(
            "SELECT root,tracks FROM uploaded_books JOIN items ON id=item",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert!(!tracks.contains("Private notes"));
    let tracks: Vec<Track> = serde_json::from_str(&tracks).unwrap();
    for (i, t) in tracks.iter().enumerate() {
        assert_eq!(
            std::fs::read(std::path::Path::new(&root).join(&t.rel)).unwrap(),
            audio(i as u8 + 1)
        );
    }
    assert_eq!(tracks.len(), 2);
    for (a, b, same) in [(1, 2, true), (2, 1, false), (1, 3, false)] {
        let key = stage(a, b).await;
        let v = p.review("alice", &key, &p.private).await;
        if same {
            assert_eq!(v["match"]["item"], saved["item"]);
            assert_eq!(v["match"]["duplicate"], true);
        } else {
            assert!(v["match"].is_null());
        }
        p.post("alice", &key, "cancel", Value::Null, 204).await;
    }
}
