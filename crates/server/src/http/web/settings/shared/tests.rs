use super::*;
use axum::{
    body::{Body, to_bytes},
    http::Request,
};
use std::fs;
use tower::ServiceExt;

struct Fixture {
    _dir: tempfile::TempDir,
    store: Store,
    c: Connection,
    app: Router,
    raw: String,
    other: String,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(&dir.path().join("state"), true).unwrap();
        store.init().unwrap();
        let app = crate::http::router(store.clone()).unwrap();
        let c = store.connect().unwrap();
        let raw = token();
        let other = token();
        c.execute_batch("INSERT INTO users VALUES('a','Ada','test',1,1,'admin'),('r','Rowan','test',0,1,'user'),
            ('owner','Owner','test',1,1,'root'), ('d','Inactive','test',1,0,'user');
            INSERT INTO libraries VALUES('src','Stories','uploads:src'),('dst','Shelf','uploads:dst');
            INSERT INTO grants VALUES('a','src'),('a','dst'),('r','src');").unwrap();
        c.execute(
            "INSERT INTO logins VALUES('one','a',?1,'ar',9999999999999,9999999999999),
            ('two','r',?2,'rr',9999999999999,9999999999999)",
            params![access(&raw), access(&other)],
        )
        .unwrap();
        Self {
            _dir: dir,
            store,
            c,
            app,
            raw,
            other,
        }
    }
    async fn post(&self, raw: &str, body: &str, status: Code) -> String {
        let res = self
            .app
            .clone()
            .oneshot(
                Request::post("/web/libraries")
                    .header("origin", "https://localhost")
                    .header("host", "localhost")
                    .header("cookie", format!("{COOKIE}={raw}"))
                    .header("content-type", "application/x-www-form-urlencoded")
                    .body(Body::from(format!("csrf={}&{body}", csrf(raw))))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), status);
        String::from_utf8(to_bytes(res.into_body(), 1_000_000).await.unwrap().to_vec()).unwrap()
    }
    fn exists(&self, query: &str) -> bool {
        self.c.prepare(query).unwrap().exists([]).unwrap()
    }
}

fn value<'a>(body: &'a str, name: &str) -> &'a str {
    body.split_once(&format!("name=\"{name}\" value=\""))
        .unwrap()
        .1
        .split('"')
        .next()
        .unwrap()
}

#[tokio::test]
async fn creates_upload_library_with_only_selected_active_members() {
    let x = Fixture::new();
    let admin = authenticate(&x.c, &access(&x.raw)).unwrap();
    let page = panel(&x.c, &admin, "key").unwrap().into_string();
    assert!(!page.contains("member-owner") && !page.contains("member-d"));
    let form = format!("op=create&roster={}&member-r=on", value(&page, "roster"));
    let add = format!("{form}&name=Family+books");
    x.post(&x.other, &add, Code::FORBIDDEN).await;
    x.post(&x.raw, &format!("{add}&member-owner=on"), Code::FORBIDDEN)
        .await;
    x.post(&x.raw, &format!("{form}&name=Private"), Code::BAD_REQUEST)
        .await;
    x.post(&x.raw, &add, Code::SEE_OTHER).await;
    assert!(x.exists(
        "SELECT 1 FROM shared_libraries l JOIN grants g ON l.id=g.library
        WHERE l.name='Family books' AND l.root='uploads:'||l.id AND user='r'"
    ));
    assert!(!x.exists(
        "SELECT 1 FROM grants JOIN libraries ON id=library WHERE name='Family books' AND user<>'r'"
    ));
    x.post(
        &x.raw,
        &format!("{form}&name=+FAMILY+BOOKS"),
        Code::UNPROCESSABLE_ENTITY,
    )
    .await;
    x.c.execute("UPDATE users SET username='New' WHERE id='r'", [])
        .unwrap();
    x.post(&x.raw, &format!("{form}&name=Another"), Code::CONFLICT)
        .await;
    assert!(!x.exists("SELECT 1 FROM libraries WHERE name='Another'"));
}

#[tokio::test]
async fn reviewed_action_is_bound_to_catalog_login_audience_and_destination() {
    let x = Fixture::new();
    let remove = "source=src&choice=remove";
    let review = x
        .post(&x.raw, &format!("op=review&{remove}"), Code::OK)
        .await;
    let old = format!(
        "op=confirm&{remove}&revision={}",
        value(&review, "revision")
    );
    assert!(!review.contains("Delete original files"));
    x.c.execute(
        "INSERT INTO items VALUES('b','src','fingerprint',1,0,'Book','Writer','audio','[]')",
        [],
    )
    .unwrap();
    x.post(&x.raw, &old, Code::CONFLICT).await;
    let choice = "source=src&choice=move:dst";
    let review = x
        .post(&x.raw, &format!("op=review&{choice}"), Code::OK)
        .await;
    let rev = value(&review, "revision");
    let confirm = format!("op=confirm&{choice}&revision={rev}");
    assert!(review.contains("Will lose access") && review.contains("Rowan"));
    x.post(
        &x.raw,
        &format!("op=confirm&{remove}&revision={rev}"),
        Code::CONFLICT,
    )
    .await;
    x.post(
        &x.raw,
        &format!("{confirm}&originals=on"),
        Code::BAD_REQUEST,
    )
    .await;
    x.c.execute("UPDATE logins SET user='a' WHERE id='two'", [])
        .unwrap();
    x.post(&x.other, &confirm, Code::CONFLICT).await;
    let scan = File::open(&x.store.0).unwrap();
    scan.try_lock().unwrap();
    x.post(&x.raw, &confirm, Code::LOCKED).await;
    drop(scan);
    assert!(x.exists("SELECT 1 FROM items WHERE library='src'"));
    x.c.execute("INSERT INTO grants VALUES('r','dst')", [])
        .unwrap();
    x.post(&x.raw, &confirm, Code::CONFLICT).await;
    let updated = x
        .post(&x.raw, &format!("op=review&{choice}"), Code::OK)
        .await;
    x.post(
        &x.raw,
        &format!(
            "op=confirm&{choice}&revision={}",
            value(&updated, "revision")
        ),
        Code::SEE_OTHER,
    )
    .await;
    assert!(x.exists("SELECT 1 FROM items WHERE id='b' AND library='dst' AND active=1"));
    assert!(!x.exists("SELECT 1 FROM shared_libraries WHERE id='src'"));
}

#[tokio::test]
async fn originals_require_a_separate_counted_confirmation() {
    let x = Fixture::new();
    let root = x._dir.path().join("media");
    fs::create_dir(&root).unwrap();
    let mut frame = [0; 417];
    frame[..4].copy_from_slice(&[0xff, 0xfb, 0x90, 0]);
    let original = root.join("book.mp3");
    fs::write(&original, frame.repeat(180)).unwrap();
    let tracks =
        [crate::catalog::inspect(&root, "book.mp3".into(), "mp3", &Default::default()).unwrap()];
    x.c.execute(
        "UPDATE libraries SET root=? WHERE id='src'",
        [root.to_str()],
    )
    .unwrap();
    x.c.execute(
        "INSERT INTO items VALUES('b','src','fp',1,0,'Book','Writer','audio',?)",
        [json!(tracks).to_string()],
    )
    .unwrap();
    let choice = "source=src&choice=remove";
    let review = x
        .post(&x.raw, &format!("op=review&{choice}"), Code::OK)
        .await;
    assert!(review.contains("role=\"switch\"") && !review.contains("name=\"originals\" checked"));
    let rev = value(&review, "revision");
    x.post(
        &x.raw,
        &format!("op=erase&{choice}&revision={rev}"),
        Code::CONFLICT,
    )
    .await;
    let erase = x
        .post(
            &x.raw,
            &format!("op=confirm&{choice}&originals=on&revision={rev}"),
            Code::OK,
        )
        .await;
    assert!(erase.contains("Permanently delete 1 original file?"));
    assert_ne!(value(&erase, "revision"), rev);
    assert!(original.exists() && x.exists("SELECT 1 FROM items WHERE id='b' AND active=1"));
    fs::write(&original, b"replacement").unwrap();
    x.post(
        &x.raw,
        &format!("op=erase&{choice}&revision={}", value(&erase, "revision")),
        Code::CONFLICT,
    )
    .await;
    x.post(
        &x.raw,
        &format!("op=confirm&{choice}&revision={rev}"),
        Code::SEE_OTHER,
    )
    .await;
    assert!(x.exists("SELECT 1 FROM items WHERE id='b' AND active=0"));
    assert!(!x.exists("SELECT 1 FROM original_deletions"));
    assert_eq!(fs::read(&original).unwrap(), b"replacement");
}

#[tokio::test]
async fn converted_epub_gc_respects_backups_live_references_and_generated_names() {
    let mut x = Fixture::new();
    let d = x.store.0.join("editions");
    fs::create_dir_all(&d).unwrap();
    let generated = format!("{}.epub", id());
    for leaf in [
        &*generated,
        "copy-123abc.epub",
        "other.epub",
        "copy-123def.epub",
    ] {
        fs::write(d.join(leaf), b"epub").unwrap();
        x.c.execute("INSERT INTO edition_trash VALUES(?)", [leaf])
            .unwrap();
    }
    x.c.execute_batch(r#"INSERT INTO ebook_preview VALUES('p','a','src','book.mobi','Draft','Writer','/state/editions',
        '[{"rel":"copy-123def.epub"}]',9999999999999);"#).unwrap();
    let backup = File::open(&x.store.0).unwrap();
    backup.lock_shared().unwrap();
    cleanup(&x.store, &mut x.c);
    assert_eq!(collect::pending(&x.c).unwrap(), 4);
    drop(backup);
    cleanup(&x.store, &mut x.c);
    assert!(!d.join(generated).exists() && !d.join("copy-123abc.epub").exists());
    assert!(d.join("other.epub").exists() && d.join("copy-123def.epub").exists());
    assert_eq!(collect::pending(&x.c).unwrap(), 2);
}

#[tokio::test]
async fn moves_preserve_sidecars_and_show_all_source_folders_on_delete() {
    let x = Fixture::new();
    let root = x._dir.path().join("books");
    fs::create_dir_all(root.join("Album")).unwrap();
    let mut frame = [0; 417];
    frame[..4].copy_from_slice(&[0xff, 0xfb, 0x90, 0]);
    fs::write(root.join("Album/one.mp3"), frame.repeat(180)).unwrap();
    let mut cover = Vec::new();
    image::codecs::jpeg::JpegEncoder::new(&mut cover)
        .encode_image(&image::RgbImage::new(20, 30))
        .unwrap();
    fs::write(root.join("Album/cover.jpg"), &cover).unwrap();
    let tracks =
        [
            crate::catalog::inspect(&root, "Album/one.mp3".into(), "mp3", &Default::default())
                .unwrap(),
        ];
    x.c.execute(
        "UPDATE libraries SET root=? WHERE id='src'",
        [root.to_str()],
    )
    .unwrap();
    x.c.execute(
        "INSERT INTO items VALUES('book','src',?,1,0,'Test','Writer','audio',?)",
        params![
            crate::catalog::recording(&tracks),
            json!(tracks).to_string()
        ],
    )
    .unwrap();
    x.c.execute("INSERT INTO grants VALUES('d','dst')", [])
        .unwrap();
    // Preparation is read-only, so writers can still save a place.
    let tx = x.c.unchecked_transaction().unwrap();
    let _snapshot = change::prepare(&tx, "src").unwrap();
    x.store.connect().unwrap().execute("INSERT INTO places(user,item,seconds,revision,started,updated) VALUES('a','book',1,1,0,0)",[]).unwrap();
    tx.commit().unwrap();
    let form = "source=src&choice=move:dst";
    let review = x.post(&x.raw, &format!("op=review&{form}"), Code::OK).await;
    assert!(!review.contains("Inactive"));
    x.post(
        &x.raw,
        &format!("op=confirm&{form}&revision={}", value(&review, "revision")),
        Code::SEE_OTHER,
    )
    .await;
    // Replacing the retired folder's image must not publish it to Shelf.
    let expected = media::thumbnail(cover).unwrap();
    fs::write(root.join("Album/cover.jpg"), b"replacement").unwrap();
    let response = x
        .app
        .clone()
        .oneshot(
            Request::get("/web/cover/book")
                .header("host", "localhost")
                .header("cookie", format!("{COOKIE}={}", x.raw))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), Code::OK);
    assert!(
        response.headers()["content-type"]
            .to_str()
            .unwrap()
            .starts_with("image/")
    );
    assert_eq!(
        to_bytes(response.into_body(), 1_000_000)
            .await
            .unwrap()
            .as_ref(),
        expected
    );
    // A move without a sidecar must not enable future discovery either.
    x.c.execute("UPDATE pinned_media SET cover=NULL WHERE item='book'", [])
        .unwrap();
    fs::write(root.join("Album/cover.jpg"), &expected).unwrap();
    let book = book(&x.c, "a", "book").unwrap();
    assert!(
        media::ArtSource::read(&x.c, "book")
            .unwrap()
            .artwork(&book)
            .is_err()
    );
    let review = x
        .post(&x.raw, "op=review&source=dst&choice=remove", Code::OK)
        .await;
    let erase = x
        .post(
            &x.raw,
            &format!(
                "op=confirm&source=dst&choice=remove&originals=on&revision={}",
                value(&review, "revision")
            ),
            Code::OK,
        )
        .await;
    for page in [review, erase] {
        assert!(page.contains(root.to_str().unwrap()) && page.contains("1 file"));
    }
}

#[tokio::test]
async fn cancelling_stuck_originals_needs_a_current_review_and_never_touches_disk() {
    let x = Fixture::new();
    let folder = x._dir.path().join("unmounted");
    use std::os::unix::fs::MetadataExt;
    fs::create_dir(&folder).unwrap();
    let meta = fs::metadata(&folder).unwrap();
    let parent = format!("{}:{}", meta.dev(), meta.ino());
    let file = folder.join("kept.mp3");
    let id = "a".repeat(32);
    x.c.execute(
        "INSERT INTO items VALUES('gone','src','fp',0,0,'Old','A','audio','[]')",
        [],
    )
    .unwrap();
    x.c.execute(
        "INSERT INTO original_deletions VALUES(?, 'gone',?,json_object('rel','kept.mp3','bytes',100,'digest','test','stamp','other'),?3,?1)",
        params![id, folder.to_str(),parent],
    )
    .unwrap();
    let get = || async {
        let response = x
            .app
            .clone()
            .oneshot(
                Request::get(BACK)
                    .header("host", "localhost")
                    .header("cookie", format!("{COOKIE}={}", x.raw))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        String::from_utf8(
            to_bytes(response.into_body(), 1_000_000)
                .await
                .unwrap()
                .to_vec(),
        )
        .unwrap()
    };
    x.c.execute_batch("WITH RECURSIVE seq(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM seq WHERE n<9999)
       INSERT INTO original_deletions SELECT printf('%032x',n),item,root,track,parent,batch FROM original_deletions,seq;").unwrap();
    let review = get().await;
    assert!(review.contains("Keep remaining originals?"));
    let form = format!(
        "op=keep&files=10000-{id}&revision={}",
        value(&review, "revision")
    );
    x.post(&x.other, &form, Code::FORBIDDEN).await;
    let late = "b".repeat(32);
    x.c.execute(
        "INSERT INTO original_deletions SELECT ?1,item,root,track,parent,?1 FROM original_deletions LIMIT 1",
        [&late],
    )
    .unwrap();
    x.post(&x.raw, &form.replace(&id, &late), Code::CONFLICT)
        .await;
    fs::write(&file, "replacement").unwrap();
    let lock = File::open(&x.store.0).unwrap();
    lock.try_lock().unwrap();
    x.post(&x.raw, &form, Code::SEE_OTHER).await;
    assert_eq!(fs::read_to_string(&file).unwrap(), "replacement");
    let review = get().await;
    assert_eq!(value(&review, "files"), format!("1-{late}"));
    let stage = folder.join(format!(".pagehound-delete-{late}"));
    fs::create_dir(&stage).unwrap();
    fs::write(stage.join("media.pending"), "staged").unwrap();
    let recovery = x
        .post(
            &x.raw,
            &format!(
                "op=keep&files=1-{late}&revision={}",
                value(&review, "revision")
            ),
            Code::OK,
        )
        .await;
    assert!(recovery.contains(stage.to_str().unwrap()));
    assert_eq!(
        fs::read_to_string(stage.join("media.pending")).unwrap(),
        "staged"
    );
    assert!(!x.exists("SELECT 1 FROM original_deletions"));
}
