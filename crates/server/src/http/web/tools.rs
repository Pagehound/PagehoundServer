//! Explicit, short-lived browser access for advanced tools. The app bearer
//! never enters the browser. One device owns at most one grant or child.
use super::*;

const OPEN: &str = "__Host-pagehound-open";
const IDLE: i64 = HOUR / 2;

pub(super) fn embedded(u: &User) -> bool {
    u.login.starts_with("tool-")
}

pub(super) fn eligible(c: &Connection, u: &User) -> Api<bool> {
    Ok(c.prepare("SELECT 1 FROM native_devices WHERE login=?")?
        .exists([&u.login])?)
}

fn revoke(c: &Connection, u: &User, grant: Option<&str>) -> Api<Option<String>> {
    if !eligible(c, u)? {
        return Err(FORBIDDEN);
    }
    Ok(c.query_row(
        "DELETE FROM native_tools WHERE parent=?1 AND (?2 IS NULL OR id=?2) RETURNING child",
        params![u.login, grant],
        |r| r.get::<_, Option<String>>(0),
    )
    .optional()?
    .flatten())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Start {}

pub(super) async fn begin(State(s): State<App>, h: HeaderMap, Json(_): Json<Start>) -> Reply {
    let (old, grant) = s
        .request(&h, true, |c, u| {
            let old = revoke(c, u, None)?;
            let key = id();
            let ticket = token();
            c.execute(
                "INSERT INTO native_tools(parent,id,ticket,deadline) VALUES(?,?,?,?)",
                params![u.login, key, digest(&ticket), now() + 30_000],
            )?;
            Ok((old, json!({"id":key,"ticket":ticket})))
        })
        .await?;
    if let Some(login) = old {
        s.uploads.discard(&login);
    }
    Ok(Json(grant))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Close {
    id: String,
}

pub(super) async fn close(State(s): State<App>, h: HeaderMap, Json(f): Json<Close>) -> Reply {
    let old = s
        .request(&h, true, move |c, u| revoke(c, u, Some(&f.id)))
        .await?;
    if let Some(login) = old {
        s.uploads.discard(&login);
    }
    Ok(Json(json!({"ok":true})))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Destination {
    target: Option<String>,
}

fn destination(path: &str) -> bool {
    if matches!(
        path,
        "/settings" | "/admin" | "/add-reader" | "/themes" | "/upload" | "/epub" | "/activity"
    ) {
        return true;
    }
    [
        "/covers/",
        "/portraits/",
        "/edit/",
        "/book/",
        "/convert/",
        "/activity?job=",
    ]
    .iter()
    .any(|prefix| {
        path.strip_prefix(prefix).is_some_and(|id| {
            (1..=128).contains(&id.len())
                && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
    })
}

pub(super) async fn open(
    State(s): State<App>,
    method: Method,
    h: HeaderMap,
    Query(q): Query<Destination>,
) -> Api<Response> {
    if method != Method::GET {
        return Err(Error(Code::METHOD_NOT_ALLOWED));
    }
    let target = q.target.as_deref().unwrap_or("/settings");
    if !destination(target) {
        return Err(BAD);
    }
    // Only a fresh app-initiated top-level load, never a link or subresource.
    if h.contains_key(header::ORIGIN)
        || h.contains_key(header::REFERER)
        || h.get_all("sec-fetch-site")
            .iter()
            .any(|v| v != "none" && v != "same-origin")
        || h.get_all("sec-fetch-mode").iter().any(|v| v != "navigate")
        || h.get_all("sec-fetch-dest").iter().any(|v| v != "document")
        || h.get_all(header::COOKIE).iter().any(|v| {
            v.to_str().map_or(true, |line| {
                line.split(';').any(|part| {
                    part.split_once('=')
                        .is_some_and(|(name, _)| name.trim() == COOKIE)
                })
            })
        })
    {
        return Err(FORBIDDEN);
    }
    let ticket = named_cookie(&h, OPEN).ok_or(DENIED)?;
    let raw = s
        .run(move |c| {
            let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let at = now();
            let (key, user, expiry) = tx
                .query_row(
                    "SELECT t.id,l.user,min(l.expires,?3)
            FROM native_tools t JOIN logins l ON l.id=t.parent JOIN users u ON u.id=l.user
            WHERE t.ticket=?1 AND t.deadline>?2 AND u.active AND l.expires>?2",
                    params![digest(&ticket), at, at + 12 * HOUR],
                    |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, i64>(2)?,
                        ))
                    },
                )
                .optional()?
                .ok_or(DENIED)?;
            let child = format!("tool-{}", id());
            let raw = format!("t-{}", token());
            tx.execute(
                "INSERT INTO logins VALUES(?,?,?,?,?,?)",
                params![
                    child,
                    user,
                    access(&raw),
                    id(),
                    expiry.min(at + IDLE),
                    expiry
                ],
            )?;
            tx.execute(
                "UPDATE native_tools SET ticket=NULL,child=? WHERE id=?",
                params![child, key],
            )?;
            tx.commit()?;
            Ok(raw)
        })
        .await?;
    let mut res = Redirect::to(target).into_response();
    for value in [format!("{COOKIE}={raw}"), format!("{OPEN}=; Max-Age=0")] {
        res.headers_mut().append(
            header::SET_COOKIE,
            format!("{value}; Path=/; Secure; HttpOnly; SameSite=Lax")
                .parse()
                .unwrap(),
        );
    }
    Ok(res)
}

// Run before starting a read transaction, avoiding deferred lock upgrades.
// Authenticated foreground polls count. Throttle renewals to one per minute.
pub(super) fn renew(c: &mut Connection, raw: &str) -> Api<()> {
    if !raw.starts_with("t-") {
        return Ok(());
    }
    let key = access(raw);
    let at = now();
    let Some((login, until, cap)) = c
        .query_row(
            "SELECT id,access_until,expires FROM logins WHERE access=?",
            [&key],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, i64>(2)?,
                ))
            },
        )
        .optional()?
    else {
        return Err(DENIED);
    };
    if until < cap && until <= at + IDLE - 60_000 {
        let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
        authenticate(&tx, &key)?;
        tx.execute(
            "UPDATE logins SET access_until=min(expires,?1) WHERE id=?2 AND access_until=?3",
            params![now() + IDLE, login, until],
        )?;
        tx.commit()?;
    }
    Ok(())
}
