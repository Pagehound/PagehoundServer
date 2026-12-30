use super::*;
use crate::{catalog, storage::uploads as files};
use axum::{
    body::{Body, to_bytes},
    http::Request,
};
use tower::ServiceExt;

const BYTES: i64 = 417 * 180;
const HOUSE: &str = "house";

struct Fixture {
    _dir: tempfile::TempDir,
    store: Store,
    c: Connection,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(&dir.path().join("state"), true).unwrap();
        store.init().unwrap();
        let mut c = store.connect().unwrap();
        c.execute_batch(include_str!("../../catalog.sql")).unwrap();
        c.execute_batch(include_str!("../schema.sql")).unwrap();
        native::init(&mut c).unwrap();
        files::rebind(&store, &c).unwrap();
        c.execute_batch(
            "INSERT INTO libraries VALUES('house','Household','/synthetic'),('friends','Friends','/friends');
             INSERT INTO users VALUES('a','Alice','test',1,1,'user'),('b','Bob','test',1,1,'user'),
               ('m','Manager','test',1,1,'user'),('r','Administrator','test',1,1,'admin');
             INSERT INTO managers VALUES('m');
             INSERT INTO grants SELECT id,'house' FROM users;
             INSERT INTO user_permissions(user,upload) VALUES('a',1),('b',1);
             UPDATE library_policy SET enabled=1;
             INSERT INTO logins SELECT id,id,'access-'||id,'refresh-'||id,9999999999999,9999999999999 FROM users;
             INSERT INTO private_sessions SELECT id FROM logins;
             INSERT INTO native_devices SELECT id FROM logins;"
        ).unwrap();
        Self {
            _dir: dir,
            store,
            c,
        }
    }

    fn private(&self, owner: &str) -> String {
        libraries::own(&self.c, owner).unwrap()
    }

    // Synthetic silent MP3s use the real file store, including its manifest
    // and reference handling. Changing one byte changes the recording.
    fn add(&self, item: &str, library: &str, contributor: Option<&str>, tag: u8) {
        self.add_with_details(item, library, contributor, tag, Value::Null);
    }

    fn add_with_details(
        &self,
        item: &str,
        library: &str,
        contributor: Option<&str>,
        tag: u8,
        data: Value,
    ) {
        let dir = files::stage(&self.store).unwrap();
        let mut frame = [0; 417];
        frame[..4].copy_from_slice(&[0xff, 0xfb, 0x90, 0]);
        let mut bytes = frame.repeat(180);
        *bytes.last_mut().unwrap() = tag;
        std::fs::write(dir.path().join("001.mp3"), bytes).unwrap();
        let tracks = [catalog::inspect_upload(dir.path(), "001.mp3".into(), "mp3").unwrap()];
        let tx = self.c.unchecked_transaction().unwrap();
        tx.execute(
            "INSERT INTO items VALUES(?,?,?,1,1,'The Meadow','Ann Vale','audio',?)",
            params![
                item,
                library,
                format!("copy:upload:{}", catalog::recording(&tracks)),
                json!(tracks).to_string()
            ],
        )
        .unwrap();
        if !data.is_null() {
            tx.execute("INSERT INTO metadata(item,data,original,revision,updated,source) VALUES(?1,?2,?2,1,1,'File')",params![item,data.to_string()]).unwrap();
        }
        tx.execute(
            "INSERT INTO uploaded_books VALUES(?,?)",
            params![item, dir.path().to_string_lossy()],
        )
        .unwrap();
        files::install_files(&self.store, &tx, item, dir.path(), &tracks).unwrap();
        tx.execute(
            "UPDATE managed_editions SET contributor=? WHERE item=?",
            params![contributor, item],
        )
        .unwrap();
        tx.commit().unwrap();
        let _ = dir.keep();
    }

    fn used(&self) -> i64 {
        self.c
            .query_row("SELECT used FROM library_usage WHERE user='a'", [], |r| {
                r.get(0)
            })
            .unwrap()
    }

    fn exists(&self, query: &str) -> bool {
        self.c.prepare(query).unwrap().exists([]).unwrap()
    }

    fn user(&self, login: &str) -> User {
        authenticate(&self.c, &format!("access-{login}")).unwrap()
    }

    fn preview(&self, login: &str, value: Value) -> Api<Review> {
        preview(
            &self.c,
            &self.user(login),
            &serde_json::from_value(value).unwrap(),
        )
    }

    fn review(&self, value: Value) -> Confirmation {
        decision(self.preview("a", value).unwrap())
    }

    fn submit(&self, login: &str, confirmation: &Confirmation) -> Api<Value> {
        let tx = rusqlite::Transaction::new_unchecked(&self.c, TransactionBehavior::Immediate)?;
        let result = confirm(&tx, &self.user(login), confirmation)?;
        tx.commit()?;
        Ok(json!(result))
    }
}

fn decision(review: Review) -> Confirmation {
    Confirmation {
        action: review.action,
        library: review.library,
        decision_id: review.decision_id,
        operation_id: id(),
    }
}

fn share(item: &str) -> Value {
    json!({"action":"share","library":HOUSE,"item":item})
}

#[test]
fn move_preserves_identity_and_personal_state_and_publishes_only_reviewed_details() {
    let t = Fixture::new();
    let private = t.private("a");
    t.add("audio", &private, Some("a"), 1);
    t.c.execute_batch(
        "INSERT INTO items VALUES('text','house','mount',1,0,'The Meadow','Ann Vale','epub','[]');
         INSERT INTO metadata VALUES('audio','{\"title\":\"Secret note\",\"description\":\"Private\"}',
           '{\"title\":\"Previous edit\"}',3,1,'Private source',X'1234',X'5678');
         INSERT INTO edition_aliases VALUES('audio','private','/hidden/path');
         INSERT INTO collections VALUES('my-list','a','Favourites');
         INSERT INTO membership VALUES('my-list','audio',1);
         INSERT INTO marks VALUES('mark','a','audio','my note',4,0,0,1);
         INSERT INTO places VALUES('a','audio',4,3,1,1,0,NULL,0);
         INSERT INTO ratings VALUES('a','audio',4,1);"
    ).unwrap();
    let review = t.preview("a", share("audio")).unwrap();
    assert_eq!(review.editions[0].title, "The Meadow");
    assert!(!json!(review).to_string().contains("Secret"));
    assert!(review.message.contains("Household"));
    assert_eq!(t.used(), BYTES);
    let f = decision(review);
    assert_eq!(t.submit("a", &f).unwrap()["items"], json!(["audio"]));
    assert_eq!(t.used(), 0);
    assert!(t.exists(
        "SELECT 1 FROM items i JOIN managed_editions m ON m.item=i.id
        WHERE i.id='audio' AND i.library='house' AND m.revision=2"
    ));
    assert!(t.exists("SELECT 1 FROM metadata WHERE item='audio' AND cover IS NULL AND original_cover IS NULL
        AND source='File' AND data=original AND data NOT LIKE '%Secret%' AND data NOT LIKE '%Private%'"));
    assert!(!t.exists("SELECT 1 FROM edition_aliases WHERE item='audio'"));
    assert!(
        t.exists("SELECT 1 FROM joined_books WHERE user='b' AND ebook='text' AND audio='audio'")
    );
    t.c.execute_batch(
        "INSERT INTO shelves VALUES('public','house','Shared','',1);
         INSERT INTO shelf_books VALUES('public','audio',1);
         INSERT INTO places VALUES('b','audio',2,1,1,1,0,NULL,0);
         INSERT INTO marks VALUES('peer','b','audio','another note',2,0,0,1);
         INSERT INTO playback VALUES('live','b','audio',1,9999999999999);
         INSERT INTO work(id,owner,item,kind,state,bitrate,channels,updated) VALUES('copy','b','audio','mp3','ready',0,0,0);"
    ).unwrap();
    let back = t.review(json!({"action":"move_back","item":"audio"}));
    assert_eq!(back.library, private);
    t.submit("a", &back).unwrap();
    assert_eq!(t.used(), BYTES);
    assert_eq!(t.submit("a", &back).unwrap()["items"], json!(["audio"]));
    assert_eq!(t.used(), BYTES);
    assert!(t.exists(
        "SELECT 1 FROM metadata WHERE item='audio' AND cover=X'1234' AND original_cover=X'5678'
        AND json_extract(data,'$.title')='Secret note' AND source='Private source'"
    ));
    assert!(t.exists("SELECT 1 FROM managed_editions WHERE item='audio' AND revision=3"));
    assert!(!t.exists("SELECT 1 FROM library_access a JOIN items i ON a.library=i.library WHERE a.user='b' AND i.id='audio'"));
    assert!(!t.exists("SELECT 1 FROM joined_books WHERE user='b' AND audio='audio'"));
    assert!(!t.exists("SELECT 1 FROM shelf_books UNION ALL SELECT 1 FROM playback"));
    assert!(t.exists("SELECT 1 FROM work WHERE id='copy' AND state='expired'"));
    assert!(t.exists("SELECT 1 FROM membership WHERE item='audio'"));
    assert!(t.exists("SELECT 1 FROM ratings WHERE item='audio' AND stars=4"));
    assert!(t.exists(
        "SELECT 1 FROM places WHERE item='audio' AND user='a' AND seconds=4 AND revision=3"
    ));
    assert!(t.exists("SELECT 1 FROM places WHERE item='audio' AND user='b' AND seconds=2"));
    assert!(t.exists("SELECT 1 FROM marks WHERE item='audio' GROUP BY item HAVING count(*)=2"));
    assert!(t.submit("a", &f).is_err());
}

#[test]
fn receipts_survive_relogin_but_not_revocation_or_restoration() {
    let t = Fixture::new();
    t.add("one", &t.private("a"), Some("a"), 1);
    let mut f = t.review(share("one"));
    t.c.execute_batch(
        "INSERT INTO logins VALUES('relogin','a','access-relogin','again',9999999999999,9999999999999);
         INSERT INTO private_sessions VALUES('relogin');"
    ).unwrap();
    assert_eq!(t.submit("relogin", &f).unwrap_err().0, Code::GONE);
    assert_eq!(t.submit("b", &f).unwrap_err().0, Code::GONE);
    f.library = "friends".into();
    assert_eq!(t.submit("a", &f).unwrap_err().0, Code::CONFLICT);
    f.library = HOUSE.into();
    let result = t.submit("a", &f).unwrap();
    assert_eq!(result, t.submit("a", &f).unwrap());
    t.c.execute("DELETE FROM logins WHERE id='a'", []).unwrap();
    assert_eq!(result, t.submit("relogin", &f).unwrap());
    f.action = Action::Withdraw;
    assert_eq!(t.submit("relogin", &f).unwrap_err().0, Code::CONFLICT);
    f.action = Action::Share;
    t.c.execute("DELETE FROM grants WHERE user='a'", [])
        .unwrap();
    assert!(t.submit("relogin", &f).is_err());
    t.c.execute("INSERT INTO grants VALUES('a','house')", [])
        .unwrap();
    t.c.execute("UPDATE native_identity SET generation=generation+1", [])
        .unwrap();
    assert_eq!(t.submit("relogin", &f).unwrap_err().0, Code::GONE);
    assert_eq!(t.used(), 0);
}

#[test]
fn series_skips_exact_and_missing_copies_without_ever_sharing_unreviewed_volumes() {
    let t = Fixture::new();
    let private = t.private("a");
    for (item, tag) in [("one", 1), ("two", 2), ("three", 3)] {
        t.add(item, &private, Some("a"), tag);
    }
    t.add("bob", &t.private("b"), Some("b"), 1);
    t.add("duplicate", HOUSE, None, 2);
    t.c.execute_batch(
        "INSERT INTO items SELECT 'missing','house',substr(digest,13),2,1,title,author,kind,tracks FROM items WHERE id='three';
         INSERT INTO metadata(item,data,original,revision,updated,source)
           SELECT id,json_object('series',json_array(json_object('id','set','name','A Series','sequence',rowid))),'{}',1,0,'Manual'
           FROM items WHERE id IN ('one','two','three','bob');"
    ).unwrap();
    let series = json!({"action":"share","series":"set","library":HOUSE});
    let review = t.preview("a", series.clone()).unwrap();
    assert_eq!(review.editions.len(), 3);
    assert_eq!(review.editions[0].status, "ready");
    assert_eq!(review.editions[1].existing.as_deref(), Some("duplicate"));
    assert_eq!(review.editions[2].status, "missing");
    assert!(!json!(review).to_string().contains("bob"));
    let old = decision(review);
    t.add("four", &private, Some("a"), 4);
    t.c.execute("INSERT INTO metadata SELECT 'four',json_set(data,'$.series[0].sequence',4),original,1,0,source,NULL,NULL FROM metadata WHERE item='one'",[]).unwrap();
    assert_eq!(t.submit("a", &old).unwrap_err().0, Code::CONFLICT);
    let current = t.review(series);
    t.c.execute_batch(
        "CREATE TRIGGER stop_share BEFORE UPDATE OF library ON items WHEN NEW.id='four'
        BEGIN SELECT raise(ABORT,'Simulated failure'); END;",
    )
    .unwrap();
    assert!(t.submit("a", &current).is_err());
    assert_eq!(t.used(), 4 * BYTES);
    assert!(
        !t.exists("SELECT 1 FROM sharing_receipts UNION ALL SELECT 1 FROM private_edition_edits")
    );
    t.c.execute_batch("DROP TRIGGER stop_share").unwrap();
    let result = t.submit("a", &current).unwrap();
    assert_eq!(result["items"], json!(["one", "four"]));
    assert_eq!(result["skipped"], json!(["two", "three"]));
    assert_eq!(t.submit("a", &current).unwrap(), result);
    assert_eq!(t.used(), 2 * BYTES);
    assert!(t.exists("SELECT 1 FROM items WHERE id='missing' AND active=2"));
    assert!(t.exists("SELECT 1 FROM items WHERE id='bob' AND library IN (SELECT library FROM private_libraries WHERE owner='b')"));
    let duplicate = t.preview("a", share("two")).unwrap();
    assert!(!duplicate.can_confirm);
    assert_eq!(
        t.submit("a", &decision(duplicate)).unwrap_err().0,
        Code::CONFLICT
    );
}

#[test]
fn quota_rechecked_at_commit_and_withdrawal_always_separate() {
    let t = Fixture::new();
    t.add("one", HOUSE, Some("a"), 1);
    let back = json!({"action":"move_back","item":"one"});
    let f = t.review(back.clone());
    t.c.execute("UPDATE library_policy SET quota=?", [BYTES])
        .unwrap();
    t.c.execute(
        "INSERT INTO upload_reservations VALUES('a','a','draft',1,9999999999999)",
        [],
    )
    .unwrap();
    assert_eq!(t.submit("a", &f).unwrap_err().0, Code::PAYLOAD_TOO_LARGE);
    assert_eq!(t.used(), 0);
    t.c.execute("DELETE FROM upload_reservations", []).unwrap();
    t.add("own", &t.private("a"), Some("a"), 1);
    assert_eq!(t.submit("a", &f).unwrap_err().0, Code::CONFLICT);
    t.c.execute("UPDATE library_policy SET enabled=2", [])
        .unwrap();
    assert!(t.preview("a", back).is_err());
    let withdraw = t.review(json!({"action":"withdraw","item":"one"}));
    let receipt = t.submit("a", &withdraw).unwrap();
    assert_eq!(receipt, t.submit("a", &withdraw).unwrap());
    assert_eq!(t.used(), BYTES);
    assert!(t.exists(
        "SELECT 1 FROM items i JOIN managed_editions m ON m.item=i.id
        WHERE id='one' AND active=0 AND m.retired='withdraw' AND m.revision=2"
    ));
    assert!(!t.exists("SELECT 1 FROM uploaded_books WHERE item='one' UNION ALL SELECT 1 FROM managed_tracks WHERE item='one'"));
    assert!(t.exists("SELECT 1 FROM managed_tracks WHERE item='own'"));
    assert!(
        t.c.execute("UPDATE items SET active=1 WHERE id='one'", [])
            .is_err()
    );
    t.add("new", HOUSE, Some("a"), 1);
    assert!(t.exists("SELECT 1 FROM items WHERE id='new' AND active=1"));
}

#[test]
fn revalidate_review_grants_and_legacy_management() {
    let t = Fixture::new();
    t.add("own", &t.private("a"), Some("a"), 1);
    t.add("legacy", HOUSE, None, 2);
    t.add("another", HOUSE, Some("b"), 3);
    t.c.execute(
        "INSERT INTO items VALUES('mount','house','mount',1,1,'A','Author','epub','[]')",
        [],
    )
    .unwrap();
    for login in ["m", "r"] {
        assert_eq!(
            actions(&t.c, &t.user(login), "legacy").unwrap(),
            ["withdraw"]
        );
        assert_eq!(
            actions(&t.c, &t.user(login), "another").unwrap(),
            ["withdraw"]
        );
        assert!(actions(&t.c, &t.user(login), "mount").unwrap().is_empty());
        assert!(matches!(
            t.preview(login, share("own")),
            Err(Error(Code::NOT_FOUND))
        ));
    }
    assert!(actions(&t.c, &t.user("a"), "legacy").unwrap().is_empty());
    assert!(
        t.preview("m", json!({"action":"move_back","item":"another"}))
            .is_err()
    );
    assert!(
        t.preview("m", json!({"action":"withdraw","item":"mount"}))
            .is_err()
    );
    let legacy = decision(
        t.preview("m", json!({"action":"withdraw","item":"legacy"}))
            .unwrap(),
    );
    t.submit("m", &legacy).unwrap();
    let f = t.review(share("own"));
    t.c.execute("DELETE FROM grants WHERE user='a'", [])
        .unwrap();
    assert_eq!(t.submit("a", &f).unwrap_err().0, Code::FORBIDDEN);
    t.c.execute("INSERT INTO grants VALUES('a','house')", [])
        .unwrap();
    t.c.execute("UPDATE user_permissions SET upload=0 WHERE user='a'", [])
        .unwrap();
    assert_eq!(t.submit("a", &f).unwrap_err().0, Code::FORBIDDEN);
    t.c.execute(
        "UPDATE library_permissions SET private_upload=0 WHERE user='a'",
        [],
    )
    .unwrap();
    t.c.execute("INSERT INTO places VALUES('a','own',5,2,1,1,0,NULL,0)", [])
        .unwrap();
    let delete = t.review(json!({"action":"delete_private","item":"own"}));
    t.submit("a", &delete).unwrap();
    assert!(t.exists("SELECT 1 FROM places WHERE item='own' AND seconds=5"));
    assert_eq!(t.used(), 0);
    assert!(
        t.exists("SELECT 1 FROM managed_editions WHERE item='own' AND retired='delete_private'")
    );
}

#[test]
fn expired_changed_and_ambiguous_selections_cannot_publish() {
    let t = Fixture::new();
    t.add("one", &t.private("a"), Some("a"), 1);
    for invalid in [
        json!({"action":"share","item":"one"}),
        json!({"action":"share","library":"house","item":"one","series":"x"}),
        json!({"action":"share","library":"house","items":["one","one"]}),
        json!({"action":"delete_private","item":"one","library":"house"}),
        json!({"action":"withdraw","series":"set"}),
        json!({"action":"share","item":"one","library":t.private("b")}),
    ] {
        assert!(t.preview("a", invalid).is_err());
    }
    let expired = t.review(share("one"));
    t.c.execute("UPDATE sharing_decisions SET expires=0", [])
        .unwrap();
    assert_eq!(t.submit("a", &expired).unwrap_err().0, Code::GONE);
    let f = t.review(share("one"));
    t.c.execute("UPDATE items SET title='New title' WHERE id='one'", [])
        .unwrap();
    assert_eq!(t.submit("a", &f).unwrap_err().0, Code::CONFLICT);
    let f = t.review(share("one"));
    t.c.execute(
        "UPDATE libraries SET name='Neighbours' WHERE id='house'",
        [],
    )
    .unwrap();
    assert_eq!(t.submit("a", &f).unwrap_err().0, Code::CONFLICT);
    let f = t.review(share("one"));
    t.add("new", HOUSE, Some("b"), 1);
    assert_eq!(t.submit("a", &f).unwrap_err().0, Code::CONFLICT);
    assert_eq!(t.used(), BYTES);
}

async fn send(app: &Router, request: Request<Body>, code: u16) -> String {
    let response = app.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), code);
    let body = to_bytes(response.into_body(), 1 << 20).await.unwrap();
    String::from_utf8(body.to_vec()).unwrap()
}

#[tokio::test]
async fn http_negotiation_web_review_and_double_tap() {
    let t = Fixture::new();
    t.add("first", &t.private("a"), Some("a"), 5);
    t.add("second", &t.private("a"), Some("a"), 6);
    let raw = token();
    t.c.execute(
        "INSERT INTO logins VALUES('web','a',?,'refresh-web',9999999999999,9999999999999)",
        [access(&raw)],
    )
    .unwrap();
    t.c.execute(
        "UPDATE logins SET access=? WHERE id='a'",
        [digest("synthetic-device")],
    )
    .unwrap();
    t.c.execute("DELETE FROM private_sessions WHERE login='a'", [])
        .unwrap();
    let app = crate::http::router(t.store.clone()).unwrap();
    let device = |path: &str, value: Value| {
        Request::builder()
            .method(if value.is_null() { "GET" } else { "POST" })
            .uri(path)
            .header(header::AUTHORIZATION, "Bearer synthetic-device")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(value.to_string()))
            .unwrap()
    };
    let url = "/v1/sharing/preview";
    send(&app, device(url, share("first")), 426).await;
    t.c.execute("INSERT INTO private_sessions VALUES('a')", [])
        .unwrap();
    let actions = send(&app, device("/v1/sharing/first", Value::Null), 200).await;
    assert_eq!(
        serde_json::from_str::<Value>(&actions).unwrap()["actions"],
        json!(["share", "delete_private"])
    );
    let review = send(&app, device(url, share("first")), 200).await;
    let data: Value = serde_json::from_str(&review).unwrap();
    let body = json!({"decisionId":data["decisionId"],"operationId":id(),"action":"share","library":HOUSE});
    let submit = || device("/v1/sharing/confirm", body.clone());
    let (a, b) = tokio::join!(send(&app, submit(), 200), send(&app, submit(), 200));
    assert_eq!(a, b);
    assert_eq!(t.used(), BYTES);
    let page = |path: &str, fields: &str| {
        Request::builder()
            .method(if fields.is_empty() { "GET" } else { "POST" })
            .uri(path)
            .header(header::COOKIE, format!("{COOKIE}={raw}"))
            .header(header::HOST, "localhost")
            .header(header::ORIGIN, "http://localhost")
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(Body::from(fields.to_owned()))
            .unwrap()
    };
    let book = send(&app, page("/book/second", ""), 200).await;
    assert!(book.contains("Share audiobook") && book.contains("Delete audiobook from Private"));
    let path = "/sharing?action=share&item=second";
    t.c.execute("INSERT INTO grants VALUES('a','friends')", [])
        .unwrap();
    let pick = send(&app, page(path, ""), 200).await;
    assert!(
        pick.contains("Choose a shared library")
            && pick.contains("Friends")
            && pick.contains("Household")
    );
    assert!(!pick.contains("decisionId"));
    let review = send(&app, page(&format!("{path}&library=house"), ""), 200).await;
    assert!(
        review.contains("Share with Household")
            && review.contains("You lose access if you leave Household.")
            && !review.contains("Current and future members")
            && review.contains("Cancel")
            && review.contains("Audiobook")
    );
    assert!(review.contains("/web/sharing/cover/second") && !review.contains("/web/cover/second"));
    let field = |name: &str| {
        review
            .split_once(&format!("name=\"{name}\" value=\""))
            .unwrap()
            .1
            .split('"')
            .next()
            .unwrap()
    };
    let fields = format!(
        "decisionId={}&operationId={}&library=house&action=share",
        field("decisionId"),
        field("operationId")
    );
    let submit = "/web/sharing/confirm";
    send(&app, page(submit, &format!("csrf=wrong&{fields}")), 403).await;
    assert_eq!(t.used(), BYTES);
    let fields = format!("csrf={}&{fields}", csrf(&raw));
    send(&app, page(submit, &fields), 200).await;
    assert_eq!(t.used(), 0);
    t.c.execute("UPDATE library_policy SET quota=0", [])
        .unwrap();
    let blocked = send(&app, page("/sharing?action=move_back&item=second", ""), 200).await;
    assert!(blocked.contains("Withdraw from Household") && !blocked.contains("decisionId"));
    let withdrawal = send(&app, page("/sharing?action=withdraw&item=second", ""), 200).await;
    assert!(
        withdrawal.contains("Withdraw from Household")
            && withdrawal.contains("Everyone in Household loses access, including you.")
    );
    let restarted = crate::http::router(t.store.clone()).unwrap();
    send(&restarted, page(submit, &fields), 200).await;
    assert_eq!(
        send(&restarted, device("/v1/sharing/confirm", body), 200).await,
        a
    );
    assert!(t.exists("SELECT count(*) FROM sharing_receipts HAVING count(*)=2"));
}

#[test]
fn file_evidence_survives_without_exporting_private_series_or_overrides() {
    let t = Fixture::new();
    let details = json!({"language":"fr","translator":"A. Martin",
        "series":[{"name":"Field Notes","sequence":"2","id":"personal-series"}],
        "other":"unreviewed"});
    t.add_with_details("first", &t.private("a"), Some("a"), 1, details);
    t.c.execute_batch(
        "UPDATE metadata SET data=json_set(data,'$.language','private-edit'),
           revision=2,source='Edit',cover=x'1234' WHERE item='first';
         INSERT INTO items VALUES('text','house','other',1,1,'The Meadow','Ann Vale','epub','[]');
         INSERT INTO metadata(item,data,original,revision,updated,source)
           VALUES('text','{\"language\":\"en\",\"series\":[{\"id\":\"shared-series\",\"name\":\"Field Notes\"}]}','{}',1,1,'File');"
    ).unwrap();
    let preview = t
        .preview(
            "a",
            json!({"action":"share","series":"personal-series","library":HOUSE}),
        )
        .unwrap();
    assert_eq!(preview.editions[0].metadata["language"], "fr");
    let output = json!(preview).to_string();
    for secret in ["personal-series", "private-edit", "unreviewed"] {
        assert!(!output.contains(secret));
    }
    t.submit("a", &decision(preview)).unwrap();
    assert!(t.exists("SELECT 1 FROM metadata WHERE item='first' AND data=original AND cover IS NULL
        AND data->>'language'='fr' AND data->>'$.series[0].id'='shared-series' AND data NOT LIKE '%unreviewed%'"));
    assert!(!t.exists("SELECT 1 FROM pairs WHERE audio='first'"));
}

#[test]
fn peer_keeps_private_recording_and_saved_place_across_promotion_and_withdrawal() {
    let t = Fixture::new();
    t.add("alice", &t.private("a"), Some("a"), 1);
    t.add("bob", &t.private("b"), Some("b"), 2);
    t.c.execute_batch(
        "INSERT INTO items VALUES('text','house','other',1,1,'The Meadow','Ann Vale','epub','[]');
         INSERT INTO places VALUES('b','bob',3,5,1,1,0,NULL,0);",
    )
    .unwrap();
    reconcile(&t.c).unwrap();
    let rev = |who: &str| editions::pair_rev(&t.c, who, "text").unwrap();
    let clocks = (rev("a"), rev("b"));
    assert!(t.exists("SELECT 1 FROM joined_books WHERE user='a' AND audio='alice'"));
    assert!(t.exists("SELECT 1 FROM joined_books WHERE user='b' AND audio='bob'"));
    let promote = t.review(share("alice"));
    t.submit("a", &promote).unwrap();
    assert_eq!((rev("a"), rev("b")), clocks);
    assert!(t.exists("SELECT 1 FROM joined_books WHERE user='m' AND audio='alice'"));
    assert!(!t.exists("SELECT 1 FROM joined_books WHERE user='b' AND audio='alice'"));
    let back = t.review(json!({"action":"move_back","item":"alice"}));
    t.submit("a", &back).unwrap();
    assert_eq!((rev("a"), rev("b")), clocks);
    assert!(!t.exists("SELECT 1 FROM joined_books WHERE user='m' AND audio='alice'"));
    t.submit("a", &t.review(share("alice"))).unwrap();
    // A receipt for the earlier audience must not outlive a round trip.
    assert!(t.submit("a", &promote).is_err());
    t.submit("a", &t.review(json!({"action":"withdraw","item":"alice"})))
        .unwrap();
    assert_eq!(rev("b"), clocks.1);
    assert!(t.exists("SELECT 1 FROM joined_books WHERE user='b' AND audio='bob'"));
    assert!(
        t.exists("SELECT 1 FROM places WHERE user='b' AND item='bob' AND revision=5 AND seconds=3")
    );
    assert!(t.exists("SELECT 1 FROM items WHERE id='text' AND active=1"));
}

#[test]
fn operation_id_is_not_reusable_for_a_different_edition_or_upload() {
    let t = Fixture::new();
    t.add("one", &t.private("a"), Some("a"), 1);
    t.add("two", &t.private("a"), Some("a"), 2);
    let f = t.review(share("one"));
    let mut other = t.review(share("two"));
    t.submit("a", &f).unwrap();
    other.operation_id = f.operation_id;
    assert_eq!(t.submit("a", &other).unwrap_err().0, Code::CONFLICT);
    other.operation_id = id();
    t.c.execute("INSERT INTO upload_receipts SELECT generation,'a',?,'d','hash','one','house',2 FROM native_identity",[&other.operation_id]).unwrap();
    assert_eq!(t.submit("a", &other).unwrap_err().0, Code::CONFLICT);
    assert_eq!(t.used(), BYTES);
}

#[test]
fn changes_of_audience_preserve_matches_based_on_the_owners_private_title() {
    for corrected_in_private in [true, false] {
        let t = Fixture::new();
        t.add("audio", &t.private("a"), Some("a"), 1);
        t.c.execute_batch("INSERT INTO items VALUES('text','house','text',1,1,'The Meadow','Ann Vale','epub','[]')").unwrap();
        // In the first case only the private title matches. In the second,
        // only the reviewed shared title matches and a baseline forms then.
        if corrected_in_private {
            t.c.execute("UPDATE items SET title='track_01' WHERE id='audio'", [])
                .unwrap();
        }
        let data =
            json!({"title":if corrected_in_private{"The Meadow"}else{"My copy"}}).to_string();
        t.c.execute(
            "INSERT INTO metadata(item,data,original,revision,updated,source)
            VALUES('audio',?,'{}',2,1,'Manual')",
            [data],
        )
        .unwrap();
        reconcile(&t.c).unwrap();
        let paired = || {
            t.exists("SELECT 1 FROM joined_books WHERE user='a' AND ebook='text' AND audio='audio'")
        };
        let rev = || editions::pair_rev(&t.c, "a", "text").unwrap();
        let tie = || {
            t.c.execute(
                "INSERT INTO native_tie VALUES('a','text','audio',1,1,'verified',?,NULL)",
                [rev()],
            )
            .unwrap()
        };
        assert_eq!(paired(), corrected_in_private);
        if corrected_in_private {
            tie();
        }
        let original = rev();
        t.submit("a", &t.review(share("audio"))).unwrap();
        assert!(paired());
        assert_eq!(
            t.exists("SELECT 1 FROM joined_books WHERE user='b' AND audio='audio'"),
            !corrected_in_private
        );
        if corrected_in_private {
            assert_eq!(rev(), original);
        } else {
            tie();
        }
        let current = rev();
        t.submit("a", &t.review(json!({"action":"move_back","item":"audio"})))
            .unwrap();
        assert!(paired());
        assert_eq!(rev(), current);
        assert!(t.exists("SELECT 1 FROM native_tie WHERE user='a' AND map='verified'"));
        assert!(!t.exists("SELECT 1 FROM joined_books WHERE user='b' AND audio='audio'"));
    }
}
