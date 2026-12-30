use super::*;

mod v4;

fn user(name: &str) -> User {
    User {
        id: name.into(),
        name: name.into(),
        login: name.into(),
        download: true,
        role: if name == "manager" { "admin" } else { "user" }.into(),
    }
}

fn tracks(key: &str) -> String {
    json!([{"rel":"sample","mime":"application/epub+zip","bytes":100,
        "secs":80.0,"title":"sample","number":null,"total":null,"disc":0,"discs":null,
        "digest":digest(key),"stamp":"synthetic","album":"","author":""}])
    .to_string()
}

fn setup() -> Connection {
    let c = Connection::open_in_memory().unwrap();
    c.execute_batch("PRAGMA foreign_keys=ON; PRAGMA trusted_schema=OFF;")
        .unwrap();
    c.execute_batch(include_str!("../../../../schema.sql"))
        .unwrap();
    c.execute_batch(include_str!("../../../catalog.sql"))
        .unwrap();
    c.execute_batch(include_str!("../../schema.sql")).unwrap();
    c.execute_batch(include_str!("../../native/schema.sql"))
        .unwrap();
    c.execute_batch("INSERT INTO native_identity VALUES(1,'fixture',1,1);
        INSERT INTO users VALUES('alice','alice','unused',1,1,'user'),('bob','bob','unused',1,1,'user'),
            ('manager','manager','unused',1,1,'admin');
        UPDATE library_policy SET enabled=1;
        INSERT INTO libraries VALUES('shared','Household','/unused');
        INSERT INTO grants SELECT id,'shared' FROM users;
        INSERT INTO user_permissions(user,analyze,convert) VALUES ('alice',1,1),('bob',1,1);").unwrap();
    c.execute(
        "INSERT INTO items VALUES('audio','shared','audio',1,1,'Dune','Herbert','audio',?)",
        [tracks("recording")],
    )
    .unwrap();
    c.execute(
        "INSERT INTO items SELECT 'ebook-'||owner,library,'text',1,1,'Dune','Herbert','epub',?
      FROM private_libraries WHERE owner IN ('alice','bob')",
        [tracks("text")],
    )
    .unwrap();
    c.execute_batch(
        "INSERT INTO user_pairs SELECT owner,'ebook-'||owner,'audio',0 FROM private_libraries
        WHERE owner IN ('alice','bob');",
    )
    .unwrap();
    c
}

fn visible(c: &Connection, name: &str) -> Vec<String> {
    activity::visible_jobs(c)
        .unwrap()
        .query_map(params![name, "", true], |r| r.get::<_, String>(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
}
fn request(c: &Connection, name: &str) -> String {
    alignment(c, &user(name), "audio", &format!("ebook-{name}"), "start").unwrap()
}
fn worker<'a>(c: &'a Connection, store: &'a Store, task: &str) -> Job<'a> {
    Job {
        c,
        store,
        key: task.to_string(),
        claim: "worker".into(),
        kind: "timing".into(),
        bitrate: 0,
        channels: 0,
        cursor: 0,
        book: book(c, "alice", "audio").unwrap(),
        ebook: Some(book(c, "alice", "ebook-alice").unwrap()),
        started: Instant::now(),
        previous: 0.,
    }
}
fn write_map(j: &Job) {
    j.c.execute(
        r#"INSERT INTO native_maps VALUES(?,?,?,'[{"words":120}]',0)"#,
        params![
            j.key,
            recording(&j.ebook.as_ref().unwrap().tracks),
            recording(&j.book.tracks)
        ],
    )
    .unwrap();
    j.c.execute("INSERT INTO native_cues VALUES(?,1000,1,0,1)", [&j.key])
        .unwrap();
}
fn map(c: &Connection, name: &str, ebook: &str) -> Option<String> {
    map_id(
        c,
        &user(name),
        &book(c, name, ebook).unwrap(),
        &book(c, name, "audio").unwrap(),
    )
    .unwrap()
}
fn count(c: &Connection, sql: &str) -> i64 {
    c.query_row(sql, [], |r| r.get(0)).unwrap()
}

#[test]
fn same_bytes_one_worker_independent_handles_and_cancellation() {
    let c = setup();
    let store = Store(PathBuf::new());
    let alice = request(&c, "alice");
    let task = claim(&c, &alice, "worker").unwrap();
    let j = worker(&c, &store, &task);
    let bob = request(&c, "bob");
    assert_eq!(count(&c, "SELECT count(*) FROM timing_tasks"), 1);
    assert_eq!(visible(&c, "alice"), std::slice::from_ref(&alice));
    assert_eq!(visible(&c, "bob"), std::slice::from_ref(&bob));
    assert!(visible(&c, "manager").is_empty());
    assert!(alignment(&c, &user("manager"), "audio", &alice, "cancel").is_err());
    assert!(alignment(&c, &user("bob"), "audio", &alice, "cancel").is_err());
    assert!(alignment(&c, &user("alice"), "audio", &task, "cancel").is_err());
    j.checkpoint(20, 4).unwrap();
    assert_eq!(
        count(
            &c,
            "SELECT count(*) FROM work WHERE kind='align' AND state='running' AND cursor=4"
        ),
        2
    );
    alignment(&c, &user("alice"), "audio", &alice, "cancel").unwrap();
    j.checkpoint(60, 12).unwrap();
    write_map(&j);
    finish(&c, &task, "worker", "ready", "").unwrap();
    assert_eq!(map(&c, "bob", "ebook-bob"), Some(bob.clone()));
    assert_eq!(map(&c, "alice", "ebook-alice"), None);
    assert_eq!(visible(&c, "alice"), std::slice::from_ref(&alice));
    assert_eq!(
        count(&c, "SELECT count(*) FROM work WHERE state='canceled'"),
        1
    );
    let retried = request(&c, "alice");
    assert_ne!(retried, task);
    assert_ne!(retried, bob);
    assert_eq!(map(&c, "alice", "ebook-alice"), Some(retried));
    assert_eq!(count(&c, "SELECT count(*) FROM native_cues"), 1);
    assert_eq!(
        count(
            &c,
            "SELECT count(*) FROM bound_cues c JOIN work w ON w.id=c.job WHERE kind='align'"
        ),
        2
    );
    assert_eq!(
        count(&c, "SELECT count(*) FROM work WHERE state='queued'"),
        0
    );
}

#[test]
fn promotion_keeps_preference_and_reuses_completed_timings() {
    let c = setup();
    let store = Store(PathBuf::new());
    c.execute(
        "UPDATE items SET digest='translation',tracks=? WHERE id='ebook-bob'",
        [tracks("another translation")],
    )
    .unwrap();
    let alice = request(&c, "alice");
    let bob = request(&c, "bob");
    assert_eq!(count(&c, "SELECT count(*) FROM timing_tasks"), 2);
    let task = claim(&c, &alice, "worker").unwrap();
    write_map(&worker(&c, &store, &task));
    finish(&c, &task, "worker", "ready", "").unwrap();
    assert_eq!(map(&c, "alice", "ebook-alice"), Some(alice.clone()));
    assert!(map(&c, "bob", "ebook-bob").is_none());
    c.execute_batch(
        "UPDATE items SET library='shared' WHERE id='ebook-alice';
        INSERT INTO pairs VALUES('ebook-alice','audio',1);",
    )
    .unwrap();
    bind_cached(&c).unwrap();
    assert_eq!(map(&c, "alice", "ebook-alice"), Some(alice.clone()));
    assert_eq!(visible(&c, "bob"), [bob]);
    assert!(map(&c, "bob", "ebook-alice").is_none());
    let promoted = map(&c, "manager", "ebook-alice").unwrap();
    assert_ne!(promoted, alice);
    assert_eq!(visible(&c, "manager"), [promoted]);
    assert_eq!(count(&c, "SELECT count(*) FROM timing_tasks"), 2);
    assert_eq!(
        count(&c, "SELECT count(*) FROM work WHERE state='queued'"),
        1
    );
    c.execute_batch("DELETE FROM grants WHERE user='manager'")
        .unwrap();
    assert!(visible(&c, "manager").is_empty());
}

#[test]
fn auto_uses_a_reader_and_honors_policy_grants_and_retry_limits() {
    let c = setup();
    let store = Store(PathBuf::new());
    c.execute_batch("UPDATE user_permissions SET analyze=0;")
        .unwrap();
    assert!(alignment(&c, &user("alice"), "audio", "ebook-alice", "start").is_err());
    automatic(&c).unwrap();
    assert_eq!(count(&c, "SELECT count(*) FROM work"), 0);
    c.execute_batch("INSERT INTO server_options VALUES('auto','yes');")
        .unwrap();
    automatic(&c).unwrap();
    automatic(&c).unwrap();
    let alice = visible(&c, "alice").pop().unwrap();
    assert_eq!(visible(&c, "bob").len(), 1);
    assert!(visible(&c, "manager").is_empty());
    let task = claim(&c, &alice, "worker").unwrap();
    let j = worker(&c, &store, &task);
    j.check().unwrap();
    c.execute_batch("DELETE FROM grants WHERE user='alice';")
        .unwrap();
    j.checkpoint(50, 9).unwrap();
    assert!(visible(&c, "alice").is_empty());
    c.execute_batch("UPDATE server_options SET value='no' WHERE name='auto';")
        .unwrap();
    assert!(j.check().is_err());
    c.execute_batch("UPDATE server_options SET value='yes' WHERE name='auto';")
        .unwrap();
    finish(&c, &task, "worker", "failed", PROCESSING_FAILED).unwrap();
    automatic(&c).unwrap();
    assert_eq!(
        count(
            &c,
            "SELECT count(*) FROM work WHERE kind='align' AND state='failed'"
        ),
        1
    );
    assert_eq!(
        count(&c, "SELECT count(*) FROM work WHERE state='queued'"),
        0
    );
}

#[test]
fn changing_pair_or_permissions_prevents_late_publication() {
    for revoke in [
        "UPDATE user_permissions SET analyze=0 WHERE user='alice'",
        "UPDATE users SET active=0 WHERE id='alice'",
        "DELETE FROM user_pairs WHERE user='alice'; INSERT INTO user_pairs VALUES('alice','ebook-alice','audio',0)",
        "UPDATE items SET digest='replaced' WHERE id='audio'",
    ] {
        let c = setup();
        let store = Store(PathBuf::new());
        let task = claim(&c, &request(&c, "alice"), "worker").unwrap();
        let j = worker(&c, &store, &task);
        write_map(&j);
        c.execute_batch(revoke).unwrap();
        assert!(j.check().is_err(), "{revoke}");
        finish(&c, &task, "worker", "ready", "").unwrap();
        assert_eq!(
            count(&c, "SELECT count(*) FROM work WHERE state='ready'"),
            0
        );
    }
}

#[test]
fn conversions_never_follow_a_change_of_audience() {
    let c = setup();
    let u = user("alice");
    c.execute_batch("UPDATE items SET library=(SELECT library FROM private_libraries WHERE owner='alice') WHERE id='audio';").unwrap();
    let b = book(&c, "alice", "audio").unwrap();
    let form = || CommandForm {
        op: "start".into(),
        kind: "m4b".into(),
        item: "audio".into(),
        bitrate: "source".into(),
        channels: 2,
        audience: audience(&c, &b).unwrap(),
        ..Default::default()
    };
    let stale = form();
    let job = apply(&c, &u, form()).unwrap();
    c.execute("UPDATE work SET state='ready' WHERE id=?", [&job])
        .unwrap();
    assert_eq!(visible(&c, "alice"), [job]);
    assert!(visible(&c, "manager").is_empty());
    c.execute_batch("UPDATE items SET library='shared' WHERE id='audio';")
        .unwrap();
    assert!(visible(&c, "manager").is_empty());
    assert!(visible(&c, "alice").is_empty());
    assert!(apply(&c, &u, stale).is_err());
}

#[test]
fn private_recordings_are_ordered_and_readers_have_independent_retries() {
    let c = setup();
    let track = |key| serde_json::from_str::<Value>(&tracks(key)).unwrap()[0].clone();
    let first = track("part 1");
    let second = track("part 2");
    let ordered = json!([first, second, first]).to_string();
    let reordered = json!([first, first, second]).to_string();
    c.execute_batch(
        "DELETE FROM user_pairs;
        UPDATE items SET library='shared' WHERE id='ebook-alice';",
    )
    .unwrap();
    c.execute("UPDATE items SET library=(SELECT library FROM private_libraries WHERE owner='alice'),tracks=? WHERE id='audio'",[&ordered]).unwrap();
    c.execute(
        "INSERT INTO items SELECT 'other',library,'other',1,1,'Dune','Herbert','audio',?
        FROM private_libraries WHERE owner='bob'",
        [reordered],
    )
    .unwrap();
    c.execute_batch("INSERT INTO user_pairs VALUES('alice','ebook-alice','audio',0),('bob','ebook-alice','other',0);").unwrap();
    let a = request(&c, "alice");
    let b = alignment(&c, &user("bob"), "other", "ebook-alice", "start").unwrap();
    assert_eq!(count(&c, "SELECT count(*) FROM timing_tasks"), 2);
    let task = claim(&c, &a, "worker").unwrap();
    assert!(
        matches(
            &c,
            &task,
            &book(&c, "alice", "ebook-alice").unwrap(),
            &book(&c, "alice", "audio").unwrap()
        )
        .unwrap()
    );
    assert!(
        !matches(
            &c,
            &task,
            &book(&c, "bob", "ebook-alice").unwrap(),
            &book(&c, "bob", "other").unwrap()
        )
        .unwrap()
    );
    finish(&c, &task, "worker", "failed", INFERENCE_FAILED).unwrap();
    assert_eq!(visible(&c, "bob"), [b]);
    assert!(visible(&c, "manager").is_empty());
    alignment(&c, &user("alice"), "audio", &a, "resume").unwrap();
    assert_eq!(claim(&c, &a, "retry").unwrap(), task);
}

#[test]
fn automatic_rotation_and_scoped_approvals() {
    let c = setup();
    c.execute_batch("INSERT INTO items SELECT 'later',library,'second',1,2,'Second','Herbert','audio',tracks FROM items WHERE id='audio';
        INSERT INTO items SELECT 'later-book',library,'other',1,2,'Second','Herbert','epub',tracks FROM items WHERE id='ebook-alice';
        INSERT INTO user_pairs VALUES('alice','later-book','later',0);
        INSERT INTO server_options VALUES('auto','yes');").unwrap();
    automatic(&c).unwrap();
    automatic(&c).unwrap();
    automatic(&c).unwrap();
    let owners = c
        .prepare("SELECT owner FROM work WHERE kind='align' ORDER BY rowid")
        .unwrap()
        .query_map([], |r| r.get::<_, String>(0))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    assert_eq!(owners, ["alice", "bob", "alice"]);

    let c = setup();
    let store = Store(PathBuf::new());
    c.execute_batch(
        "UPDATE items SET library='shared' WHERE id='ebook-alice';
        INSERT INTO pairs VALUES('ebook-alice','audio',1);
        UPDATE user_permissions SET analyze=0 WHERE user='alice';",
    )
    .unwrap();
    let a = request(&c, "alice");
    assert_eq!(visible(&c, "manager"), std::slice::from_ref(&a));
    assert!(visible(&c, "bob").is_empty());
    alignment(&c, &user("manager"), "audio", &a, "resume").unwrap();
    let task = claim(&c, &a, "worker").unwrap();
    let j = worker(&c, &store, &task);
    j.check().unwrap();
    c.execute_batch("UPDATE users SET role='user' WHERE id='manager';")
        .unwrap();
    assert!(j.check().is_err());
    finish(&c, &task, "worker", "ready", "").unwrap();
    assert_eq!(
        count(&c, "SELECT count(*) FROM work WHERE state='ready'"),
        0
    );
}

#[test]
fn private_completion_does_not_announce_hidden_work_to_an_unchanged_pair() {
    let c = setup();
    let store = Store(PathBuf::new());
    bind_cached(&c).unwrap();
    let task = claim(&c, &request(&c, "alice"), "worker").unwrap();
    write_map(&worker(&c, &store, &task));
    finish(&c, &task, "worker", "ready", "").unwrap();
    bind_cached(&c).unwrap();
    assert!(visible(&c, "bob").is_empty());
    assert!(map(&c, "bob", "ebook-bob").is_none());
    let b = request(&c, "bob");
    assert_eq!(map(&c, "bob", "ebook-bob"), Some(b));
    assert_eq!(count(&c, "SELECT count(*) FROM timing_tasks"), 1);
}

#[test]
fn restored_grant_cannot_resume_an_old_pair_claim() {
    let c = setup();
    let old = request(&c, "alice");
    alignment(&c, &user("alice"), "audio", &old, "pause").unwrap();
    c.execute_batch(
        "DELETE FROM grants WHERE user='alice';INSERT INTO grants VALUES('alice','shared');",
    )
    .unwrap();
    bind_cached(&c).unwrap();
    assert_eq!(
        count(&c, "SELECT count(*) FROM work WHERE state='canceled'"),
        1
    );
    assert!(alignment(&c, &user("alice"), "audio", &old, "resume").is_err());
    assert_ne!(request(&c, "alice"), old);
}

#[test]
fn replaced_pair_cannot_resume_an_old_pair_claim() {
    let c = setup();
    let old = request(&c, "alice");
    alignment(&c, &user("alice"), "audio", &old, "pause").unwrap();
    c.execute_batch(
        "DELETE FROM user_pairs WHERE user='alice';
        INSERT INTO user_pairs VALUES('alice','ebook-alice','audio',1);",
    )
    .unwrap();
    bind_cached(&c).unwrap();
    assert!(visible(&c, "alice").is_empty());
    assert!(alignment(&c, &user("alice"), "audio", &old, "resume").is_err());
    assert_ne!(request(&c, "alice"), old);
}

#[test]
fn paused_demand_can_take_a_completed_result_without_a_second_worker() {
    let c = setup();
    let store = Store(PathBuf::new());
    let alice = request(&c, "alice");
    let bob = request(&c, "bob");
    let task = claim(&c, &alice, "worker").unwrap();
    alignment(&c, &user("bob"), "audio", &bob, "pause").unwrap();
    write_map(&worker(&c, &store, &task));
    finish(&c, &task, "worker", "ready", "").unwrap();
    assert!(map(&c, "bob", "ebook-bob").is_none());
    alignment(&c, &user("bob"), "audio", &bob, "resume").unwrap();
    assert_eq!(map(&c, "bob", "ebook-bob"), Some(bob));
    assert_eq!(count(&c, "SELECT count(*) FROM timing_tasks"), 1);
    assert_eq!(
        count(&c, "SELECT count(*) FROM work WHERE state='queued'"),
        0
    );
}
