//! Audience policy. Connections are opened per HTTP request. Restrict an
//! unnegotiated request before loading any books or following a companion.
use super::*;

pub(super) fn enabled(c: &Connection) -> Api<bool> {
    Ok(c.query_row("SELECT enabled=1 FROM library_policy", [], |r| r.get(0))?)
}
pub(super) fn activated(c: &Connection) -> Api<bool> {
    Ok(c.query_row("SELECT enabled<>0 FROM library_policy", [], |r| r.get(0))?)
}
pub(in crate::http) fn capable(c: &Connection, u: &User) -> Api<bool> {
    Ok(c.prepare("SELECT 1 FROM private_sessions WHERE login=?")?
        .exists([&u.login])?)
}
pub(super) fn private(c: &Connection, library: &str) -> Api<bool> {
    Ok(
        c.prepare("SELECT 1 FROM private_libraries WHERE library=?")?
            .exists([library])?,
    )
}
pub(super) fn own(c: &Connection, user: &str) -> Api<String> {
    c.query_row(
        "SELECT library FROM private_libraries WHERE owner=?",
        [user],
        |r| r.get(0),
    )
    .optional()?
    .ok_or(FORBIDDEN)
}
pub(super) fn quota(c: &Connection, user: &str, additional: i64) -> Api<()> {
    let (used, reserved, limit): (i64, i64, Option<i64>) = c.query_row(
        "SELECT used, coalesce((SELECT bytes FROM upload_reservations
            WHERE user=?1 AND expires>?2),0), quota FROM library_usage WHERE user=?1",
        params![user, now()],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    if additional < 0
        || used
            .checked_add(reserved)
            .and_then(|v| v.checked_add(additional))
            .is_none_or(|total| limit.is_some_and(|max| total > max))
    {
        return Err(Error(Code::PAYLOAD_TOO_LARGE));
    }
    Ok(())
}
pub(super) fn destinations(c: &Connection, u: &User) -> Api<Value> {
    let mut choices = Vec::new();
    if !activated(c)? || capable(c, u)? {
        let p = rights(c, u)?;
        if p.upload {
            let mut q = c.prepare(
                "SELECT id,name FROM shared_libraries JOIN grants ON library=id
                WHERE user=? ORDER BY name COLLATE NOCASE,id",
            )?;
            for row in q.query_map([&u.id], |r| {
                Ok(json!({"id":r.get::<_,String>(0)?,
                "name":r.get::<_,String>(1)?,"visibility":"shared"}))
            })? {
                choices.push(row?);
            }
        }
        if enabled(c)? && p.private_upload {
            choices.push(json!({"id":own(c,&u.id)?,"name":"Private","visibility":"private"}));
        }
    }
    Ok(Value::Array(choices))
}
pub(super) fn options(c: &Connection, u: &User) -> Api<Value> {
    let choices = destinations(c, u)?;
    let (used,limit,default):(i64,Option<i64>,bool)=c.query_row(
        "SELECT used,quota,(SELECT default_private FROM library_policy) FROM library_usage WHERE user=?",
        [&u.id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?)))?;
    // Retain the intended audience even during a pause or a permissions change.
    // A client must then ask for a choice before sharing.
    let default = default
        || choices
            .as_array()
            .is_some_and(|all| all.len() == 1 && all[0]["visibility"] == "private");
    Ok(
        json!({"enabled":activated(c)?,"defaultPrivate":default,"destinations":choices,
        "usedBytes":used,"quotaBytes":limit}),
    )
}
pub(in crate::http) fn restrict(c: &Connection, u: &User, listener: bool) -> Api<()> {
    if (listener || !capable(c, u)?) && !editions::legacy(c)? {
        c.execute_batch("CREATE TEMP TABLE legacy_scope(flag INTEGER);")?;
        filter(c, "shared")?;
    }
    Ok(())
}

pub(super) fn scope_hint(u: &User, scope: &str) -> String {
    digest(&format!("scope:{}:{scope}", u.login))
}

// Browsing depends on grants, not upload rights. The cookie can only select
// an option still offered to the same login, and never overrides a URL.
pub(super) fn scopes(c: &Connection, u: &User, q: &mut Options, saved: Option<&str>) -> Api<()> {
    q.scopes.push(("all".into(), "All books".into()));
    if !capable(c, u)? {
        return Ok(());
    }
    let mut stmt = c.prepare(
        "SELECT id,name FROM shared_libraries JOIN grants ON library=id
         WHERE user=? ORDER BY name COLLATE NOCASE,id",
    )?;
    let shared = stmt
        .query_map([&u.id], |r| {
            Ok((format!("library:{}", r.get::<_, String>(0)?), r.get(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let private = activated(c)?;
    if private || shared.len() > 1 {
        q.scopes.push(("shared".into(), "Shared".into()));
    }
    if private {
        q.scopes.push(("private".into(), "Private".into()));
    }
    if q.scope.is_none()
        && let Some(saved) = saved
    {
        q.scope = q
            .scopes
            .iter()
            .chain(&shared)
            .find(|(id, _)| scope_hint(u, id) == saved)
            .map(|(id, _)| id.clone());
    }
    // A still-authorized deep link or selection survives losing another grant.
    if shared.len() > 1 || shared.iter().any(|(id, _)| id == q.scope()) {
        q.scopes.extend(shared);
    }
    Ok(())
}

// Scope narrows the already authorized projection. Recreate dependent views
// in temp as well, because permanent SQLite views resolve in main.
pub(super) fn filter(c: &Connection, scope: &str) -> Api<()> {
    match scope {
        "private" => c.execute_batch(
            "CREATE TEMP VIEW library_access AS SELECT * FROM main.library_access
            WHERE library IN (SELECT library FROM main.private_libraries)",
        )?,
        "shared" => c.execute_batch(
            "CREATE TEMP VIEW library_access AS SELECT * FROM main.library_access
            WHERE library NOT IN (SELECT library FROM main.private_libraries)",
        )?,
        "" | "all" => return Ok(()),
        _ if let Some(id) = scope.strip_prefix("library:") => {
            // SQLite views cannot take bound parameters. Keep the ID as data.
            c.execute(
                "CREATE TEMP TABLE selected_library(id TEXT PRIMARY KEY)",
                [],
            )?;
            c.execute("INSERT INTO selected_library VALUES(?)", [id])?;
            c.execute_batch(
                "CREATE TEMP VIEW library_access AS SELECT a.* FROM main.library_access a
                 JOIN main.shared_libraries l ON l.id=a.library
                 JOIN temp.selected_library s ON s.id=a.library",
            )?;
        }
        _ => return Err(BAD),
    }
    c.execute_batch(
        "CREATE TEMP VIEW joined_books AS
        SELECT j.user,j.ebook,j.audio FROM main.joined_books j
        JOIN main.items e ON e.id=j.ebook JOIN main.items a ON a.id=j.audio
        JOIN temp.library_access ge ON ge.user=j.user AND ge.library=e.library
        JOIN temp.library_access ga ON ga.user=j.user AND ga.library=a.library;
        ",
    )?;
    editions::scope_works(c)?;
    let sql: String = c.query_row(
        "SELECT sql FROM main.sqlite_schema WHERE name='book_genres' AND type='view'",
        [],
        |r| r.get(0),
    )?;
    c.execute(&sql.replacen("CREATE VIEW", "CREATE TEMP VIEW", 1), [])?;
    Ok(())
}
