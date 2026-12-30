use super::*;

fn setup() -> (Connection, User, User) {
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
    c.execute_batch(
        "INSERT INTO native_identity VALUES(1,'fixture',1,0);
        INSERT INTO users VALUES('a','Amal','fake',1,1,'admin'),('r','Rowan','fake',0,1,'user');
        INSERT INTO logins VALUES('a1','a','admin','ar',9999999999999,9999999999999),
        ('r1','r','reader','rr',9999999999999,9999999999999);
        INSERT INTO private_sessions VALUES('a1'),('r1');
        INSERT INTO libraries VALUES('s','Private','/shared');
        INSERT INTO grants VALUES('a','s');",
    )
    .unwrap();
    let admin = authenticate(&c, "admin").unwrap();
    let reader = authenticate(&c, "reader").unwrap();
    (c, admin, reader)
}

fn action(page: &Value, id: &str) -> Command {
    let action = page["sections"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|s| s["actions"].as_array().unwrap())
        .find(|a| a["id"] == id)
        .unwrap();
    let mut values = action.get("values").cloned().unwrap_or_else(|| json!({}));
    for field in action["fields"].as_array().unwrap() {
        values[field["key"].as_str().unwrap()] = field["value"].clone();
    }
    serde_json::from_value(
        json!({"area":"admin","action":id,"revision":page["revision"],"values":values}),
    )
    .unwrap()
}

fn page(c: &Connection, admin: &User) -> Value {
    administration(c, admin, &admin_revision(c, admin).unwrap())
        .unwrap()
        .0
}

#[test]
fn activation_is_explicit_admin_only_and_irreversible() {
    let (c, admin, reader) = setup();
    let original = page(&c, &admin);
    let mut first = action(&original, "private-libraries");
    assert_eq!(first.get("enabled"), "0");
    assert_eq!(first.get("destination"), "shared");
    assert_eq!(first.get("quota"), "");
    assert!(!rights(&c, &admin).unwrap().private_upload);
    assert!(matches!(
        save_admin(&c, &reader, "private-libraries", &first.values),
        Err(Error(Code::FORBIDDEN))
    ));
    first.values.insert("enabled".into(), "2".into());
    assert!(matches!(
        admin_command(&c, &admin, first),
        Err(Error(Code::BAD_REQUEST))
    ));
    let mut enable = action(&original, "private-libraries");
    enable.values.insert("enabled".into(), "1".into());
    enable.values.insert("destination".into(), "private".into());
    enable.values.insert("quota".into(), "3 GB".into());
    assert_eq!(
        admin_command(&c, &admin, enable).unwrap().0["changed"],
        true
    );
    assert!(rights(&c, &admin).unwrap().private_upload);
    let stale = action(&original, "private-libraries");
    assert!(matches!(
        save_admin(&c, &admin, "private-libraries", &stale.values),
        Err(Error(Code::CONFLICT))
    ));
    assert!(matches!(
        admin_command(&c, &admin, stale),
        Err(Error(Code::CONFLICT))
    ));
    for (next, ok) in [("0", false), ("2", true), ("0", false), ("1", true)] {
        let mut change = action(&page(&c, &admin), "private-libraries");
        assert_eq!(change.get("quota"), "3 GB");
        assert_eq!(change.get("destination"), "private");
        change.values.insert("enabled".into(), next.into());
        assert_eq!(admin_command(&c, &admin, change).is_ok(), ok);
        if ok {
            assert_eq!(rights(&c, &admin).unwrap().private_upload, next == "1");
        }
    }
    let mut permissions = action(&page(&c, &admin), "permissions");
    assert_eq!(permissions.get("private_reader"), "0");
    assert_eq!(permissions.get("manage_manager"), "1");
    permissions
        .values
        .insert("private_reader".into(), "1".into());
    assert_eq!(
        admin_command(&c, &admin, permissions).unwrap().0["changed"],
        true
    );
    let p = rights(&c, &reader).unwrap();
    assert!(p.private_upload && !p.upload && !p.manage_shared);
}

#[test]
fn private_totals_only_for_owners_and_capable_administrators() {
    let (c, admin, reader) = setup();
    c.execute_batch(
        "UPDATE library_policy SET enabled=1,quota=4000;
        INSERT INTO items SELECT 'book',library,'synthetic',1,1,'Only Rowan','Author','epub','[]'
        FROM private_libraries WHERE owner='r';
        INSERT INTO managed_editions(item,bytes) VALUES('book',3000);",
    )
    .unwrap();
    let private_id = libraries::own(&c, "r").unwrap();
    let query = |user: &User| {
        personal(
            &c,
            user,
            serde_json::from_value(json!({"area":"settings"})).unwrap(),
        )
        .unwrap()
        .0
        .to_string()
    };
    assert!(query(&reader).contains("3 KB of 4 KB used"));
    assert!(!query(&admin).contains("3 KB"));
    assert!(
        private_usage(&c, &reader)
            .unwrap()
            .into_string()
            .contains("3 KB of 4 KB used")
    );
    let web = |view: &str| {
        admin_page(
            &c,
            &admin,
            "fixture",
            &Options {
                view: view.into(),
                ..Default::default()
            },
        )
        .unwrap()
        .into_string()
    };
    for response in [web("users"), page(&c, &admin).to_string()] {
        assert!(response.contains("3 KB of 4 KB used"));
        assert!(response.contains("Private (shared)"));
        for secret in ["Only Rowan", "@pagehound/", "private:", &private_id] {
            assert!(!response.contains(secret));
        }
    }
    assert!(!web("library").contains("private:"));
    c.execute("DELETE FROM private_sessions", []).unwrap();
    for response in [web("users"), page(&c, &admin).to_string(), query(&reader)] {
        for field in ["3 KB", "quota", "private_upload", "private-libraries"] {
            assert!(!response.contains(field));
        }
    }
    assert!(private_usage(&c, &reader).unwrap().into_string().is_empty());
}

#[test]
fn limits_inherit_override_and_retain_disabled_usage() {
    let (c, _, reader) = setup();
    c.execute_batch(
        "UPDATE library_policy SET enabled=1,quota=10;
        INSERT INTO items SELECT 'missing',library,'synthetic',2,1,'Missing','Author','audio','[]'
        FROM private_libraries WHERE owner='r';
        INSERT INTO managed_editions(item,bytes) VALUES('missing',7);
        UPDATE users SET active=0 WHERE id='r';",
    )
    .unwrap();
    for (input, expected, display) in [
        ("", "", Some(10)),
        ("2 MB", "2 MB", Some(2_000_000)),
        ("0", "0 B", Some(0)),
        ("unlimited", "unlimited", None),
        ("", "", Some(10)),
    ] {
        policy::set_limit(&c, &reader.id, input).unwrap();
        assert_eq!(policy::limit(&c, &reader.id).unwrap(), expected);
        let totals: (i64, Option<i64>) = c
            .query_row(
                "SELECT used,quota FROM library_usage WHERE user='r'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(totals, (7, display));
    }
    for invalid in [
        "-1",
        "+1",
        "2.5 GB",
        "5000 EB",
        "1e10",
        "9223372036854775808",
        "999999999 TB",
    ] {
        assert!(matches!(
            policy::set_limit(&c, &reader.id, invalid),
            Err(Error(Code::BAD_REQUEST))
        ));
    }
}

// An existing browser cookie survives the upgrade. Saving the initial form
// must leave private writes off until the administrator selects Enable.
#[tokio::test]
async fn browser_policy_requires_a_reviewed_choice() {
    use axum::{
        body::{Body, to_bytes},
        http::Request,
    };
    use tower::ServiceExt;
    let temp = tempfile::tempdir().unwrap();
    let store = Store::new(&temp.path().join("state"), true).unwrap();
    store.init().unwrap();
    let c = store.connect().unwrap();
    let raw = token();
    c.execute(
        "INSERT INTO users VALUES('a','Amal','fake',1,1,'admin')",
        [],
    )
    .unwrap();
    c.execute(
        "INSERT INTO logins VALUES('browser','a',?,'refresh',9999999999999,9999999999999)",
        [access(&raw)],
    )
    .unwrap();
    let app = crate::http::router(store).unwrap();
    let cookie = format!("{COOKIE}={raw}");
    let res = app
        .clone()
        .oneshot(
            Request::get("/admin?view=private-libraries")
                .header("cookie", &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), Code::OK);
    let html =
        String::from_utf8(to_bytes(res.into_body(), 1_000_000).await.unwrap().to_vec()).unwrap();
    let revision = html
        .split_once("name=\"policyRevision\" value=\"")
        .unwrap()
        .1
        .split('"')
        .next()
        .unwrap();
    let save = async |enabled: &str| {
        let body = format!(
            "csrf={}&page=private-libraries&policyRevision={revision}&destination=shared&quota=&enabled={enabled}",
            csrf(&raw)
        );
        app.clone()
            .oneshot(
                Request::post("/web/settings")
                    .header("host", "localhost")
                    .header("origin", "https://localhost")
                    .header("cookie", &cookie)
                    .header("content-type", "application/x-www-form-urlencoded")
                    .body(Body::from(body))
                    .unwrap(),
            )
            .await
            .unwrap()
            .status()
    };
    assert_eq!(save("").await, Code::BAD_REQUEST);
    assert_eq!(save("0").await, Code::SEE_OTHER);
    assert!(!libraries::activated(&c).unwrap());
    assert_eq!(save("1").await, Code::SEE_OTHER);
    assert!(libraries::enabled(&c).unwrap());
    assert_eq!(save("0").await, Code::CONFLICT);
}

#[test]
fn incomplete_upload_verification_holds_activation_only() {
    let (c, admin, _reader) = setup();
    let mut stale = action(&page(&c, &admin), "private-libraries");
    stale.values.insert("enabled".into(), "1".into());
    c.execute_batch(
        "INSERT INTO items VALUES('bad','s','bad',2,1,'Unavailable','Author','audio','[]');
        INSERT INTO managed_pending VALUES('bad');",
    )
    .unwrap();
    let blocked = page(&c, &admin);
    assert!(blocked.to_string().contains("could not be verified"));
    assert!(admin_command(&c, &admin, stale).is_err());
    let mut forced = action(&blocked, "private-libraries");
    forced.values.insert("enabled".into(), "1".into());
    assert!(admin_command(&c, &admin, forced).is_err());
    assert!(
        c.execute("UPDATE library_policy SET enabled=1", [])
            .is_err()
    );
    assert!(!libraries::activated(&c).unwrap());
    c.execute("DELETE FROM managed_pending", []).unwrap();
    let mut ready = action(&page(&c, &admin), "private-libraries");
    ready.values.insert("enabled".into(), "1".into());
    assert!(admin_command(&c, &admin, ready).is_ok());
}
