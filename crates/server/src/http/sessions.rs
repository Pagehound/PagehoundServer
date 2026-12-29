//! Only explicit activity advances a login. Authentication also runs on
//! background polls, socket checks and refreshes, so it stays read-only.
use super::*;

pub(super) const WINDOW: i64 = 90 * 24 * HOUR;

pub(super) fn upgrade(c: &mut Connection) -> rusqlite::Result<()> {
    let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
    // The previous schema recorded no last-use time. Give live logins one
    // full window at upgrade, including devices between hourly access tokens.
    if !tx.table_exists(None, "rolling_logins")? {
        tx.execute_batch(
            "CREATE TABLE rolling_logins(version INTEGER PRIMARY KEY) STRICT;
                          INSERT INTO rolling_logins VALUES(1);",
        )?;
        let at = now();
        tx.execute(
            "UPDATE logins SET expires=?2,
                 access_until=CASE WHEN access GLOB 'web:*' THEN ?2 ELSE access_until END
             WHERE expires>?1 AND expires<=?3 AND (access NOT GLOB 'web:*' OR access_until>?1)
               AND user IN (SELECT id FROM users WHERE active=1)
               AND id NOT IN (SELECT login FROM native_preview)
               AND NOT EXISTS(SELECT 1 FROM native_tools WHERE child=logins.id)",
            params![at, at + WINDOW, at + 30 * 24 * HOUR],
        )?;
    }
    tx.commit()
}

// Call in an immediate transaction, after authorization. The immutable login
// survives token rotation. Its deletion or expiry always wins over a late touch.
pub(super) fn record(c: &Connection, login: &str) -> Api<()> {
    let at = now();
    let changed = c.execute(
        "UPDATE logins SET expires=max(expires,?3),
             access_until=CASE WHEN access GLOB 'web:*' THEN max(expires,?3) ELSE access_until END
         WHERE id=?1 AND expires>?2 AND (access NOT GLOB 'web:*' OR access_until>?2)
           AND user IN (SELECT id FROM users WHERE active=1)
           AND NOT EXISTS(SELECT 1 FROM native_preview WHERE login=?1)
           AND NOT EXISTS(SELECT 1 FROM native_tools WHERE child=?1)",
        params![login, at, at + WINDOW],
    )?;
    if changed != 1 {
        return Err(DENIED);
    }
    Ok(())
}

// For handlers with read transactions or streaming responses. Don't upgrade
// a deferred transaction or turn a successful submission into a retry.
pub(super) async fn after(s: &App, login: String) {
    let _ = s
        .run(move |c| {
            let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
            record(&tx, &login)?;
            tx.commit()?;
            Ok(())
        })
        .await;
}

pub(super) async fn activity(State(s): State<App>, h: HeaderMap, body: axum::body::Bytes) -> Reply {
    if !body.is_empty() {
        return Err(BAD);
    }
    s.request(&h, true, |c, u| {
        record(c, &u.login)?;
        Ok(Json(json!({"ok":true})))
    })
    .await
}
