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
async fn private_waveforms_reach_only_their_negotiated_owner() {
    let p = Pair::new().await;
    let c = activate(&p);
    private_recording(&c);
    let legacy = sign_in(&p.app, "reader").await;
    let legacy = legacy["accessToken"].as_str().unwrap();
    negotiate(&p, &p.reader).await;
    negotiate(&p, &p.token).await;
    let mut deltas = vec![];
    for token in [&p.reader, &p.token, legacy] {
        let v = get(&p.app, "/v1/catalog", token, 200).await;
        deltas.push(format!(
            "/v1/changes?since={}",
            v["snapshot"].as_str().unwrap()
        ));
    }
    c.execute(
        "INSERT INTO native_waveforms(item,generation,tried,levels) VALUES('personal',?,1,x'0102')",
        [p.a["generation"].as_str().unwrap()],
    )
    .unwrap();
    let path = "/v1/waveforms/personal";
    let mine = get(&p.app, &deltas[0], &p.reader, 200).await;
    assert_eq!(mine["items"].as_array().unwrap().len(), 1);
    assert_eq!(mine["items"][0]["waveform"], path);
    assert_eq!(get(&p.app, path, &p.reader, 200).await["count"], 2);
    // Neither an administrator nor the owner's older app learns about it.
    for (delta, token) in [(&deltas[1], p.token.as_str()), (&deltas[2], legacy)] {
        assert_eq!(get(&p.app, delta, token, 200).await["items"], json!([]));
        get(&p.app, path, token, 404).await;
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
    let mut p = Pair::new().await;
    p.join().await;
    let c = activate(&p);
    c.execute(
        "INSERT INTO managed_editions(item,bytes) SELECT id,1 FROM items",
        [],
    )
    .unwrap();
    let audio = p.a["id"].as_str().unwrap();
    let ebook = p.e["id"].as_str().unwrap();
    let cookie = p.open_browser().await;
    let path = format!("/book/{audio}");
    let html = p.browser(&path, &cookie, "", 200).await.1;
    let post = |html: &str| web_analysis_form(html, "start");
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

#[tokio::test]
async fn web_analysis_controls_expire_on_approval_pause_resume_and_replacement() {
    let mut p = Pair::new().await;
    p.join().await;
    let owner = p.open_browser_as("reader").await;
    let manager = p.open_browser().await;
    let book = format!("/book/{}", p.a["id"].as_str().unwrap());
    let post = async |cookie: &str, form: &str, code| {
        p.browser("/web/work", cookie, form, code).await;
    };
    let form = async |cookie: &str, path: &str, op: &str| {
        web_analysis_form(&p.browser(path, cookie, "", 200).await.1, op)
    };
    post(&owner, &form(&owner, &book, "start").await, 303).await;
    let job = p.item(&p.a).await["analysis"].clone();
    let id = job["id"].as_str().unwrap();
    let activity = format!("/activity?job={id}");
    let request = p.browser(&activity, &owner, "", 200).await.1;
    assert!(request.contains("Cancel request"));
    let cancel = web_analysis_form(&request, "cancel");
    post(&manager, &form(&manager, &activity, "resume").await, 303).await;
    post(&owner, &cancel, 409).await;
    let approved = p.browser(&activity, &owner, "", 200).await.1;
    assert!(approved.contains("Cancel analysis"));
    let cancel = web_analysis_form(&approved, "cancel");
    let missing = cancel.split("&analysis_revision=").next().unwrap();
    post(&owner, &format!("{missing}&op=cancel"), 409).await;
    for op in ["pause", "resume"] {
        post(&manager, &form(&manager, &activity, op).await, 303).await;
    }
    post(&owner, &cancel, 409).await;
    let live = p.item(&p.a).await["analysis"].clone();
    assert_eq!(live["id"], id);
    assert_eq!(live["state"], "queued");
    let cancel = form(&owner, &activity, "cancel").await;
    assert!(cancel.contains(&format!("analysis_revision={}", live["revision"])));
    // Progress alone doesn't stale the controls.
    p.store
        .connect()
        .unwrap()
        .execute("UPDATE work SET progress=7 WHERE id=?", [id])
        .unwrap();
    post(&owner, &cancel, 303).await;

    // The original detail URL can still be visited after replacement,
    // but even a fresh revision cannot authorize a different job.
    let again = form(&manager, &activity, "start").await;
    post(&manager, &again, 303).await;
    let new = p.item(&p.a).await["analysis"].clone();
    let fresh = new["id"].as_str().unwrap();
    assert_ne!(fresh, id);
    let latest = format!("/activity?job={fresh}");
    let cancel = form(&manager, &latest, "cancel").await;
    let wrong = cancel.replace(
        &format!("analysis_job={fresh}"),
        &format!("analysis_job={id}"),
    );
    post(&manager, &wrong, 409).await;
    post(&manager, &cancel, 303).await;
    post(&manager, &again, 409).await;
    let old = p.browser(&activity, &manager, "", 200).await.1;
    assert!(!old.contains("analysis_revision"));
    assert_eq!(p.item(&p.a).await["analysis"]["id"], fresh);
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

#[tokio::test]
async fn cancellation_is_scoped_to_the_visible_job_and_current_reader() {
    let mut p = Pair::new().await;
    p.join().await;
    p.store
        .user("peer", PASSWORD, &["Shelf".into()], true)
        .unwrap();
    let login = sign_in(&p.app, "peer").await;
    let peer = login["accessToken"].as_str().unwrap();
    let start = Pair::op(&p.a, "analysis", 0, json!({"action":"start"}));
    let job = call(&p.app, "POST", "/v1/change", &p.reader, start, 200).await;
    let item_url = format!("/v1/items/{}", p.a["id"].as_str().unwrap());
    for (token, allowed) in [(peer, false), (&p.reader, true), (&p.token, true)] {
        let item = get(&p.app, &item_url, token, 200).await;
        let task = &item["analysis"];
        assert_eq!(task["canCancel"], allowed);
        assert!(task.get("owner").is_none());
        let list = get(&p.app, "/v1/catalog", token, 200).await;
        assert_eq!(list["progressActionsV1"], true);
        for edition in list["items"].as_array().unwrap() {
            assert_eq!(edition["analysis"], *task);
        }
        let activity = get(&p.app, "/v1/activity", token, 200).await;
        let row = &activity["jobs"][0];
        assert_eq!(row["id"], job["job"]);
        assert_eq!(row["revision"], task["revision"]);
        assert!(row.get("owner").is_none());
        if !allowed {
            let cancel = Pair::op(
                &item,
                "analysis",
                task["revision"].as_i64().unwrap(),
                json!({"action":"cancel","job":task["id"]}),
            );
            call(&p.app, "POST", "/v1/change", token, cancel, 403).await;
        }
    }
    let approve = Pair::op(
        &p.a,
        "analysis",
        1,
        json!({"action":"approve","job":job["job"]}),
    );
    p.send(&approve, 200).await;
    let active = get(&p.app, &item_url, &p.reader, 200).await;
    assert_eq!(active["analysis"]["canCancel"], true);
    let cancel = Pair::op(
        &active,
        "analysis",
        2,
        json!({"action":"cancel","job":job["job"]}),
    );
    call(&p.app, "POST", "/v1/change", &p.reader, cancel, 200).await;
    assert_eq!(p.item(&p.e).await["analysis"]["canCancel"], false);
}
