use super::*;

async fn send(p: &Pair, token: &str, body: Value, code: u16) -> Value {
    let mutating = body["action"].is_string();
    let response = call(&p.app, "POST", "/v1/manage", token, body, code).await;
    assert!(!response.to_string().contains(PASSWORD));
    if code == 200 {
        assert_eq!(response["changed"], mutating);
        if mutating {
            assert_eq!(response["sections"], json!([]))
        }
    }
    response
}

async fn admin(p: &Pair) -> Value {
    send(p, &p.token, json!({"area":"admin"}), 200).await
}

// Submit the manifest as a native client would, including hidden target
// values. Passwords have no initial value, even on an account edit.
fn form(page: &Value, area: &str, title: &str, action: &str) -> Value {
    let a = page["sections"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|s| title.is_empty() || s["title"] == title)
        .flat_map(|s| s["actions"].as_array().unwrap())
        .find(|a| a["id"] == action)
        .unwrap_or_else(|| panic!("missing {title} {action}"));
    let mut values = a.get("values").cloned().unwrap_or_else(|| json!({}));
    if let Some(fields) = a["fields"].as_array() {
        for field in fields {
            if field["kind"] == "password" {
                assert!(field.get("value").is_none());
                values["password"] = json!(PASSWORD);
            } else {
                values[field["key"].as_str().unwrap()] = field["value"].clone();
            }
        }
    }
    json!({"area":area,"revision":page["revision"],"action":action,"values":values})
}

#[tokio::test]
async fn settings_reject_stale_and_partial_changes_and_keep_this_device() {
    let p = Pair::new().await;
    let settings = async || send(&p, &p.reader, json!({"area":"settings"}), 200).await;
    let other = sign_in(&p.app, "reader").await;
    let page = settings().await;
    assert!(
        page["sections"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["title"] == "Shelf" && s["detail"] == "1 ebook, 1 audiobook")
    );
    let mut save = form(&page, "settings", "", "preferences");
    save["values"] = json!({"highlight":"1","follow":"apart","markRead":"yes"});
    send(&p, &p.reader, save.clone(), 400).await;
    assert_eq!(page["revision"], settings().await["revision"]);
    save["values"]["markRead"] = json!("1");
    send(&p, &p.reader, save.clone(), 200).await;
    send(&p, &p.reader, save, 409).await;
    let reading = get(&p.app, "/v1/reading", &p.reader, 200).await;
    assert_eq!(reading["follow"], "apart");
    assert_eq!(reading["highlight"], true);
    assert_eq!(
        get(&p.app, "/v1/me", &p.reader, 200).await["markRead"],
        true
    );
    let stale = form(&settings().await, "settings", "", "revoke");
    let extra = sign_in(&p.app, "reader").await;
    send(&p, &p.reader, stale, 409).await;
    send(
        &p,
        &p.reader,
        form(&settings().await, "settings", "", "revoke"),
        200,
    )
    .await;
    for s in [other, extra] {
        get(&p.app, "/v1/me", s["accessToken"].as_str().unwrap(), 401).await;
    }
    get(&p.app, "/v1/me", &p.reader, 200).await;
    get(&p.app, "/v1/me", &p.token, 200).await;
}

#[tokio::test]
async fn admin_settings_round_trip_reject_stale_changes_and_protect_default_theme() {
    let p = Pair::new().await;
    let c = p.store.connect().unwrap();
    c.execute_batch(
        "INSERT INTO palettes VALUES('oak','Oak','#ffffff #111111 #222222','','private source');
        INSERT INTO preferences(user,theme) SELECT id,'oak' FROM users WHERE username='reader';
        INSERT INTO dark_preferences SELECT id,'oak' FROM users WHERE username='reader';",
    )
    .unwrap();
    send(&p, &p.reader, json!({"area":"admin"}), 403).await;
    let first = admin(&p).await;
    for private in ["read-only/", "private source", "$argon2", "accessToken"] {
        assert!(!first.to_string().contains(private))
    }
    let mut general = form(&first, "admin", "", "general");
    general["values"]["name"] = json!("My library");
    send(&p, &p.reader, general.clone(), 403).await;
    send(&p, &p.token, general.clone(), 200).await;
    send(&p, &p.token, general, 409).await;
    for (action, key, value) in [
        ("library", "scan", "night"),
        ("analysis", "processor", "cpu"),
        ("conversion", "bitrate", "128"),
        ("permissions", "invite_manager", "1"),
        ("default-theme", "theme", "oak"),
    ] {
        let mut f = form(&admin(&p).await, "admin", "", action);
        f["values"][key] = json!(value);
        send(&p, &p.token, f, 200).await;
        assert_eq!(
            form(&admin(&p).await, "admin", "", action)["values"][key],
            value
        );
    }
    let page = admin(&p).await;
    let mut scan = form(&page, "admin", "", "scan");
    scan["values"]["name"] = json!("Not allowed");
    send(&p, &p.token, scan, 400).await;
    send(&p, &p.token, form(&page, "admin", "", "scan"), 200).await;
    assert!(
        c.prepare("SELECT 1 FROM server_options WHERE name='pending_scan' AND value='yes'")
            .unwrap()
            .exists([])
            .unwrap()
    );
    let mut remove = form(&first, "admin", "", "remove-theme");
    remove["revision"] = page["revision"].clone();
    send(&p, &p.token, remove, 409).await;
    let mut reset = form(&page, "admin", "", "default-theme");
    reset["values"]["theme"] = json!("paper");
    send(&p, &p.token, reset, 200).await;
    send(
        &p,
        &p.token,
        form(&admin(&p).await, "admin", "", "remove-theme"),
        200,
    )
    .await;
    assert!(!c.prepare("SELECT 1 FROM palettes UNION SELECT 1 FROM preferences WHERE theme='oak' UNION SELECT 1 FROM dark_preferences WHERE theme='oak'").unwrap().exists([]).unwrap());
}

#[tokio::test]
async fn delegated_invite_is_restricted_to_current_grants_and_reader_rights() {
    let p = Pair::new().await;
    let c = p.store.connect().unwrap();
    let query = json!({"area":"add-reader"});
    send(&p, &p.reader, query.clone(), 403).await;
    send(&p, &p.token, query.clone(), 403).await;
    c.execute_batch("INSERT INTO managers SELECT id FROM users WHERE username='reader';
        INSERT INTO libraries VALUES('other','Other','/private');
        INSERT INTO server_options VALUES ('invite_manager','yes'),('upload_reader','yes'),('allow_reader','yes');").unwrap();
    let page = send(&p, &p.reader, query, 200).await;
    assert!(!page.to_string().contains("Other"));
    let mut invite = form(&page, "add-reader", "", "invite");
    invite["values"]["username"] = json!("new reader");
    for (key, value, code) in [
        ("role", "admin", 400),
        ("download", "1", 400),
        ("upload", "allow", 400),
        ("lib-other", "on", 400),
        ("libraries", "other", 403),
        ("password", "short", 400),
    ] {
        let mut wrong = invite.clone();
        wrong["values"][key] = json!(value);
        send(&p, &p.reader, wrong, code).await;
    }
    send(&p, &p.reader, invite.clone(), 200).await;
    let added = sign_in(&p.app, "new reader").await;
    for key in [
        "admin", "invite", "upload", "install", "download", "analyze", "convert", "metadata",
    ] {
        assert_eq!(added[key], false);
    }
    c.execute(
        "DELETE FROM grants WHERE user=(SELECT id FROM users WHERE username='reader')",
        [],
    )
    .unwrap();
    invite["values"]["username"] = json!("stale");
    send(&p, &p.reader, invite.clone(), 409).await;
    c.execute("DELETE FROM managers", []).unwrap();
    send(&p, &p.reader, invite, 403).await;
    assert!(
        !c.prepare("SELECT 1 FROM users WHERE username='stale'")
            .unwrap()
            .exists([])
            .unwrap()
    );
}

#[tokio::test]
async fn user_controls_check_target_revision_session_and_role() {
    let p = Pair::new().await;
    let c = p.store.connect().unwrap();
    c.execute(
        "INSERT INTO libraries VALUES('second','Second','/second')",
        [],
    )
    .unwrap();
    let page = admin(&p).await;
    let mut create = form(&page, "admin", "", "create-user");
    let shelf = p.a["library"].as_str().unwrap();
    create["values"]["libraries"] = json!(format!("{shelf},{shelf}"));
    send(&p, &p.token, create.clone(), 400).await;
    create["values"]["libraries"] = json!(format!("{shelf},second"));
    create["values"]["username"] = json!("Pat");
    create["values"]["role"] = json!("manager");
    create["values"]["invite"] = json!("allow");
    create["values"]["download"] = json!("1");
    send(&p, &p.token, create, 200).await;
    let pat = sign_in(&p.app, "Pat").await;
    assert_eq!(pat["libraries"].as_array().unwrap().len(), 2);
    assert_eq!(pat["invite"], true);
    assert_eq!(pat["manage"], true);
    assert_eq!(pat["download"], true);
    let page = admin(&p).await;
    let mut revoke = form(&page, "admin", "Pat", "revoke-user");
    let session = revoke["values"]["session"].take();
    revoke["values"]["session"] =
        form(&page, "admin", "reader", "revoke-user")["values"]["session"].clone();
    send(&p, &p.token, revoke.clone(), 409).await;
    revoke["values"]["session"] = session;
    send(&p, &p.token, revoke.clone(), 200).await;
    send(&p, &p.token, revoke, 409).await;
    get(&p.app, "/v1/me", pat["accessToken"].as_str().unwrap(), 401).await;
    get(&p.app, "/v1/me", &p.reader, 200).await;

    let mut edit = form(&page, "admin", "Pat", "edit-user");
    edit["values"]["libraries"] = json!("second");
    edit["values"]["role"] = json!("user");
    edit["values"]["download"] = json!("0");
    edit["values"]["metadata"] = json!("allow");
    send(&p, &p.token, edit, 200).await;
    send(
        &p,
        &p.token,
        form(&page, "admin", "Pat", "disable-user"),
        409,
    )
    .await;
    let pat = sign_in(&p.app, "Pat").await;
    assert_eq!(pat["libraries"], json!([{"id":"second","name":"Second"}]));
    assert_eq!(pat["invite"], false);
    assert_eq!(pat["metadata"], true);
    assert_eq!(pat["download"], false);
    for op in ["disable-user", "enable-user", "reset-password"] {
        let f = form(&admin(&p).await, "admin", "Pat", op);
        send(&p, &p.token, f, 200).await;
        get(&p.app, "/v1/me", pat["accessToken"].as_str().unwrap(), 401).await;
    }
    sign_in(&p.app, "Pat").await;
    let old = form(&admin(&p).await, "admin", "reader", "disable-user");
    c.execute("UPDATE users SET role='root' WHERE username='reader'", [])
        .unwrap();
    send(&p, &p.token, old, 403).await;
    let page = admin(&p).await;
    assert!(
        page["sections"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["title"] == "reader" && s["actions"] == json!([]))
    );
    let mut own = form(&page, "admin", "manager (you)", "edit-user");
    own["values"]["libraries"] = json!("second");
    send(&p, &p.token, own.clone(), 403).await;
    own["values"]["role"] = json!("user");
    send(&p, &p.token, own, 400).await;
    let reset = form(&page, "admin", "manager (you)", "reset-password");
    send(&p, &p.token, reset, 200).await;
    get(&p.app, "/v1/me", &p.token, 401).await;
}
