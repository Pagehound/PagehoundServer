use super::*;
use rusqlite::params;

async fn command(app: &Router, t: &str, body: Value, status: u16) -> Value {
    let result = call(app, "POST", "/v1/manage", t, body, status).await;
    if status != 200 {
        assert_eq!(result["code"], status);
    }
    result
}
fn action<'a>(page: &'a Value, name: &str) -> &'a Value {
    page["sections"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|s| s["actions"].as_array().unwrap())
        .find(|a| a["id"] == name)
        .unwrap()
}
fn submit(area: &str, page: &Value, name: &str) -> Value {
    let a = action(page, name);
    let mut body = json!({"area":area,"action":name,"values":a["values"]});
    if let Some(rev) = page.get("revision") {
        body["revision"] = rev.clone()
    }
    body
}

#[tokio::test]
async fn source_is_the_default_for_admin_and_both_conversion_forms() {
    let p = Pair::new().await;
    let cookie = p.open_browser().await;
    let id = p.a["id"].as_str().unwrap();
    let url = format!("/convert/{id}");
    let c = p.store.connect().unwrap();
    let admin = command(&p.app, &p.token, json!({"area":"admin"}), 200).await;
    let fields = &action(&admin, "conversion")["fields"];
    assert_eq!(fields[1]["value"], "source");
    assert_eq!(fields[1]["choices"][0]["label"], "Match source");
    let req = json!({"area":"convert","id":id});
    let form = command(&p.app, &p.token, req.clone(), 200).await;
    let rate = &action(&form, "start")["fields"][1];
    assert_eq!(rate["value"], "source");
    assert_eq!(rate["choices"], fields[1]["choices"]);
    let html = p.browser(&url, &cookie, "", 200).await.1;
    assert!(html.contains(r#"selected value="source">Match source"#));
    let csrf = html
        .split_once("data-csrf=\"")
        .unwrap()
        .1
        .split('"')
        .next()
        .unwrap();
    let post = format!("csrf={csrf}&op=start&item={id}&kind=m4b&channels=2");
    for bad in ["", "&bitrate=0", "&bitrate=96x", "&bitrate=096"] {
        p.browser("/web/work", &cookie, &format!("{post}{bad}"), 400)
            .await;
    }
    let mut action_body = json!({"area":"convert","action":"start","id":id,"revision":form["revision"],
        "values":{"format":"m4b","channels":"2"}});
    command(&p.app, &p.token, action_body.clone(), 400).await;
    action_body["values"]["bitrate"] = json!("source");
    command(&p.app, &p.token, action_body, 200).await;
    let activity = json!({"area":"activity"});
    for op in ["pause", "resume", "cancel"] {
        let page = command(&p.app, &p.token, activity.clone(), 200).await;
        assert!(page.to_string().contains("Match source"));
        command(&p.app, &p.token, submit("activity", &page, op), 200).await;
    }
    p.browser("/web/work", &cookie, &format!("{post}&bitrate=source"), 303)
        .await;
    assert_eq!(
        c.query_row(
            "SELECT count(*) FROM work WHERE kind='m4b' AND bitrate=0",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        2
    );
    c.execute("INSERT INTO server_options VALUES ('bitrate','96')", [])
        .unwrap();
    let fixed = command(&p.app, &p.token, req, 200).await;
    assert_eq!(action(&fixed, "start")["fields"][1]["value"], "96");
    assert!(
        p.browser(&url, &cookie, "", 200)
            .await
            .1
            .contains(r#"selected value="96">96 kbps"#)
    );
}

#[tokio::test]
async fn conversions_use_audio_choices_and_activity_rejects_stale_controls() {
    let mut p = Pair::new().await;
    let query = json!({"area":"convert","id":p.a["id"]});
    command(&p.app, &p.reader, query.clone(), 403).await;
    command(
        &p.app,
        &p.token,
        json!({"area":"convert","id":p.e["id"]}),
        400,
    )
    .await;
    let form = command(&p.app, &p.token, query, 200).await;
    assert_eq!(form["changed"], false);
    let start = action(&form, "start");
    assert_eq!(start["fields"][0]["choices"].as_array().unwrap().len(), 1);
    let body = json!({"area":"convert","action":"start","id":p.a["id"],"revision":form["revision"],
        "values":{"format":"m4b","bitrate":"96","channels":"2"}});
    for (key, value) in [
        ("format", "align"),
        ("format", "mp3"),
        ("channels", "9"),
        ("channels", "01"),
        ("bitrate", "0"),
        ("item", "x"),
    ] {
        let mut invalid = body.clone();
        invalid["values"][key] = json!(value);
        command(&p.app, &p.token, invalid, 400).await;
    }
    assert_eq!(
        command(&p.app, &p.token, body.clone(), 200).await["changed"],
        true
    );
    command(&p.app, &p.token, body, 409).await;
    let activity = json!({"area":"activity"});
    for name in ["pause", "resume", "cancel"] {
        let page = command(&p.app, &p.token, activity.clone(), 200).await;
        let op = submit("activity", &page, name);
        assert!(action(&page, name)["confirmation"].is_string());
        command(&p.app, &p.reader, op.clone(), 403).await;
        let c = p.store.connect().unwrap();
        c.execute("UPDATE users SET download=0 WHERE username='manager'", [])
            .unwrap();
        command(&p.app, &p.token, op.clone(), 403).await;
        c.execute("UPDATE users SET download=1 WHERE username='manager'", [])
            .unwrap();
        assert_eq!(
            command(&p.app, &p.token, op.clone(), 200).await["changed"],
            true
        );
        command(&p.app, &p.token, op, 409).await;
    }

    p.join().await;
    let c = p.store.connect().unwrap();
    c.execute(
        "INSERT INTO work(id,owner,item,ebook,kind,state,bitrate,channels,updated)
        SELECT 'pair',id,?,?,'align','requested',0,0,1 FROM users WHERE username='reader'",
        params![p.a["id"].as_str(), p.e["id"].as_str()],
    )
    .unwrap();
    let page = command(&p.app, &p.token, activity.clone(), 200).await;
    assert_eq!(action(&page, "resume")["label"], "Approve");
    let approve = submit("activity", &page, "resume");
    command(&p.app, &p.reader, approve.clone(), 403).await;
    command(&p.app, &p.token, approve, 200).await;
    c.execute(
        "UPDATE work SET state='running',claim='private' WHERE id='pair'",
        [],
    )
    .unwrap();
    let running = command(&p.app, &p.token, activity, 200).await;
    assert!(!running.to_string().contains("private"));
    c.execute("UPDATE work SET progress=25,updated=2 WHERE id='pair'", [])
        .unwrap();
    command(&p.app, &p.token, submit("activity", &running, "pause"), 200).await;
    c.execute("DELETE FROM pairs", []).unwrap();
    command(
        &p.app,
        &p.token,
        submit("activity", &running, "cancel"),
        404,
    )
    .await;
}

#[tokio::test]
async fn output_is_a_scoped_attachment_with_range_and_live_permission_checks() {
    let p = Pair::new().await;
    let c = p.store.connect().unwrap();
    let files = p.store.0.join("outputs");
    fs::create_dir_all(&files).unwrap();
    for (key, kind) in [("copy", "m4b"), ("chapters", "opus")] {
        fs::write(files.join(key), b"synthetic").unwrap();
        c.execute(
            "INSERT INTO work(id,owner,item,kind,state,bitrate,channels,updated)
           SELECT ?,id,?,?,'ready',96,2,1 FROM users WHERE username='manager'",
            params![key, p.a["id"].as_str(), kind],
        )
        .unwrap();
    }
    let url = "/v1/output/copy";
    let listener = login(&p.app, "manager").await;
    get(&p.app, url, "", 401).await;
    get(&p.app, url, &listener, 403).await;
    get(&p.app, url, &p.reader, 403).await;
    let activity = json!({"area":"activity"});
    let reader = command(&p.app, &p.reader, activity.clone(), 200).await;
    // The library's waveforms, then the shared copy. Neither offers a control.
    assert_eq!(reader["sections"].as_array().unwrap().len(), 2);
    assert_eq!(reader["sections"][0]["title"], "Audiobook waveforms");
    for section in reader["sections"].as_array().unwrap() {
        assert!(section.get("output").is_none());
        assert_eq!(section["actions"], json!([]));
    }
    c.execute(
        "INSERT INTO user_permissions(user,convert) SELECT id,1 FROM users WHERE username='reader'",
        [],
    )
    .unwrap();
    let range = |path: &str| {
        Request::builder()
            .uri(path)
            .header("authorization", format!("Bearer {}", p.reader))
            .header("range", "bytes=1-3")
            .body(Body::empty())
            .unwrap()
    };
    for (path, mime, ext) in [
        (url, "audio/mp4", "m4b"),
        ("/v1/output/chapters", "application/zip", "zip"),
    ] {
        let r = p.app.clone().oneshot(range(path)).await.unwrap();
        assert_eq!(r.status(), 206);
        assert_eq!(r.headers()["content-type"], mime);
        assert_eq!(r.headers()["content-range"], "bytes 1-3/9");
        assert!(
            r.headers()["content-disposition"]
                .to_str()
                .unwrap()
                .contains(&format!(".{ext}"))
        );
        assert_eq!(&to_bytes(r.into_body(), 1024).await.unwrap()[..], b"ynt");
    }
    let pending = p.app.clone().oneshot(range(url)).await.unwrap();
    c.execute("UPDATE user_permissions SET convert=0", [])
        .unwrap();
    assert!(to_bytes(pending.into_body(), 1024).await.is_err());
    c.execute("UPDATE user_permissions SET convert=1", [])
        .unwrap();
    c.execute("UPDATE users SET download=0 WHERE username='reader'", [])
        .unwrap();
    get(&p.app, url, &p.reader, 403).await;
    c.execute("UPDATE users SET download=1 WHERE username='reader'", [])
        .unwrap();
    c.execute(
        "DELETE FROM grants WHERE user=(SELECT id FROM users WHERE username='reader')",
        [],
    )
    .unwrap();
    get(&p.app, url, &p.reader, 404).await;
    c.execute("UPDATE work SET expires=1 WHERE id='chapters'", [])
        .unwrap();
    get(&p.app, "/v1/output/chapters", &p.token, 404).await;
    let page = command(&p.app, &p.token, activity.clone(), 200).await;
    assert!(!page.to_string().contains("chapters"));
    let discard = submit("activity", &page, "discard");
    assert_eq!(discard["values"]["job"], "copy");
    c.execute_batch("WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<81)
        INSERT INTO work(id,owner,item,kind,state,bitrate,channels,updated)
        SELECT 'newer-'||i,owner,item,kind,'canceled',96,2,i+10 FROM work CROSS JOIN n WHERE id='copy'").unwrap();
    let recent = command(&p.app, &p.token, activity, 200).await;
    // The summary of waveforms, then the latest 80 jobs.
    assert_eq!(recent["sections"].as_array().unwrap().len(), 81);
    let audio = command(
        &p.app,
        &p.token,
        json!({"area":"convert","id":p.a["id"]}),
        200,
    )
    .await;
    assert_eq!(audio["sections"][1]["output"], "copy");
    assert_eq!(audio["sections"][1]["format"], "m4b");
    assert_eq!(audio["sections"].as_array().unwrap().len(), 2);
    let mut older = submit("convert", &audio, "discard");
    assert_eq!(older["values"], discard["values"]);
    older["id"] = p.e["id"].clone();
    command(&p.app, &p.token, older.clone(), 409).await;
    older["id"] = p.a["id"].clone();
    c.execute("UPDATE users SET download=0 WHERE username='manager'", [])
        .unwrap();
    command(&p.app, &p.token, older.clone(), 403).await;
    c.execute("UPDATE users SET download=1 WHERE username='manager'", [])
        .unwrap();
    command(&p.app, &p.token, older, 200).await;
    command(&p.app, &p.token, discard, 409).await;
    get(&p.app, url, &p.token, 404).await;
}

#[tokio::test]
async fn epub_search_never_takes_a_path_and_rejects_replaced_sources() {
    let p = Pair::new().await;
    let root = p._dir.path().join("read-only");
    let hidden = root.join("private-folder");
    fs::create_dir(&hidden).unwrap();
    for i in 0..55 {
        fs::write(root.join(format!("other-{i}.mobi")), b"test").unwrap();
    }
    let path = hidden.join("Book.AZW3");
    fs::write(&path, b"invalid MOBI").unwrap();
    symlink(&path, root.join("Book-link.mobi")).unwrap();
    fs::write(root.join(".Book.mobi"), b"hidden").unwrap();
    let body = json!({"area":"epub","action":"search","values":{"q":"Book"}});
    command(&p.app, &p.reader, body.clone(), 403).await;
    let page = command(&p.app, &p.token, body, 200).await;
    assert_eq!(page["sections"].as_array().unwrap().len(), 2);
    assert!(!page.to_string().contains("private-folder"));
    assert!(!page.to_string().contains(root.to_str().unwrap()));
    let preview = submit("epub", &page, "preview");
    assert_eq!(preview["values"]["file"].as_str().unwrap().len(), 64);
    let mut illegal = preview.clone();
    illegal["values"]["path"] = json!("../file.mobi");
    command(&p.app, &p.token, illegal, 400).await;
    command(&p.app, &p.token, preview.clone(), 422).await;
    fs::write(&path, b"replacement file").unwrap();
    command(&p.app, &p.token, preview.clone(), 409).await;
    let c = p.store.connect().unwrap();
    c.execute(
        "DELETE FROM grants WHERE user=(SELECT id FROM users WHERE username='manager')",
        [],
    )
    .unwrap();
    command(&p.app, &p.token, preview, 404).await;
}

#[tokio::test]
async fn epub_review_is_private_time_limited_and_requires_confirmation_revision() {
    let (_dir, s, _root) = setup();
    for name in ["manager", "other"] {
        s.user(name, PASSWORD, &["Shelf".into()], true).unwrap();
    }
    let app = http::router(s.clone()).unwrap();
    let c = s.connect().unwrap();
    c.execute("UPDATE users SET role='admin'", []).unwrap();
    let manager = sign_in(&app, "manager").await;
    let t = manager["accessToken"].as_str().unwrap();
    let other = sign_in(&app, "other").await;
    let o = other["accessToken"].as_str().unwrap();
    let dir = s.0.join("editions");
    fs::create_dir_all(&dir).unwrap();
    // Exercise the normal review and publication path without invoking an
    // external converter. The fixture has a contents spine and a story spine.
    let stage = |id: &str| {
        let name = format!("{id}.epub");
        fixture::meadow(File::create(dir.join(&name)).unwrap()).unwrap();
        let track = crate::catalog::inspect(&dir, name, "epub", &Default::default()).unwrap();
        c.execute("INSERT INTO ebook_preview SELECT ?,id,library,'meadow.mobi','Meadow','Ann Author',?,?,?
            FROM users JOIN grants ON users.id=user WHERE username='manager'",
            params![id,dir.to_string_lossy(),json!([track]).to_string(),storage::now()+60000]).unwrap();
    };
    stage("first");
    let list = command(&app, t, json!({"area":"epub"}), 200).await;
    let open = submit("epub", &list, "read");
    command(&app, o, open.clone(), 404).await;
    let page = command(&app, t, open.clone(), 200).await;
    assert_eq!(page["changed"], false);
    assert!(!page.to_string().contains(dir.to_str().unwrap()));
    let mut read = submit("epub", &page, "read");
    read["values"] = page["sections"][2]["actions"][1]["values"].clone();
    let story = command(&app, t, read.clone(), 200).await;
    assert!(
        story["sections"][1]["detail"]
            .as_str()
            .unwrap()
            .contains("quiet mouse")
    );
    read["values"]["spine"] = json!("99999");
    command(&app, t, read, 422).await;
    let discard = submit("epub", &story, "discard");
    command(&app, o, discard.clone(), 404).await;
    let mut stale = discard.clone();
    stale["revision"] = json!("old");
    command(&app, t, stale, 409).await;
    command(&app, t, discard, 200).await;
    assert!(!dir.join("first.epub").exists());
    command(&app, t, open, 404).await;
    stage("second");
    let open = json!({"area":"epub","action":"read","values":{"preview":"second"}});
    let page = command(&app, t, open.clone(), 200).await;
    let add = submit("epub", &page, "add");
    assert!(action(&page, "add")["confirmation"].is_string());
    c.execute("UPDATE ebook_preview SET expires=1", []).unwrap();
    command(&app, t, add.clone(), 410).await;
    command(&app, t, open, 410).await;
    c.execute(
        "UPDATE ebook_preview SET expires=?",
        [storage::now() + 60000],
    )
    .unwrap();
    c.execute(
        "DELETE FROM grants WHERE user=(SELECT id FROM users WHERE username='manager')",
        [],
    )
    .unwrap();
    command(&app, t, add.clone(), 404).await;
    c.execute("INSERT INTO grants SELECT users.id,libraries.id FROM users CROSS JOIN libraries WHERE username='manager'",[]).unwrap();
    assert_eq!(command(&app, t, add.clone(), 200).await["changed"], true);
    assert!(dir.join("second.epub").exists());
    assert_eq!(catalog(&s), vec!["second"]);
    command(&app, t, add, 404).await;
}
