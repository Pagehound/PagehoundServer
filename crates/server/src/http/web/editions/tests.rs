use super::*;

fn fixture() -> Connection {
    let c = Connection::open_in_memory().unwrap();
    c.execute_batch("PRAGMA foreign_keys=ON").unwrap();
    c.execute_batch(include_str!("../../../schema.sql"))
        .unwrap();
    c.execute_batch(include_str!("../../catalog.sql")).unwrap();
    c.execute_batch(include_str!("../schema.sql")).unwrap();
    c.execute_batch(include_str!("../native/schema.sql"))
        .unwrap();
    c.execute_batch("INSERT INTO native_identity VALUES(1,'instance',1,0);
        UPDATE library_policy SET enabled=1;
        INSERT INTO users VALUES ('alice','Alice','unused',1,1,'user'),('bob','Bob','unused',1,1,'user'),
            ('peer','Peer','unused',1,1,'user'),('manager','Manager','unused',1,1,'admin');
        INSERT INTO libraries VALUES('house','Household','/shared'),('other','Other','/other');
        INSERT INTO grants SELECT id,'house' FROM users;
        INSERT INTO user_permissions(user,upload) VALUES('alice',1),('bob',0);").unwrap();
    c
}
fn user(id: &str) -> User {
    User {
        id: id.into(),
        name: id.into(),
        role: if id == "manager" { "admin" } else { "user" }.into(),
        login: id.into(),
        download: true,
    }
}

fn add(c: &Connection, id: &str, library: &str, kind: &str, data: Value) {
    c.execute("INSERT INTO items SELECT ?1,coalesce((SELECT library FROM private_libraries WHERE owner=?2),?2),
        ?1,1,1,'Meadow','Ann',?3,'[]'",params![id,library,kind]).unwrap();
    c.execute("INSERT INTO metadata(item,data,original,revision,updated,source) VALUES(?1,?2,?2,1,0,'File')",params![id,data.to_string()]).unwrap();
}

fn pairs(c: &Connection, user: &str) -> Vec<(String, String)> {
    c.prepare("SELECT ebook,audio FROM joined_books WHERE user=? ORDER BY ebook")
        .unwrap()
        .query_map([user], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
}

fn expect(c: &Connection, user: &str, e: &str, a: &str) {
    assert_eq!(pairs(c, user), vec![(e.to_owned(), a.to_owned())]);
    assert!(
        c.prepare("SELECT 1 FROM native_pair_state WHERE user=? AND ebook=? AND audio=?")
            .unwrap()
            .exists(params![user, e, a])
            .unwrap()
    );
}

fn count(c: &Connection, sql: &str) -> i64 {
    c.query_row(&format!("SELECT count(*) FROM {sql}"), [], |r| r.get(0))
        .unwrap()
}

#[test]
fn promotion_and_withdrawal_preserve_both_owners_in_either_direction() {
    for (private, shared) in [("epub", "audio"), ("audio", "epub")] {
        let c = fixture();
        add(&c, "shared", "house", shared, json!({}));
        for owner in ["alice", "bob"] {
            add(&c, owner, owner, private, json!({}));
        }
        reconcile(&c).unwrap();
        assert_eq!(count(&c, "pairs"), 0);
        let check = |user: &str, item: &str| {
            if private == "epub" {
                expect(&c, user, item, "shared");
            } else {
                expect(&c, user, "shared", item);
            }
        };
        let owners = || {
            for owner in ["alice", "bob"] {
                check(owner, owner);
                assert_eq!(pair_rev(&c, owner, owner).unwrap(), 1);
                assert_eq!(pair_rev(&c, owner, "shared").unwrap(), 1);
            }
        };
        owners();
        assert!(pairs(&c, "peer").is_empty());
        c.execute_batch("INSERT INTO native_tie SELECT user,ebook,audio,2,3,user,1,'{}' FROM joined_books;
            INSERT INTO native_follow SELECT user,ebook,audio,'together' FROM joined_books;
            INSERT INTO native_migration SELECT user,ebook,audio,ebook,9,1,'hold' FROM joined_books;
            INSERT INTO native_previous SELECT user,ebook,2,audio,3,'{}' FROM joined_books;
            INSERT INTO native_way_back SELECT user,ebook,audio,'eg','ag',1,3,'{}',NULL,user FROM joined_books;
            INSERT INTO work(id,owner,item,ebook,kind,state,bitrate,channels,updated)
            SELECT user,user,audio,ebook,'align','running',0,0,1 FROM joined_books;
            UPDATE items SET library='house' WHERE id='alice';").unwrap();
        reconcile(&c).unwrap();
        owners();
        check("peer", "alice");
        assert_eq!(count(&c, "pairs"), 1);
        assert_eq!(pair_rev(&c, "bob", "alice").unwrap(), 0);
        assert_eq!(count(&c, "work WHERE state='running'"), 2);
        c.execute("UPDATE items SET library=(SELECT library FROM private_libraries WHERE owner='alice') WHERE id='alice'",[]).unwrap();
        reconcile(&c).unwrap();
        owners();
        assert!(pairs(&c, "peer").is_empty());
        assert_eq!(count(&c, "pairs"), 0);
        assert_eq!(pair_rev(&c, "peer", "shared").unwrap(), 2);
        let history = [
            "native_tie",
            "native_follow",
            "native_migration",
            "native_previous",
            "native_way_back",
        ];
        for table in history {
            assert_eq!(count(&c, table), 2, "{table}");
        }
        c.execute("UPDATE items SET active=0 WHERE id='alice'", [])
            .unwrap();
        reconcile(&c).unwrap();
        assert!(pairs(&c, "alice").is_empty());
        check("bob", "bob");
        assert_eq!(pair_rev(&c, "bob", "shared").unwrap(), 1);
        assert_eq!(count(&c, "work WHERE state='running' AND owner='bob'"), 1);
        assert_eq!(
            count(&c, "work WHERE state='canceled' AND owner='alice'"),
            1
        );
        for table in history {
            assert_eq!(count(&c, &format!("{table} WHERE user='bob'")), 1);
            assert_eq!(count(&c, table), 1);
        }
    }
}

#[test]
fn manual_preference_overrides_shared_baseline_for_one_reader_only() {
    let c = fixture();
    add(&c, "text", "house", "epub", json!({}));
    add(&c, "audio", "house", "audio", json!({}));
    reconcile(&c).unwrap();
    add(&c, "mine", "alice", "epub", json!({}));
    add(&c, "theirs", "bob", "epub", json!({}));
    reconcile(&c).unwrap();
    expect(&c, "alice", "text", "audio");
    let alice = user("alice");
    let audio = book(&c, "alice", "audio").unwrap();
    assert!(can_join(&c, &alice, &audio).unwrap());
    assert!(join(&c, &alice, &audio, "text", true).is_err());
    assert!(join(&c, &alice, &audio, "theirs", false).is_err());
    let mine = book(&c, "alice", "mine").unwrap();
    let key = choice(&c, &alice, &audio, &mine).unwrap();
    web_join(&c, &alice, &audio, &key, false).unwrap();
    assert!(web_join(&c, &alice, &audio, &key, false).is_err());
    expect(&c, "alice", "mine", "audio");
    expect(&c, "bob", "text", "audio");
    assert_eq!(pair_rev(&c, "bob", "audio").unwrap(), 1);
    let before = pair_rev(&c, "alice", "audio").unwrap();
    let manager = user("manager");
    join(&c, &manager, &audio, "text", true).unwrap();
    reconcile(&c).unwrap();
    expect(&c, "alice", "mine", "audio");
    assert_eq!(pair_rev(&c, "alice", "audio").unwrap(), before);
    assert!(pairs(&c, "bob").is_empty());
    join(&c, &alice, &mine, "audio", true).unwrap();
    reconcile(&c).unwrap();
    assert!(pairs(&c, "alice").is_empty());
}

#[test]
fn match_rejects_conflicting_volumes_and_respects_separation() {
    let c = fixture();
    let volume = |v| json!({"series":[{"name":"Meadow","sequence":v}],"subtitle":"Unabridged"});
    add(&c, "epub", "house", "epub", volume("1"));
    add(&c, "audio", "house", "audio", volume("3"));
    reconcile(&c).unwrap();
    assert_eq!(count(&c, "pairs"), 0);
    c.execute_batch("UPDATE metadata SET data=json_set(data,'$.series[0].sequence','1');
        UPDATE metadata SET data=json_set(data,'$.series[1]',json_object('name',' Coast ','sequence',CASE item WHEN 'audio' THEN '1' ELSE '2' END));").unwrap();
    reconcile(&c).unwrap();
    assert_eq!(count(&c, "pairs"), 0);
    c.execute("UPDATE metadata SET data=json_set(json_remove(data,'$.series'),'$.volume','2') WHERE item='audio'",[]).unwrap();
    reconcile(&c).unwrap();
    assert_eq!(count(&c, "pairs"), 0);
    c.execute(
        "UPDATE metadata SET data=json_set(data,'$.volume','1') WHERE item='audio'",
        [],
    )
    .unwrap();
    reconcile(&c).unwrap();
    expect(&c, "peer", "epub", "audio");
    c.execute_batch(
        "INSERT INTO work(id,owner,item,ebook,kind,state,claim,bitrate,channels,updated)
        VALUES('old','peer','audio','epub','align','running','worker',0,0,0);
        UPDATE items SET active=0 WHERE id='epub';",
    )
    .unwrap();
    add(&c, "new", "house", "epub", volume("1"));
    reconcile(&c).unwrap();
    expect(&c, "peer", "new", "audio");
    assert_eq!(count(&c, "work WHERE state='canceled' AND claim=''"), 1);
    c.execute_batch(
        "INSERT INTO work(id,owner,item,ebook,kind,state,bitrate,channels,updated)
        SELECT 'new','peer',audio,ebook,'align','queued',0,0,0 FROM pairs WHERE ebook='new';
        DELETE FROM pairs; INSERT INTO separated VALUES('new','audio');",
    )
    .unwrap();
    reconcile(&c).unwrap();
    assert_eq!(count(&c, "pairs"), 0);
}

#[test]
fn suggestions_are_reciprocal_visible_unique_and_eligible() {
    for (draft, target) in [("epub", "audio"), ("audio", "epub")] {
        let c = fixture();
        let suggest =
            |owner, info: &Value| suggestion(&c, owner, draft, "  Meadow ", "ANN", info).unwrap();
        add(&c, "hidden", "other", target, json!({}));
        add(&c, "personal", "bob", target, json!({}));
        assert_eq!(suggest("alice", &json!({})), None);
        add(
            &c,
            "visible",
            "house",
            target,
            json!({"language":"en","volume":1}),
        );
        assert_eq!(suggest("alice", &json!({})), Some("visible".to_owned()));
        assert_eq!(suggest("bob", &json!({})), None);
        for info in [
            json!({"volume":2}),
            json!({"language":"de"}),
            json!({"abridged":true}),
            json!({"translator":"Ann"}),
        ] {
            assert_eq!(suggest("alice", &info), None);
        }
        c.execute("INSERT INTO grants VALUES('alice','other')", [])
            .unwrap();
        assert_eq!(suggest("alice", &json!({})), None);
        c.execute("UPDATE items SET active=2 WHERE id='hidden'", [])
            .unwrap();
        assert_eq!(suggest("alice", &json!({})), Some("visible".to_owned()));
        add(&c, "same", "house", draft, json!({}));
        assert_eq!(suggest("alice", &json!({})), None);
        c.execute("UPDATE users SET active=0 WHERE id='alice'", [])
            .unwrap();
        assert_eq!(suggest("alice", &json!({})), None);
    }
}

#[test]
fn private_pair_is_invisible_to_legacy_and_grant_changes_are_local() {
    let c = fixture();
    add(&c, "audio", "house", "audio", json!({}));
    add(
        &c,
        "mine",
        "alice",
        "epub",
        json!({"genres":["Private genre"]}),
    );
    reconcile(&c).unwrap();
    expect(&c, "alice", "mine", "audio");
    assert_eq!(count(&c, "book_genres WHERE user='peer'"), 0);
    let alice = user("alice");
    assert_eq!(binding_rev(&c, "alice", "audio").unwrap(), 1);
    libraries::restrict(&c, &alice, true).unwrap();
    assert!(hidden_pair(&c, "alice", "audio").unwrap());
    assert_eq!(pair_rev(&c, "alice", "audio").unwrap(), 0);
    assert!(pairs(&c, "alice").is_empty());
    assert_eq!(count(&c, "book_genres"), 0);
    c.execute_batch("DELETE FROM grants WHERE user='peer';")
        .unwrap();
    assert_eq!(binding_rev(&c, "alice", "audio").unwrap(), 1);
    c.execute("DELETE FROM grants WHERE user='alice'", [])
        .unwrap();
    assert_eq!(binding_rev(&c, "alice", "audio").unwrap(), 1);
    c.execute("INSERT INTO grants VALUES('alice','house')", [])
        .unwrap();
    assert_eq!(binding_rev(&c, "alice", "audio").unwrap(), 1);
    assert_eq!(pair_rev(&c, "alice", "audio").unwrap(), 0);
}

#[test]
fn existing_shared_clocks_are_migrated_without_invalidating_ties() {
    let c = fixture();
    add(&c, "text", "house", "epub", json!({}));
    add(&c, "audio", "house", "audio", json!({}));
    c.execute_batch(
        "INSERT INTO pairs VALUES('text','audio',1);
      DELETE FROM native_versions;
      INSERT INTO native_versions VALUES('pair','','text',7,7),('pair','','audio',9,9);
      INSERT INTO native_tie VALUES('alice','text','audio',2,3,'map',7,NULL);",
    )
    .unwrap();
    for _ in 0..2 {
        c.execute_batch(include_str!("../native/schema.sql"))
            .unwrap();
    }
    assert_eq!(binding_rev(&c, "alice", "text").unwrap(), 7);
    assert_eq!(binding_rev(&c, "alice", "audio").unwrap(), 9);
    assert_eq!(count(&c, "native_tie"), 1);
    libraries::restrict(&c, &user("alice"), true).unwrap();
    assert_eq!(pair_rev(&c, "alice", "text").unwrap(), 7);
    assert_eq!(pair_rev(&c, "alice", "audio").unwrap(), 9);
}

#[test]
fn switching_private_alternatives_does_not_rejoin_the_displaced_baseline() {
    let c = fixture();
    add(&c, "audio", "house", "audio", json!({}));
    add(&c, "text", "house", "epub", json!({}));
    add(&c, "mine", "alice", "epub", json!({}));
    add(&c, "second", "alice", "epub", json!({}));
    reconcile(&c).unwrap();
    let alice = user("alice");
    let audio = book(&c, "alice", "audio").unwrap();
    join(&c, &alice, &audio, "mine", false).unwrap();
    let rev = pair_rev(&c, "alice", "text").unwrap();
    let shared = revision(&c, "alice", "audio", "shared_pair").unwrap();
    add(&c, "another", "alice", "audio", json!({}));
    let second = book(&c, "alice", "second").unwrap();
    join(&c, &alice, &second, "another", false).unwrap();
    join(&c, &alice, &audio, "second", false).unwrap();
    expect(&c, "alice", "second", "audio");
    assert_eq!(pair_rev(&c, "alice", "text").unwrap(), rev);
    assert_eq!(
        revision(&c, "alice", "audio", "shared_pair").unwrap(),
        shared
    );
    assert_eq!(pair_rev(&c, "bob", "audio").unwrap(), 1);
    expect(&c, "bob", "text", "audio");
}

#[test]
fn reader_works_groups_displaced_editions_without_creating_a_second_pair() {
    let c = fixture();
    add(&c, "audio", "house", "audio", json!({}));
    add(&c, "mine", "alice", "epub", json!({"genres":["Solo"]}));
    add(&c, "theirs", "bob", "epub", json!({"genres":["Quiet"]}));
    reconcile(&c).unwrap();
    c.execute("UPDATE items SET library='house' WHERE id='theirs'", [])
        .unwrap();
    reconcile(&c).unwrap();
    expect(&c, "alice", "mine", "audio");
    expect(&c, "bob", "theirs", "audio");
    assert_eq!(
        count(&c, "reader_works WHERE user='alice' AND work='mine'"),
        3
    );
    assert_eq!(
        count(&c, "reader_works WHERE user='peer' AND work='theirs'"),
        2
    );
    assert_eq!(
        count(&c, "book_genres WHERE user='alice' AND work='mine'"),
        2
    );
    let audio = book(&c, "alice", "audio").unwrap();
    let alternatives = choices(&c, &user("alice"), &audio).unwrap();
    assert_eq!(
        alternatives
            .iter()
            .map(|x| x.id.as_str())
            .collect::<Vec<_>>(),
        vec!["mine", "audio", "theirs"]
    );
    let shared = book(&c, "alice", "theirs").unwrap();
    assert_eq!(companion(&c, &user("alice"), &shared).unwrap(), None);
    libraries::filter(&c, "shared").unwrap();
    assert_eq!(
        count(&c, "reader_works WHERE user='alice' AND work='mine'"),
        0
    );
    assert_eq!(
        count(&c, "book_genres WHERE user='alice' AND name='Solo'"),
        0
    );
    assert_eq!(
        count(&c, "reader_works WHERE user='alice' AND item=work"),
        2
    );
}

#[test]
fn reader_works_collapses_only_ordered_identical_files_in_scope() {
    let c = fixture();
    for (item, library) in [
        ("audio", "house"),
        ("mine", "alice"),
        ("reverse", "alice"),
        ("length", "alice"),
        ("hidden", "bob"),
    ] {
        add(&c, item, library, "audio", json!({}));
        let first = json!({"digest":"a".repeat(64),"bytes":10,"rel":item});
        let next = json!({"digest":"b".repeat(64),"bytes":if item=="length"{21}else{20}});
        let tracks = if item == "reverse" {
            json!([next, first])
        } else {
            json!([first, next])
        };
        c.execute(
            "UPDATE items SET tracks=? WHERE id=?",
            params![tracks.to_string(), item],
        )
        .unwrap();
    }
    let works = |owner: &str| {
        c.query_row(
            "SELECT count(DISTINCT work) FROM reader_works WHERE user=?",
            [owner],
            |r| r.get::<_, i64>(0),
        )
        .unwrap()
    };
    assert_eq!(works("alice"), 3);
    assert_eq!(works("bob"), 1);
    assert_eq!(works("peer"), 1);
    assert_eq!(
        count(&c, "reader_works WHERE user='alice' AND work='audio'"),
        2
    );
    assert_eq!(
        count(&c, "reader_works WHERE user='alice' AND item='hidden'"),
        0
    );
    libraries::filter(&c, "private").unwrap();
    assert_eq!(works("alice"), 3);
    assert_eq!(
        count(&c, "reader_works WHERE user='alice' AND work='audio'"),
        0
    );
}

#[test]
fn reader_works_collapses_ebooks_with_the_same_text() {
    let c = fixture();
    add(&c, "audio", "house", "audio", json!({}));
    add(&c, "old", "house", "epub", json!({}));
    reconcile(&c).unwrap();
    expect(&c, "alice", "old", "audio");
    for (item, library) in [
        ("copy", "house"),
        ("hidden", "bob"),
        ("loose", "house"),
        ("spare", "house"),
    ] {
        add(&c, item, library, "epub", json!({"author":"Someone"}));
    }
    c.execute_batch(
        "INSERT INTO same_text VALUES('old','copy'),('copy','old'),('hidden','old'),('old','hidden'),
        ('loose','spare'),('spare','loose')",
    )
    .unwrap();
    let work = |user: &str, item: &str| {
        c.query_row(
            "SELECT work FROM reader_works WHERE user=? AND item=?",
            [user, item],
            |r| r.get::<_, String>(0),
        )
        .optional()
        .unwrap()
    };
    // The joined copy leads its group, and no copy gains a companion.
    for item in ["audio", "old", "copy"] {
        assert_eq!(work("alice", item).as_deref(), Some("old"));
    }
    assert_eq!(work("alice", "hidden"), None);
    assert_eq!(work("bob", "hidden").as_deref(), Some("old"));
    assert_eq!(work("alice", "spare"), work("alice", "loose"));
    let copy = book(&c, "alice", "copy").unwrap();
    assert_eq!(companion(&c, &user("alice"), &copy).unwrap(), None);
    assert_eq!(choices(&c, &user("alice"), &copy).unwrap().len(), 3);
    c.execute_batch("DELETE FROM metadata WHERE item='loose'; DELETE FROM items WHERE id='loose'")
        .unwrap();
    assert_eq!(count(&c, "same_text WHERE 'loose' IN (item,twin)"), 0);
}

#[tokio::test]
async fn legacy_finish_reset_import_and_replay_cannot_touch_the_hidden_companion() {
    use axum::{
        body::{Body, to_bytes},
        http::Request,
    };
    use tower::ServiceExt;
    let temp = tempfile::tempdir().unwrap();
    let store = Store::new(&temp.path().join("state"), true).unwrap();
    store.init().unwrap();
    let app = crate::http::router(store.clone()).unwrap();
    let c = store.connect().unwrap();
    c.execute_batch(
        "UPDATE library_policy SET enabled=1;
        INSERT INTO users VALUES('alice','Alice','unused',1,1,'user');
        INSERT INTO libraries VALUES('house','Household','/shared');
        INSERT INTO grants VALUES('alice','house');",
    )
    .unwrap();
    for login in ["modern", "legacy"] {
        c.execute(
            "INSERT INTO logins VALUES(?1,'alice',?2,?1,9999999999999,9999999999999)",
            params![login, digest(login)],
        )
        .unwrap();
    }
    c.execute("INSERT INTO private_sessions VALUES('modern')", [])
        .unwrap();
    add(&c, "audio", "house", "audio", json!({}));
    add(&c, "private-ebook", "alice", "epub", json!({}));
    let tracks = json!([{"rel":"track.mp3","mime":"audio/mpeg","bytes":10,"secs":20.0,"title":"Track","disc":1,
        "digest":"b".repeat(64),"stamp":"stamp","album":"album","author":"Ann"}]);
    c.execute(
        "UPDATE items SET tracks=? WHERE id='audio'",
        [tracks.to_string()],
    )
    .unwrap();
    let audio = book(&c, "alice", "audio").unwrap();
    let generation = crate::catalog::recording(&audio.tracks);
    c.execute(
        "INSERT INTO native_text VALUES('private-ebook',?,'[0]',NULL,'')",
        [crate::catalog::recording(&[])],
    )
    .unwrap();
    c.execute(
        "INSERT INTO reading VALUES('alice','private-ebook',0,3,1,1,0)",
        [],
    )
    .unwrap();
    reconcile(&c).unwrap();
    let post = async |login: &str, request: &Value, status: u16| {
        let req = Request::builder()
            .uri("/v1/change")
            .method("POST")
            .header("authorization", format!("Bearer {login}"))
            .header("content-type", "application/json")
            .body(Body::from(request.to_string()))
            .unwrap();
        let response = app.clone().oneshot(req).await.unwrap();
        assert_eq!(response.status(), status, "{request}");
        String::from_utf8(
            to_bytes(response.into_body(), 1024 * 128)
                .await
                .unwrap()
                .to_vec(),
        )
        .unwrap()
    };
    for (base, action) in [(0, "finish"), (1, "reset")] {
        let request = json!({"id":id(),"kind":"place","item":"audio","generation":generation,"base":base,
            "seconds":0.0,"action":action,"pairRevision":0});
        let result = post("legacy", &request, 200).await;
        assert!(!result.contains("private-ebook") && !result.contains("otherPlace"));
        assert_eq!(
            count(
                &c,
                "reading WHERE revision=1 AND paragraph=3 AND finished=0"
            ),
            1
        );
    }
    let import = json!({"id":id(),"kind":"import","item":"audio","generation":generation,"base":2,
            "action":"replace","confirmed":true,"seconds":0.0,"pairRevision":0});
    post("legacy", &import, 409).await;
    let finish = json!({"id":id(),"kind":"place","item":"audio","generation":generation,"base":2,
        "seconds":0.0,"action":"finish","pairRevision":1,"otherBase":1});
    let result = post("modern", &finish, 200).await;
    assert!(result.contains("otherPlace"));
    assert_eq!(result, post("modern", &finish, 200).await);
    c.execute("UPDATE items SET active=2 WHERE id='private-ebook'", [])
        .unwrap();
    assert!(!post("modern", &finish, 409).await.contains("otherPlace"));
    c.execute("UPDATE items SET active=1 WHERE id='private-ebook'", [])
        .unwrap();
    assert_eq!(result, post("modern", &finish, 200).await);
    let refused = post("legacy", &finish, 409).await;
    assert!(!refused.contains("otherPlace"));
    assert_eq!(count(&c, "reading WHERE revision=2 AND finished=1"), 1);
}

#[tokio::test]
async fn chooser_names_only_visible_alternatives_and_the_affected_reader() {
    use axum::{
        body::{Body, to_bytes},
        http::Request,
    };
    use tower::ServiceExt;
    let temp = tempfile::tempdir().unwrap();
    let store = Store::new(&temp.path().join("state"), true).unwrap();
    store.init().unwrap();
    let app = crate::http::router(store.clone()).unwrap();
    let c = store.connect().unwrap();
    c.execute_batch("UPDATE library_policy SET enabled=1;
        INSERT INTO users VALUES('alice','Alice','unused',1,1,'user'),('bob','Bob','unused',1,1,'user');
        INSERT INTO libraries VALUES('house','Household','/shared');
        INSERT INTO grants VALUES('alice','house'),('bob','house');").unwrap();
    let raw = token();
    c.execute(
        "INSERT INTO logins VALUES('web','alice',?,'web',9999999999999,9999999999999)",
        [access(&raw)],
    )
    .unwrap();
    add(&c, "audio", "house", "audio", json!({}));
    add(&c, "ebook", "house", "epub", json!({}));
    add(&c, "mine", "alice", "epub", json!({}));
    add(
        &c,
        "hidden-peer-item-id",
        "bob",
        "epub",
        json!({"title":"Meadow hidden"}),
    );
    reconcile(&c).unwrap();
    let page = async |path: &str| {
        let request = Request::builder()
            .uri(path)
            .header("cookie", format!("{COOKIE}={raw}"))
            .body(Body::empty())
            .unwrap();
        let response = app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), 200);
        String::from_utf8(
            to_bytes(response.into_body(), 1024 * 128)
                .await
                .unwrap()
                .to_vec(),
        )
        .unwrap()
    };
    let choices = page("/join/audio").await;
    assert!(choices.contains("Meadow by Ann in Private") && choices.contains("Use my edition"));
    assert!(!choices.contains("Meadow hidden") && !choices.contains("hidden-peer-item-id"));
    let empty = page("/join/audio?q=absent").await;
    assert!(empty.contains("No available editions found."));
}

fn preserve_history(c: &Connection) {
    c.execute_batch(
        "INSERT INTO native_tie VALUES('alice','text','audio',2,3,'map',1,'{}');
        INSERT INTO native_migration VALUES('alice','text','audio','text',2,1,'hold');
        INSERT INTO native_follow VALUES('alice','text','audio','together');
        INSERT INTO native_previous VALUES('alice','text',2,'audio',3,'{}');
        INSERT INTO native_way_back VALUES('alice','audio','text','ag','eg',1,3,'{}',NULL,'map');
        INSERT INTO work(id,owner,item,ebook,kind,state,bitrate,channels,updated)
          VALUES('map','alice','audio','text','align','ready',0,0,0);
        DELETE FROM pending_timings;",
    )
    .unwrap();
    c.execute(
        "INSERT INTO native_maps VALUES('map',?1,?1,'[]',1)",
        [crate::catalog::recording(&[])],
    )
    .unwrap();
    c.execute("INSERT INTO native_cues VALUES('map',1000,0,0,0)", [])
        .unwrap();
}

fn check_history(c: &Connection, expected: i64) {
    for table in [
        "native_tie",
        "native_migration",
        "native_follow",
        "native_previous",
        "native_way_back",
    ] {
        assert_eq!(
            count(c, &format!("{table} WHERE user='alice'")),
            expected,
            "{table}"
        );
    }
}

#[test]
fn temporarily_missing_or_revoked_companions_suspend_authorization_and_preserve_history() {
    for private in [true, false] {
        let c = fixture();
        add(
            &c,
            "text",
            if private { "alice" } else { "house" },
            "epub",
            json!({}),
        );
        add(&c, "audio", "other", "audio", json!({}));
        c.execute("INSERT INTO grants VALUES('alice','other')", [])
            .unwrap();
        reconcile(&c).unwrap();
        expect(&c, "alice", "text", "audio");
        preserve_history(&c);
        let text = book(&c, "alice", "text").unwrap();
        let audio = book(&c, "alice", "audio").unwrap();
        let map = || jobs::map_id(&c, &user("alice"), &text, &audio).unwrap();
        assert_eq!(map().as_deref(), Some("map"));
        let unchanged = || {
            check_history(&c, 1);
            assert_eq!(binding_rev(&c, "alice", "text").unwrap(), 1);
            assert_eq!(binding_rev(&c, "alice", "audio").unwrap(), 1);
            assert_eq!(count(&c, "native_pair_state WHERE user='alice'"), 1);
        };
        let hidden = || {
            unchanged();
            assert_eq!(map(), None);
            assert!(suspended(&c, "alice", "text").unwrap());
            assert!(pairs(&c, "alice").is_empty());
            assert!(book(&c, "alice", "audio").is_err());
            assert_eq!(count(&c, "reader_maps WHERE user='alice'"), 0);
            assert_eq!(count(&c, "reader_analysis WHERE user='alice'"), 0);
        };
        let back = || {
            unchanged();
            assert_eq!(map().as_deref(), Some("map"));
            expect(&c, "alice", "text", "audio");
            assert!(!suspended(&c, "alice", "text").unwrap());
            assert_eq!(
                count(&c, "reader_maps WHERE user='alice' AND id='map' AND pair=1"),
                1
            );
            assert_eq!(count(&c, "pending_timings WHERE user='alice'"), 1);
            c.execute("DELETE FROM pending_timings", []).unwrap();
        };
        c.execute("UPDATE items SET active=2 WHERE id='audio'", [])
            .unwrap();
        reconcile(&c).unwrap();
        hidden();
        assert_eq!(
            count(
                &c,
                "native_versions WHERE kind='pair_visibility' AND user='alice'"
            ),
            2
        );
        c.execute_batch(include_str!("../native/schema.sql"))
            .unwrap();
        hidden();
        c.execute("UPDATE items SET active=1 WHERE id='audio'", [])
            .unwrap();
        back();
        c.execute(
            "DELETE FROM grants WHERE user='alice' AND library='other'",
            [],
        )
        .unwrap();
        reconcile(&c).unwrap();
        hidden();
        c.execute_batch(include_str!("../native/schema.sql"))
            .unwrap();
        hidden();
        c.execute("INSERT INTO grants VALUES('alice','other')", [])
            .unwrap();
        back();
    }
}

#[test]
fn suspended_pair_expires_on_separation_replacement_retirement_or_generation_change() {
    for change in [
        "DELETE FROM pairs",
        "UPDATE items SET active=0 WHERE id='audio'",
        "UPDATE items SET digest='changed' WHERE id='audio'",
        "UPDATE items SET library=(SELECT library FROM private_libraries WHERE owner='bob') WHERE id='audio'",
        "INSERT INTO user_pairs VALUES('alice','text','replacement',1)",
    ] {
        let c = fixture();
        add(&c, "text", "house", "epub", json!({}));
        add(&c, "audio", "other", "audio", json!({}));
        c.execute("INSERT INTO grants VALUES('alice','other')", [])
            .unwrap();
        reconcile(&c).unwrap();
        preserve_history(&c);
        add(
            &c,
            "replacement",
            "alice",
            "audio",
            json!({"title":"Different"}),
        );
        c.execute(
            "DELETE FROM grants WHERE user='alice' AND library='other'",
            [],
        )
        .unwrap();
        check_history(&c, 1);
        c.execute_batch(change).unwrap();
        check_history(&c, 0);
        assert_eq!(
            count(&c, "native_pair_state WHERE user='alice' AND audio='audio'"),
            0,
            "{change}"
        );
        assert!(binding_rev(&c, "alice", "text").unwrap() > 1);
        if change.contains("replacement") {
            expect(&c, "alice", "text", "replacement");
        }
    }
}

#[test]
fn reactivation_tracks_a_baseline_added_while_the_account_was_disabled() {
    let c = fixture();
    add(&c, "text", "house", "epub", json!({}));
    add(&c, "audio", "house", "audio", json!({}));
    c.execute("UPDATE users SET active=0 WHERE id='alice'", [])
        .unwrap();
    reconcile(&c).unwrap();
    assert!(pairs(&c, "alice").is_empty());
    assert_eq!(count(&c, "native_pair_state WHERE user='alice'"), 0);
    c.execute("UPDATE users SET active=1 WHERE id='alice'", [])
        .unwrap();
    expect(&c, "alice", "text", "audio");
    assert_eq!(binding_rev(&c, "alice", "audio").unwrap(), 1);
    preserve_history(&c);
    c.execute("UPDATE users SET active=0 WHERE id='alice'", [])
        .unwrap();
    assert!(pairs(&c, "alice").is_empty());
    c.execute("UPDATE users SET active=1 WHERE id='alice'", [])
        .unwrap();
    check_history(&c, 1);
    assert_eq!(binding_rev(&c, "alice", "audio").unwrap(), 1);
    c.execute("DELETE FROM pairs", []).unwrap();
    check_history(&c, 0);
    assert_eq!(binding_rev(&c, "alice", "audio").unwrap(), 2);
}

#[test]
fn upgrade_with_a_missing_grant_seeds_the_existing_v4_pair_and_clocks() {
    let c = fixture();
    add(&c, "text", "house", "epub", json!({}));
    add(&c, "audio", "other", "audio", json!({}));
    c.execute_batch(
        "INSERT INTO pairs VALUES('text','audio',1);
         DROP TRIGGER native_pair_added;
         DELETE FROM native_versions;
         INSERT INTO native_versions VALUES('pair','','text',1,5),('pair','','audio',4,8);",
    )
    .unwrap();
    preserve_history(&c);
    c.execute_batch(include_str!("../native/schema.sql"))
        .unwrap();
    assert!(suspended(&c, "alice", "text").unwrap());
    assert_eq!(count(&c, "native_pair_state WHERE user='bob'"), 0);
    assert_eq!(count(&c, "reader_maps WHERE user='alice'"), 0);
    c.execute("INSERT INTO grants VALUES('alice','other')", [])
        .unwrap();
    expect(&c, "alice", "text", "audio");
    check_history(&c, 1);
    assert_eq!(binding_rev(&c, "alice", "text").unwrap(), 1);
    assert_eq!(binding_rev(&c, "alice", "audio").unwrap(), 4);
}
