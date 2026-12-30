use super::*;

const OPT_IN: &str = "privateLibrariesV1";

async fn negotiate(p: &Pair, token: &str) -> Value {
    call(
        &p.app,
        "POST",
        "/v1/session/capabilities",
        token,
        json!({"capabilities":[OPT_IN]}),
        200,
    )
    .await
}

fn activate(p: &Pair) -> rusqlite::Connection {
    let c = p.store.connect().unwrap();
    c.execute("UPDATE library_policy SET enabled=1", [])
        .unwrap();
    c
}

fn private_recording(c: &rusqlite::Connection) {
    c.execute_batch("INSERT INTO items SELECT 'personal',p.library,'unique',1,i.added,'Quiet Water','Fern Green',i.kind,i.tracks
        FROM items i CROSS JOIN private_libraries p JOIN users u ON u.id=p.owner
        WHERE u.username='reader' AND i.kind='audio';
        INSERT INTO metadata(item,data,original,revision,updated,source)
        VALUES('personal','{\"series\":[{\"id\":\"quiet\",\"name\":\"Waterways\"}],\"genres\":[\"Lakes\"]}','{}',1,1,'user');").unwrap();
}

#[tokio::test]
async fn existing_logins_negotiate_separately_and_discard_old_snapshots() {
    let p = Pair::new().await;
    let c = activate(&p);
    let info = get(&p.app, "/v1/info", "", 200).await;
    assert_eq!(info[OPT_IN], true);
    let first = get(&p.app, "/v1/catalog", &p.reader, 200).await;
    assert_eq!(first[OPT_IN], false);
    assert_eq!(first["upload"], false);
    let delta = format!("/v1/changes?since={}", first["snapshot"].as_str().unwrap());
    let other = sign_in(&p.app, "reader").await;
    let old = other["accessToken"].as_str().unwrap();
    let admin = negotiate(&p, &p.token).await;
    assert_eq!(admin[OPT_IN], true);
    let before = get(&p.app, "/v1/catalog", &p.token, 200).await;
    private_recording(&c);
    assert_eq!(get(&p.app, "/v1/catalog", &p.token, 200).await, before);
    let opted = negotiate(&p, &p.reader).await;
    assert_eq!(opted[OPT_IN], true);
    assert_eq!(negotiate(&p, &p.reader).await, opted);
    get(&p.app, &delta, &p.reader, 410).await;
    let all = get(&p.app, "/v1/catalog", &p.reader, 200).await;
    assert_eq!(all["items"].as_array().unwrap().len(), 3);
    let mine = get(&p.app, "/v1/items/personal", &p.reader, 200).await;
    assert_eq!(mine["visibility"], "private");
    assert!(mine["libraryId"].is_string());
    for token in [old, &p.token] {
        let catalog = get(&p.app, "/v1/catalog", token, 200).await;
        assert_eq!(catalog["items"].as_array().unwrap().len(), 2);
        assert!(
            !catalog
                .to_string()
                .contains(mine["libraryId"].as_str().unwrap())
        );
        for path in [
            "/v1/items/personal",
            "/v1/covers/personal",
            "/v1/playback/personal/1",
            "/v1/files/personal/1",
        ] {
            get(&p.app, path, token, 404).await;
        }
    }
    // Even an opted-in owner's token is shared-only through the ABS adapter.
    for t in [old, &p.reader, &p.token] {
        get(&p.app, "/api/items/personal", t, 404).await;
        assert!(
            !get(&p.app, "/api/libraries", t, 200)
                .await
                .to_string()
                .contains("Private")
        );
    }
}

#[tokio::test]
async fn negotiated_preview_survives_activation_refresh_and_upload_pause() {
    let p = Pair::new().await;
    let c = activate(&p);
    private_recording(&c);
    let preview = call(
        &p.app,
        "POST",
        "/v1/session",
        "",
        json!({"username":"reader","password":PASSWORD,"preview":true,"capabilities":[OPT_IN]}),
        200,
    )
    .await;
    assert_eq!(preview[OPT_IN], true);
    let t = preview["accessToken"].as_str().unwrap();
    assert_eq!(
        get(&p.app, "/v1/catalog", t, 200).await["items"]
            .as_array()
            .unwrap()
            .len(),
        3
    );
    let active = call(&p.app, "POST", "/v1/activate", t, Value::Null, 200).await;
    assert_eq!(active[OPT_IN], true);
    c.execute("UPDATE library_policy SET enabled=2,default_private=1", [])
        .unwrap();
    assert!(
        c.execute("UPDATE library_policy SET enabled=0", [])
            .is_err()
    );
    let next = call(
        &p.app,
        "POST",
        "/v1/refresh",
        "",
        json!({"refreshToken":active["refreshToken"]}),
        200,
    )
    .await;
    assert_eq!(next[OPT_IN], true);
    assert_eq!(next["uploadOptions"]["defaultPrivate"], true);
    assert!(
        next["uploadOptions"]["destinations"]
            .as_array()
            .unwrap()
            .iter()
            .all(|v| v["visibility"] == "shared")
    );
    let fresh = next["accessToken"].as_str().unwrap();
    get(&p.app, "/v1/items/personal", fresh, 200).await;
    c.execute("UPDATE users SET active=0 WHERE username='reader'", [])
        .unwrap();
    get(&p.app, "/v1/items/personal", fresh, 401).await;
}

#[tokio::test]
async fn web_filters_before_grouping_and_never_shows_another_owners_book() {
    let p = Pair::new().await;
    let c = activate(&p);
    private_recording(&c);
    c.execute(
        "INSERT INTO user_pairs SELECT id,?,'personal',1 FROM users WHERE username='reader'",
        [p.e["id"].as_str().unwrap()],
    )
    .unwrap();
    let me = p.open_browser_as("reader").await;
    let peer = p.open_browser().await;
    for (path, label) in [
        ("/authors", "Fern Green"),
        ("/genres", "Lakes"),
        ("/series", "Waterways"),
        ("/library", "Quiet Water"),
    ] {
        for (scope, expected) in [("private", true), ("shared", false)] {
            let url = format!("{path}?scope={scope}");
            assert_eq!(
                p.browser(&url, &me, "", 200).await.1.contains(label),
                expected,
                "{url}"
            );
            assert!(
                !p.browser(&url, &peer, "", 200).await.1.contains(label),
                "{url}"
            );
        }
    }
    for path in [
        "/library?format=missing-ebook&scope=private",
        "/library?scope=private&q=Quiet",
    ] {
        assert!(
            p.browser(path, &me, "", 200)
                .await
                .1
                .contains("Quiet Water")
        );
    }
    for path in [
        "/library?format=missing-ebook",
        "/library?format=both&scope=private",
        "/library?scope=shared&q=Quiet",
    ] {
        assert!(
            !p.browser(path, &me, "", 200)
                .await
                .1
                .contains("Quiet Water")
        );
    }
    p.browser("/library?scope=unknown", &me, "", 400).await;
}

#[tokio::test]
async fn analysis_checks_both_audiences_even_on_receipt_replay() {
    let mut p = Pair::new().await;
    p.join().await;
    let c = activate(&p);
    negotiate(&p, &p.token).await;
    c.execute(
        "INSERT INTO managed_editions(item,bytes) SELECT id,1 FROM items",
        [],
    )
    .unwrap();
    let audio = p.item(&p.a).await;
    let mut op = Pair::op(
        &audio,
        "analysis",
        0,
        json!({"action":"start","audienceRevision":1}),
    );
    p.send(&op, 409).await;
    op["otherAudienceRevision"] = json!(2);
    p.send(&op, 409).await;
    op["otherAudienceRevision"] = json!(1);
    op["audienceRevision"] = json!(2);
    p.send(&op, 409).await;
    op["audienceRevision"] = json!(1);
    let first = p.send(&op, 200).await;
    assert_eq!(p.send(&op, 200).await, first);
    c.execute(
        "UPDATE managed_editions SET revision=revision+1 WHERE item=?",
        [p.e["id"].as_str()],
    )
    .unwrap();
    p.send(&op, 409).await;
}

#[tokio::test]
async fn web_analysis_form_expires_on_an_audience_change() {
    fn field<'a>(html: &'a str, name: &str) -> &'a str {
        html.split_once(&format!("name=\"{name}\" value=\""))
            .unwrap()
            .1
            .split('"')
            .next()
            .unwrap()
    }
    let mut p = Pair::new().await;
    p.join().await;
    let c = activate(&p);
    c.execute(
        "INSERT INTO managed_editions(item,bytes) SELECT id,1 FROM items",
        [],
    )
    .unwrap();
    let (audio, ebook) = (p.a["id"].as_str().unwrap(), p.e["id"].as_str().unwrap());
    let cookie = p.open_browser().await;
    let path = format!("/book/{audio}");
    let html = p.browser(&path, &cookie, "", 200).await.1;
    let post = |html: &str| {
        format!(
            "csrf={}&op=start&kind=align&item={audio}&key={ebook}&audience={}",
            field(html, "csrf"),
            field(html, "audience")
        )
    };
    c.execute(
        "UPDATE managed_editions SET revision=revision+1 WHERE item=?",
        [ebook],
    )
    .unwrap();
    p.browser("/web/work", &cookie, &post(&html), 409).await;
    let refreshed = p.browser(&path, &cookie, "", 200).await.1;
    p.browser("/web/work", &cookie, &post(&refreshed), 303)
        .await;
}

fn early_analysis_schema(c: &rusqlite::Connection) {
    // An early private-library database had no legacy flag. Its analysis
    // view also returned jobs from earlier revisions of the same pair.
    c.execute_batch(
        "DROP VIEW reader_maps;
        DROP VIEW reader_analysis;
        CREATE VIEW reader_analysis AS SELECT j.user,w.* FROM current_work w
            JOIN joined_books j ON j.ebook=w.ebook AND j.audio=w.item WHERE w.kind='align' AND w.owner=j.user;
        ALTER TABLE analysis_demand DROP COLUMN legacy;",
    )
    .unwrap();
}

#[tokio::test]
async fn paired_catalog_upgrades_early_private_analysis_demands() {
    let p = Pair::new().await;
    let c = activate(&p);
    negotiate(&p, &p.token).await;
    negotiate(&p, &p.reader).await;
    early_analysis_schema(&c);
    c.execute_batch(
        "UPDATE items SET library=(SELECT library FROM private_libraries p
            JOIN users u ON u.id=p.owner WHERE u.username='manager') WHERE kind='epub';
        INSERT INTO user_pairs SELECT p.owner,e.id,a.id,1 FROM items e
            JOIN private_libraries p USING(library) CROSS JOIN items a WHERE a.kind='audio';
        INSERT INTO work(id,owner,item,ebook,kind,state,bitrate,channels,updated)
            SELECT 'task',user,audio,ebook,'timing','failed',0,0,1 FROM joined_books
            UNION ALL SELECT 'old',user,audio,ebook,'align','failed',0,0,1 FROM joined_books;
        INSERT INTO timing_tasks VALUES('task','test','auto');
        INSERT INTO analysis_demand SELECT 'old','task',0,a.digest,e.digest,NULL FROM joined_books j
            JOIN items a ON a.id=j.audio JOIN items e ON e.id=j.ebook;",
    )
    .unwrap();
    let app = http::router(p.store.clone()).unwrap();
    let mine = get(&app, "/v1/catalog", &p.token, 200).await;
    assert_eq!(mine["items"].as_array().unwrap().len(), 2);
    for (item, mate) in [(&p.e, &p.a), (&p.a, &p.e)] {
        let path = format!("/v1/items/{}", item["id"].as_str().unwrap());
        let detail = get(&app, &path, &p.token, 200).await;
        assert_eq!(detail["pair"], mate["id"]);
        assert!(detail["analysis"].is_null());
        assert!(mine["items"].as_array().unwrap().contains(&detail));
    }
    let peer = get(&app, "/v1/catalog", &p.reader, 200).await;
    assert_eq!(peer["items"].as_array().unwrap().len(), 1);
    assert_eq!(peer["items"][0]["id"], p.a["id"]);
    assert!(peer["items"][0]["pair"].is_null());
    assert!(
        c.prepare("SELECT 1 FROM analysis_demand WHERE job='old' AND task='task' AND legacy=0")
            .unwrap()
            .exists([])
            .unwrap()
    );
}

#[tokio::test]
async fn paired_catalog_upgrades_keep_pre_activation_maps_shared() {
    let mut p = Pair::new().await;
    p.mapped().await;
    let c = p.store.connect().unwrap();
    early_analysis_schema(&c);
    c.execute_batch(
        "INSERT INTO timing_tasks VALUES('map-one','test','auto');
        INSERT INTO analysis_demand SELECT w.id,w.id,1,a.digest,e.digest,NULL FROM work w
            JOIN items a ON a.id=w.item JOIN items e ON e.id=w.ebook WHERE w.id='map-one';",
    )
    .unwrap();
    let app = http::router(p.store.clone()).unwrap();
    get(&app, "/v1/maps/map-one", &p.reader, 200).await;
    activate(&p);
    let restarted = http::router(p.store.clone()).unwrap();
    get(&restarted, "/v1/maps/map-one", &p.reader, 200).await;
}

#[tokio::test]
async fn direct_edits_during_a_suspended_pair_do_not_affect_its_returning_companion() {
    let mut p = Pair::new().await;
    p.join().await;
    let c = activate(&p);
    negotiate(&p, &p.token).await;
    let set_text = |active: i64| {
        c.execute(
            "UPDATE items SET active=? WHERE id=?",
            rusqlite::params![active, p.e["id"].as_str().unwrap()],
        )
        .unwrap();
    };
    set_text(2);
    let audio = p.item(&p.a).await;
    assert!(audio["pair"].as_str().unwrap_or_default().is_empty());
    for (kind, data) in [
        ("place", json!({"seconds":1.0})),
        ("rating", json!({"stars":4})),
    ] {
        let single = Pair::op(&audio, kind, 0, data);
        let mut paired = single.clone();
        paired["otherBase"] = json!(0);
        paired["id"] = json!(storage::id());
        p.send(&paired, 409).await;
        let receipt = p.send(&single, 200).await;
        assert_eq!(receipt["revision"], 1);
        assert!(receipt["otherRevision"].is_null());
    }
    set_text(1);
    let text = p.item(&p.e).await;
    let audio = p.item(&p.a).await;
    assert_eq!(audio["pair"], text["id"]);
    assert_eq!(text["ratingRevision"], 0);
    assert_eq!(text["place"]["revision"], 0);
    assert_eq!(audio["ratingRevision"], 1);
    assert_eq!(audio["place"]["seconds"], 1.0);
}
