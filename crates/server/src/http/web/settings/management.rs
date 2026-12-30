//! Native account and server settings. Appearance has its own revision and endpoint.
use super::*;
use manage::Command;

fn toggle(key: &str, label: &str, on: bool) -> Value {
    json!({"key":key, "label":label, "kind":"toggle", "value":if on {"1"} else {"0"}})
}

fn enabled(f: &Command, name: &str) -> Api<bool> {
    match f.get(name) {
        "1" => Ok(true),
        "0" => Ok(false),
        _ => Err(BAD),
    }
}

fn boolean(name: &str) -> bool {
    choices(name)
        .iter()
        .all(|(v, _)| matches!(*v, "yes" | "no"))
}

pub(super) fn option(key: &str, label: &str, value: &str) -> Value {
    if boolean(key) {
        return toggle(key, label, value == "yes");
    }
    let choices: Vec<_> = choices(key)
        .iter()
        .map(|(v, l)| json!({"value":v,"label":l}))
        .collect();
    json!({"key":key, "label":label, "kind":"choice", "value":value, "choices":choices})
}

fn personal(c: &Connection, u: &User, f: Command) -> Reply {
    let reading = Reading::load(c, u)?;
    let finish = native::finish_revision(c, u)?;
    let rev = digest(&json!(["preferences", reading.revision, finish]).to_string());
    if !f.action.is_empty() {
        f.check(&rev)?;
    }
    if f.action == "preferences" {
        f.only(&["follow", "highlight", "markRead"])?;
        save_reading(
            c,
            u,
            Some(&reading.revision),
            f.get("follow"),
            enabled(&f, "highlight")?,
        )?;
        save_finish(c, u, finish, enabled(&f, "markRead")?)?;
        return Ok(manage::changed("Preferences saved."));
    }

    let others = c.prepare(
        "SELECT id FROM account_devices WHERE user=?1 AND expires>?2 AND id<>?3 AND browser IS NOT ?3 ORDER BY id"
    )?.query_map(params![u.id,now(),u.login],|r|r.get::<_,String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let sessions = digest(&json!([u.login, others]).to_string());
    if f.action == "revoke" {
        f.only(&["sessions"])?;
        if others.is_empty() || f.get("sessions") != sessions {
            return Err(CONFLICT);
        }
        members::revoke(c, &u.id, &u.login)?;
        return Ok(manage::changed("Other sessions signed out."));
    }
    if !f.action.is_empty() {
        return Err(BAD);
    }
    let marked = c
        .prepare("SELECT 1 FROM native_finish WHERE user=? AND mark")?
        .exists([&u.id])?;
    let mut sections = vec![json!({
        "title":"Reading and listening",
        "detail":"Keep together follows verified passages. Independent places stay separate.",
        "actions":[{"id":"preferences","label":"Save preferences","fields":[
            option("follow","When switching formats",&reading.follow),
            toggle("highlight","Mark the narrated paragraph",reading.highlight),
            toggle("markRead","Mark the ebook as read when I finish listening",marked)
        ]}]
    })];
    if !others.is_empty() {
        sections.push(
            json!({"title":format!("Other sessions ({})",others.len()),"actions":[{
                "id":"revoke","label":"Sign out other sessions","values":{"sessions":sessions},
                "confirmation":"Sign out all other sessions? Playback will stop on those devices.",
                "destructive":true
            }]}),
        );
    }
    if libraries::activated(c)? && libraries::capable(c, u)? {
        sections
            .push(json!({"title":"Private storage","detail":policy::usage(c,&u.id)?,"actions":[]}));
    }
    let mut st=c.prepare(
        "SELECT l.name,count(*) FILTER (WHERE i.kind='epub'),count(*) FILTER (WHERE i.kind='audio')
        FROM shared_libraries l JOIN grants g ON l.id=g.library
        LEFT JOIN items i ON i.library=l.id AND i.active=1 WHERE g.user=? GROUP BY l.id ORDER BY l.name"
    )?;
    for row in st.query_map([&u.id], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, i64>(1)?,
            r.get::<_, i64>(2)?,
        ))
    })? {
        let (name, ebooks, audio) = row?;
        let ebook = if ebooks == 1 { "ebook" } else { "ebooks" };
        let audiobook = if audio == 1 {
            "audiobook"
        } else {
            "audiobooks"
        };
        sections.push(json!({"title":name,"detail":format!("{ebooks} {ebook}, {audio} {audiobook}"),"actions":[]}));
    }
    Ok(Json(
        json!({"title":u.name,"revision":rev,"changed":false,"sections":sections}),
    ))
}

// Include the offered choices and server generation. A background scan consuming
// its queue flag doesn't change any of the administrator's editable defaults.
pub(in crate::http::web) fn admin_revision(c: &Connection, u: &User) -> Api<String> {
    if !admin(u) {
        return Err(FORBIDDEN);
    }
    let state:String = c.query_row(
        "SELECT json_array(generation,
            (SELECT json_group_array(json_array(name,value) ORDER BY name) FROM server_options WHERE name!='pending_scan'),
            (SELECT json_group_array(json_array(id,name) ORDER BY id) FROM shared_libraries),
            (SELECT json_group_array(json_array(id,name,light,dark) ORDER BY id) FROM palettes))
         FROM native_identity",[],|r|r.get(0))?;
    Ok(digest(
        &json!([
            "admin",
            u.id,
            state,
            jobs::BITRATES,
            libraries::capable(c, u)?,
            policy::Policy::load(c)?
        ])
        .to_string(),
    ))
}

fn theme_actions(c: &Connection) -> Api<Vec<Value>> {
    let (default, palettes) = themes::available(c)?;
    let choices: Vec<_> = palettes
        .iter()
        .skip(1)
        .map(|(id, name, _, _)| json!({"value":id,"label":name}))
        .collect();
    let mut result = vec![json!({
        "id":"default-theme","label":"Save server default",
        "detail":"Readers with a personal choice keep it.",
        "fields":[{"kind":"choice","key":"theme","label":"Server default","value":default,"choices":choices}]
    })];
    let mut count = c.prepare(
        "SELECT count(*) FROM (SELECT user FROM preferences WHERE theme=?1
            UNION SELECT user FROM dark_preferences WHERE theme=?1)",
    )?;
    for (id, name, _, _) in palettes.iter().skip(2) {
        if id == &default {
            continue;
        }
        let users: i64 = count.query_row([id], |r| r.get(0))?;
        result.push(json!({
            "id":"remove-theme","label":format!("Remove {name}"),"values":{"id":id},
            "confirmation":format!("Remove {name}? {users} personal selections will revert to the server default."),
            "destructive":true
        }));
    }
    Ok(result)
}

fn administration(c: &Connection, u: &User, rev: &str) -> Reply {
    let mut sections = vec![];
    let capable = libraries::capable(c, u)?;
    for (page, title) in SECTIONS {
        let mut actions = vec![];
        match page {
            "users" => {
                sections.extend(members::sections(c, u)?);
                continue;
            }
            "general" => actions.push(json!({"id":page,"label":"Save server name","fields":[{
                "key":"name","label":"Server name","kind":"text","required":true,
                "value":setting(c,"name","Pagehound")?
            }]})),
            "themes" => actions = theme_actions(c)?,
            "private-libraries" if !capable => continue,
            "private-libraries" => actions.push(policy::Policy::load(c)?.action()),
            _ => {
                let mut controls = vec![];
                for (name, label, _) in offered_fields(page, capable) {
                    let value = setting(c, name, choices(name)[0].0)?;
                    controls.push(option(name, label, &value))
                }
                let detail = if page == "permissions" {
                    "Reader defaults include guests. Shared permissions require access to the library. Set individual permissions in Users.".to_string()
                } else {
                    fields(page)
                        .iter()
                        .map(|(_, _, hint)| *hint)
                        .collect::<Vec<_>>()
                        .join(" ")
                };
                actions.push(
                    json!({"id":page,"label":format!("Save {}",title.to_lowercase()),
                    "detail":detail,"fields":controls}),
                );
                if page == "library" {
                    actions.push(json!({"id":"scan","label":"Scan now"}));
                }
            }
        }
        let mut section = json!({"title":title,"actions":actions});
        if page == "library" {
            let names = c
                .prepare("SELECT name FROM shared_libraries ORDER BY name COLLATE NOCASE")?
                .query_map([], |r| r.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            section["detail"] = json!(names.join(" · "));
        }
        sections.push(section);
    }
    Ok(Json(
        json!({"title":"Administration","revision":rev,"changed":false,"sections":sections}),
    ))
}

fn admin_command(c: &Connection, u: &User, mut f: Command) -> Reply {
    let rev = admin_revision(c, u)?;
    if f.action.is_empty() {
        return administration(c, u, &rev);
    }
    f.check(&rev)?;
    let page = match f.action.as_str() {
        "general" => {
            f.only(&["name"])?;
            let name = f.get("name").trim();
            if name.chars().count() > 36 || name.chars().any(char::is_control) {
                return Err(BAD);
            }
            "general"
        }
        "remove-theme" => {
            f.only(&["id"])?;
            remove_theme(c, u, f.get("id"))?;
            return Ok(manage::changed("Theme removed."));
        }
        "default-theme" => {
            f.only(&["theme"])?;
            "themes"
        }
        "scan" => {
            f.only(&[])?;
            "scan"
        }
        "private-libraries" => {
            f.only(&["enabled", "destination", "quota", "policyRevision"])?;
            "private-libraries"
        }
        page if !fields(page).is_empty() => {
            let capable = libraries::capable(c, u)?;
            let keys: Vec<_> = offered_fields(page, capable).map(|v| v.0).collect();
            f.only(&keys)?;
            for key in keys.into_iter().filter(|key| boolean(key)) {
                let value = if enabled(&f, key)? { "yes" } else { "no" };
                f.values.insert(key.into(), value.into());
            }
            page
        }
        _ => return Err(BAD),
    };
    save_admin(c, u, page, &f.values)?;
    Ok(manage::changed(if page == "scan" {
        "Scan requested."
    } else {
        "Settings saved."
    }))
}

pub(in crate::http::web) async fn native(s: App, h: HeaderMap, f: Command) -> Reply {
    manage::request(&s, &h, !f.action.is_empty(), move |c, u| {
        match f.area.as_str() {
            "settings" => personal(c, u, f),
            "admin" => admin_command(c, u, f),
            _ => Err(BAD),
        }
    })
    .await
}

#[cfg(test)]
mod tests;
