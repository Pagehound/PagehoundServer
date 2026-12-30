//! Native forms are translated to the same operations as /web/users. Only
//! explicitly supported fields may become grants, permissions or commands.
use super::*;
use manage::Command;

fn password_field() -> Value {
    json!({"key":"password","kind":"password","label":"New password (12–1,024 bytes)","required":true})
}

fn target(a: &Account) -> Value {
    json!({"id":a.id,"rev":a.rev})
}

fn rule_value(rule: Option<bool>) -> &'static str {
    match rule {
        None => "default",
        Some(true) => "allow",
        Some(false) => "deny",
    }
}

fn access(u: &User, libs: &[(String, String)], account: Option<&Account>, capable: bool) -> Value {
    let own = account.is_some_and(|a| a.id == u.id);
    let mut fields = vec![
        json!({"key":"username","kind":"text","label":"Username","required":true,
        "value":account.map_or("",|a|a.name.as_str())}),
    ];
    if account.is_none() {
        fields.push(password_field())
    }
    if admin(u) && !own {
        let role = account.map_or("user", |a| a.role.as_str());
        let roles: Vec<_> = ROLES
            .into_iter()
            .filter(|(v, _)| *v != "root" && (*v != "guest" || role == "guest"))
            .map(|(v, l)| json!({"value":v,"label":l}))
            .collect();
        fields.push(
            json!({"key":"role","kind":"choice","label":"Role","value":role,"choices":roles}),
        );
    }
    let choices: Vec<_> = libs
        .iter()
        .map(|(id, name)| json!({"value":id,"label":name}))
        .collect();
    let selected = match account {
        Some(a) => a.libraries.join(","),
        None if libs.len() == 1 => libs[0].0.clone(),
        None => String::new(),
    };
    if !libs.is_empty() {
        fields.push(
            json!({"key":"libraries","kind":"multi","label":"Shared libraries",
            "value":selected,"choices":choices}),
        );
    }
    if admin(u) {
        fields.push(
            json!({"key":"download","kind":"toggle","label":"Allow downloads",
            "value":if account.is_some_and(|a|a.download) {"1"} else {"0"}}),
        );
        if capable {
            fields.push(json!({"key":"quota","kind":"text",
                "label":"Private storage limit (e.g. 5 GB or unlimited, blank for server default)",
                "value":account.map_or("",|a|a.limit.as_str())}));
        }
        if !own {
            for (i, (key, label)) in RULES.into_iter().enumerate() {
                if !capable && key == "private_upload" {
                    continue;
                }
                let value = rule_value(account.and_then(|a| a.rules[i]));
                fields.push(json!({"key":key,"kind":"choice","label":label,"value":value,
                    "choices":[{"value":"default","label":"Use role"},{"value":"allow","label":"Allow"},{"value":"deny","label":"Deny"}]
                }));
            }
        }
    }
    let mut action = if let Some(a) = account {
        let confirm = if own {
            "Save changes and sign out your other devices? Your progress is kept."
        } else {
            "Save changes and sign this user out of all devices? Their progress is kept."
        };
        json!({"id":"edit-user","label":"Save changes","values":target(a),"confirmation":confirm})
    } else if admin(u) {
        json!({"id":"create-user","label":"Add user"})
    } else {
        json!({"id":"invite","label":"Add reader","detail":"This reader can only read and listen in the selected libraries."})
    };
    if admin(u) && !own {
        action["detail"] = json!(
            "Administrators manage all accounts and settings. Only managers can be granted permission to add readers. Conversion also requires downloads."
        );
    }
    action["fields"] = json!(fields);
    action
}

struct Device {
    login: String,
    label: &'static str,
    expiry: String,
}

fn devices(c: &Connection, u: &User, uid: &str) -> Api<Vec<Device>> {
    let mut st = c.prepare(
        "SELECT id,access LIKE 'web:%',datetime(expires/1000,'unixepoch'),native
        FROM account_devices WHERE user=?1 AND expires>?2 ORDER BY expires DESC,id",
    )?;
    Ok(st
        .query_map(params![uid, now()], |r| {
            let login: String = r.get(0)?;
            let label = if login == u.login {
                "This Pagehound app"
            } else if r.get::<_, bool>(3)? {
                "Pagehound app"
            } else if r.get::<_, bool>(1)? {
                "Browser"
            } else {
                "Listening app"
            };
            Ok(Device {
                login,
                label,
                expiry: r.get(2)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?)
}

// Bind "all" to the displayed devices. Never use an omitted session as all.
fn all_devices(devices: &[Device]) -> String {
    let mut ids: Vec<_> = devices.iter().map(|d| &d.login).collect();
    ids.sort();
    digest(&json!(["all", ids]).to_string())
}

fn controls(c: &Connection, u: &User, a: &Account, actions: &mut Vec<Value>) -> Api<()> {
    let own = a.id == u.id;
    let warning = if own {
        "Reset your password? You will be signed out of every device, including this one. Progress and bookmarks are kept."
    } else {
        "Reset this password and sign the user out of all devices? Progress and bookmarks are kept."
    };
    actions.push(
        json!({"id":"reset-password","label":"Reset password","values":target(a),
        "fields":[password_field()],"confirmation":warning,"destructive":true}),
    );
    if !own {
        actions.push(if a.active {
            json!({"id":"disable-user","label":"Disable account","values":target(a),"destructive":true,
                "confirmation":"Disable this account and sign out all devices? Progress and bookmarks are kept."})
        } else {
            json!({"id":"enable-user","label":"Reactivate account","values":target(a),
                "confirmation":"Reactivate this account?"})
        });
    }
    let devices = devices(c, u, &a.id)?;
    for (i, d) in devices.iter().enumerate() {
        let label = format!("{} · {}", d.label, i + 1);
        actions.push(json!({
            "id":"revoke-user","label":format!("Sign out {label}"),"destructive":true,
            "detail":format!("Expires {} UTC",d.expiry),
            "confirmation":format!("Sign out {label}? Playback will stop on that device."),
            "values":{"id":a.id,"rev":a.rev,"session":digest(&d.login)}
        }));
    }
    if !devices.is_empty() {
        let warning = if own {
            "Sign out all your devices, including this one?"
        } else {
            "Sign this user out of all devices?"
        };
        actions.push(json!({
            "id":"revoke-user","label":"Sign out all devices","destructive":true,"confirmation":warning,
            "values":{"id":a.id,"rev":a.rev,"session":all_devices(&devices)}
        }));
    }
    Ok(())
}

fn creation(u: &User, libs: &[(String, String)], capable: bool) -> Value {
    let title = if admin(u) { "Users" } else { "Add reader" };
    json!({"title":title,"actions":[access(u,libs,None,capable)]})
}

pub(in crate::http::web) fn sections(c: &Connection, u: &User) -> Api<Vec<Value>> {
    if !admin(u) {
        return Err(FORBIDDEN);
    }
    let libs = libraries(c, u)?;
    let capable = libraries::capable(c, u)?;
    let usage = capable && libraries::activated(c)?;
    let mut sections = vec![creation(u, &libs, capable)];
    let mut st = c.prepare("SELECT id FROM users ORDER BY active DESC, username COLLATE NOCASE")?;
    for id in st.query_map([], |r| r.get::<_, String>(0))? {
        let a = account(c, &id?)?;
        let own = a.id == u.id;
        let mut actions = vec![];
        if own || a.role != "root" {
            actions.push(access(u, &libs, Some(&a), capable));
            controls(c, u, &a, &mut actions)?;
        }
        let title = if own {
            format!("{} (you)", a.name)
        } else {
            a.name
        };
        let role = ROLES.iter().find(|(r, _)| *r == a.role).ok_or(BAD)?.1;
        let state = if a.active { "Active" } else { "Disabled" };
        let mut detail = format!("{role}, {state}");
        if usage {
            detail.push_str(&format!(
                ". {} in Private.",
                settings::policy::usage(c, &a.id)?
            ));
        }
        sections.push(json!({"title":title,"detail":detail,"actions":actions}));
    }
    Ok(sections)
}

fn invite_revision(c: &Connection, u: &User, libs: &[(String, String)]) -> Api<String> {
    if admin(u) || !rights(c, u)?.invite {
        return Err(FORBIDDEN);
    }
    let generation: i64 =
        c.query_row("SELECT generation FROM native_identity", [], |r| r.get(0))?;
    Ok(digest(
        &json!(["invite", generation, u.id, libs]).to_string(),
    ))
}

fn access_values(
    f: &Command,
    u: &User,
    libs: &[(String, String)],
    a: Option<&Account>,
    capable: bool,
) -> Api<Fields> {
    let own = a.is_some_and(|a| a.id == u.id);
    let mut keys = vec!["username"];
    if !libs.is_empty() {
        if !f.values.contains_key("libraries") {
            return Err(BAD);
        }
        keys.push("libraries");
    }
    if a.is_some() {
        keys.extend(["id", "rev"])
    } else {
        keys.push("password")
    }
    if admin(u) {
        keys.push("download");
        if capable {
            keys.push("quota");
        }
        if !own {
            keys.push("role");
            keys.extend(
                RULES
                    .iter()
                    .map(|r| r.0)
                    .filter(|key| capable || *key != "private_upload"),
            );
        }
    }
    f.only(&keys)?;
    let mut values = Fields::new();
    if let Some(a) = a {
        values.insert("id".into(), a.id.clone());
        values.insert("rev".into(), a.rev.clone());
    }
    values.insert("username".into(), f.get("username").into());
    let selected = f.get("libraries");
    if !selected.is_empty() {
        for id in selected.split(',') {
            if id.is_empty() {
                return Err(BAD);
            }
            if !libs.iter().any(|l| l.0 == id) {
                return Err(FORBIDDEN);
            }
            if values.insert(format!("lib-{id}"), "on".into()).is_some() {
                return Err(BAD);
            }
        }
    }
    let mut role = "user";
    if admin(u) {
        if capable {
            values.insert("quota".into(), f.values.get("quota").ok_or(BAD)?.clone());
        }
        match f.get("download") {
            "1" => {
                values.insert("download".into(), "on".into());
            }
            "0" => (),
            _ => return Err(BAD),
        }
        if own {
            role = &u.role;
        } else {
            role = f.get("role");
            for (key, _) in RULES {
                if !capable && key == "private_upload" {
                    continue;
                }
                let value = f.get(key);
                if !matches!(value, "default" | "allow" | "deny") {
                    return Err(BAD);
                }
                values.insert(key.into(), value.into());
            }
        }
    }
    values.insert("role".into(), role.into());
    Ok(values)
}

fn operation(c: &Connection, u: &User, f: &Command) -> Api<Fields> {
    let delegated = f.area == "add-reader";
    let libs = libraries(c, u)?;
    if delegated {
        f.check(&invite_revision(c, u, &libs)?)?;
    } else {
        f.check(&settings::admin_revision(c, u)?)?;
    }
    let op = match (delegated, f.action.as_str()) {
        (true, "invite") | (false, "create-user") => "create",
        (false, "edit-user") => "edit",
        (false, "disable-user") => "disable",
        (false, "enable-user") => "enable",
        (false, "reset-password") => "reset",
        (false, "revoke-user") => "revoke",
        _ => return Err(BAD),
    };
    let a = if op == "create" {
        None
    } else {
        let a = account(c, f.get("id"))?;
        if a.role == "root" && a.id != u.id {
            return Err(FORBIDDEN);
        }
        if a.rev != f.get("rev") {
            return Err(CONFLICT);
        }
        Some(a)
    };
    let mut fields = if matches!(op, "create" | "edit") {
        access_values(f, u, &libs, a.as_ref(), libraries::capable(c, u)?)?
    } else {
        let a = a.ok_or(BAD)?;
        let mut values = Fields::from([
            ("id".into(), a.id.clone()),
            ("rev".into(), a.rev),
            ("confirm".into(), "on".into()),
        ]);
        match op {
            "reset" => f.only(&["id", "rev", "password"])?,
            "revoke" => {
                f.only(&["id", "rev", "session"])?;
                let devices = devices(c, u, &a.id)?;
                let requested = f.get("session");
                if devices.is_empty() {
                    return Err(CONFLICT);
                }
                if requested != all_devices(&devices) {
                    let device = devices
                        .into_iter()
                        .find(|d| digest(&d.login) == requested)
                        .ok_or(CONFLICT)?;
                    values.insert("session".into(), device.login);
                }
            }
            _ => {
                f.only(&["id", "rev"])?;
                if a.id == u.id {
                    return Err(FORBIDDEN);
                }
                if a.active != (op == "disable") {
                    return Err(CONFLICT);
                }
            }
        }
        values
    };
    fields.insert("op".into(), op.into());
    Ok(fields)
}

pub(in crate::http::web) async fn native(s: App, h: HeaderMap, mut f: Command) -> Reply {
    if f.area == "add-reader" && f.action.is_empty() {
        return manage::request(&s,&h,false,|c,u|{
            let libs=libraries(c,u)?;
            let rev=invite_revision(c,u,&libs)?;
            Ok(Json(json!({"title":"Add reader","revision":rev,"changed":false,"sections":[creation(u,&libs,false)]})))
        }).await;
    }
    let hash = if matches!(
        f.action.as_str(),
        "invite" | "create-user" | "reset-password"
    ) {
        // Check the exact target before using a hashing slot. The final write
        // rechecks the live device, actor, libraries and account revision.
        f = manage::request(&s, &h, false, move |c, u| {
            operation(c, u, &f)?;
            Ok(f)
        })
        .await?;
        Some(password_hash(&s, f.values.remove("password").ok_or(BAD)?).await?)
    } else {
        None
    };
    manage::request(&s, &h, true, move |c, u| {
        let fields = operation(c, u, &f)?;
        apply(c, u, &fields, hash)?;
        Ok(manage::changed(match f.action.as_str() {
            "invite" => "Reader added.",
            "create-user" => "User added.",
            "reset-password" => "Password reset. All devices signed out.",
            "revoke-user" => "Selected devices signed out.",
            "disable-user" => "Account disabled.",
            "enable-user" => "Account reactivated.",
            _ => "Account saved.",
        }))
    })
    .await
}

#[test]
fn native_account_changes_preserve_private_overrides_on_older_clients() {
    let (c, _) = super::tests::setup();
    c.execute_batch(
        "CREATE TABLE native_identity(generation INTEGER); INSERT INTO native_identity VALUES(1);
         INSERT INTO logins VALUES('admin','o','admin','admin-r',9999999999999,9999999999999);
         INSERT INTO private_sessions VALUES('admin');
         UPDATE library_policy SET enabled=1;",
    )
    .unwrap();
    let owner = authenticate(&c, "admin").unwrap();
    let form = || {
        let sections = sections(&c, &owner).unwrap();
        let edit = &sections.iter().find(|s| s["title"] == "Sam").unwrap()["actions"][0];
        let mut values = edit["values"].clone();
        for field in edit["fields"].as_array().unwrap() {
            values[field["key"].as_str().unwrap()] = field["value"].clone();
        }
        serde_json::from_value::<Command>(json!({"area":"admin","action":"edit-user","values":values,"revision":settings::admin_revision(&c,&owner).unwrap()})).unwrap()
    };
    let mut edit = form();
    edit.values.insert("private_upload".into(), "allow".into());
    edit.values.insert("manage_shared".into(), "deny".into());
    edit.values.insert("upload".into(), "deny".into());
    edit.values.insert("quota".into(), "1 GB".into());
    edit.values
        .insert("libraries".into(), libraries::own(&c, "m").unwrap());
    assert!(matches!(
        operation(&c, &owner, &edit),
        Err(Error(Code::FORBIDDEN))
    ));
    edit.values.insert("libraries".into(), String::new());
    apply(&c, &owner, &operation(&c, &owner, &edit).unwrap(), None).unwrap();
    assert!(account(&c, "m").unwrap().libraries.is_empty());
    assert!(matches!(
        operation(&c, &owner, &edit),
        Err(Error(Code::CONFLICT))
    ));
    c.execute("DELETE FROM private_sessions", []).unwrap();
    let mut legacy = form();
    assert!(!legacy.values.contains_key("private_upload") && !legacy.values.contains_key("quota"));
    legacy.values.insert("quota".into(), "unlimited".into());
    assert!(matches!(
        operation(&c, &owner, &legacy),
        Err(Error(Code::BAD_REQUEST))
    ));
    legacy.values.remove("quota");
    legacy.values.insert("username".into(), "Taylor".into());
    apply(&c, &owner, &operation(&c, &owner, &legacy).unwrap(), None).unwrap();
    assert_eq!(account(&c, "m").unwrap().limit, "1 GB");
    assert!(c.prepare("SELECT 1 FROM effective_permissions WHERE id='m' AND private_upload AND NOT upload AND NOT manage_shared").unwrap().exists([]).unwrap());
}
