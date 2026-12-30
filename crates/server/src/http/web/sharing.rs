//! Reviewed, atomic transitions for managed editions. Browsers and negotiated
//! native devices use the same permissions, snapshots and durable receipts.
use super::*;
use serde::Serialize;

mod browser;
mod commit;
mod review;
#[cfg(test)]
mod tests;

pub(super) use browser::{book_actions, edition_actions, series_action, web_routes};
use commit::confirm;
use review::preview;

pub(super) fn init(c: &Connection) -> rusqlite::Result<()> {
    c.execute_batch(include_str!("sharing/schema.sql"))
}

pub(super) fn routes() -> Router<App> {
    Router::new()
        .route("/v1/sharing/{item}", get(available))
        .route("/v1/sharing/preview", post(native_preview))
        .route("/v1/sharing/confirm", post(native_confirm))
        .route("/v1/sharing/cover/{item}", get(native_cover))
        .layer(DefaultBodyLimit::max(128 * 1024))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Action {
    Share,
    MoveBack,
    Withdraw,
    DeletePrivate,
}

impl Action {
    fn retires(self) -> bool {
        matches!(self, Self::Withdraw | Self::DeletePrivate)
    }

    fn code(self) -> &'static str {
        match self {
            Self::Share => "share",
            Self::MoveBack => "move_back",
            Self::Withdraw => "withdraw",
            Self::DeletePrivate => "delete_private",
        }
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Selection {
    action: Action,
    #[serde(default)]
    library: String,
    #[serde(default)]
    item: String,
    #[serde(default)]
    items: Vec<String>,
    #[serde(default)]
    series: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Confirmation {
    decision_id: String,
    operation_id: String,
    action: Action,
    library: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Review {
    decision_id: String,
    action: Action,
    library: String,
    name: String,
    message: String,
    editions: Vec<Edition>,
    can_confirm: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Edition {
    item: String,
    kind: String,
    title: String,
    author: String,
    bytes: i64,
    audience_revision: i64,
    status: &'static str,
    existing: Option<String>,
    cover: String,
    metadata: Value,
}

#[derive(Serialize, Deserialize)]
struct Outcome {
    action: Action,
    library: String,
    items: Vec<String>,
    skipped: Vec<String>,
}

fn generation(c: &Connection) -> Api<i64> {
    Ok(c.query_row("SELECT generation FROM native_identity", [], |r| r.get(0))?)
}

fn require_scope(c: &Connection, u: &User) -> Api<()> {
    if !libraries::capable(c, u)? {
        return Err(Error(Code::UPGRADE_REQUIRED));
    }
    if !libraries::activated(c)? {
        return Err(FORBIDDEN);
    }
    Ok(())
}

/// Capability hints must never disclose managed status, contributors or
/// private IDs to a shared-only login. Re-evaluate on preview and confirm.
pub(super) fn actions(c: &Connection, u: &User, item: &str) -> Api<Vec<&'static str>> {
    if !libraries::capable(c, u)? || !libraries::activated(c)? {
        return Ok(vec![]);
    }
    let (managed, private, mine) = c
        .query_row(
            "SELECT m.item IS NOT NULL AND m.retired IS NULL AND EXISTS(SELECT 1 FROM uploaded_books WHERE item=i.id), p.owner IS NOT NULL,
                coalesce(m.contributor=?1,0)
         FROM items i JOIN library_access g ON g.library=i.library AND g.user=?1
         LEFT JOIN private_libraries p ON p.library=i.library
         LEFT JOIN managed_editions m ON m.item=i.id
         WHERE i.id=?2 AND i.active=1 AND (p.owner IS NULL OR p.owner=?1)",
            params![u.id, item],
            |r| {
                Ok((
                    r.get::<_, bool>(0)?,
                    r.get::<_, bool>(1)?,
                    r.get::<_, bool>(2)?,
                ))
            },
        )
        .optional()?
        .ok_or(MISSING)?;
    if !managed {
        return Ok(vec![]);
    }
    let rights = rights(c, u)?;
    let mut allowed = Vec::new();
    if private {
        if mine
            && rights.upload
            && libraries::enabled(c)?
            && c.prepare("SELECT 1 FROM grants WHERE user=?")?
                .exists([&u.id])?
        {
            allowed.push(Action::Share.code());
        }
        allowed.push(Action::DeletePrivate.code());
    } else {
        if mine && rights.private_upload && libraries::enabled(c)? {
            allowed.push(Action::MoveBack.code());
        }
        if mine || rights.manage_shared {
            allowed.push(Action::Withdraw.code());
        }
    }
    Ok(allowed)
}

async fn available(State(s): State<App>, h: HeaderMap, Path(item): Path<String>) -> Reply {
    manage::request(&s, &h, false, move |c, u| {
        require_scope(c, u)?;
        Ok(Json(json!({"actions": actions(c, u, &item)?})))
    })
    .await
}

async fn native_preview(State(s): State<App>, h: HeaderMap, Json(f): Json<Selection>) -> Reply {
    manage::request(&s, &h, true, move |c, u| {
        let review = preview(c, u, &f)?;
        sessions::record(c, &u.login)?;
        Ok(Json(json!(review)))
    })
    .await
}

async fn native_confirm(State(s): State<App>, h: HeaderMap, Json(f): Json<Confirmation>) -> Reply {
    manage::request(&s, &h, true, move |c, u| {
        let result = confirm(c, u, &f)?;
        sessions::record(c, &u.login)?;
        Ok(Json(json!(result)))
    })
    .await
}

// A promotion publishes the art embedded in the file, never an edited cover
// or its restoration history. Do not use the current catalog cover for review.
fn original(c: &Connection, u: &User, item: &str) -> Api<media::CoverRequest> {
    require_scope(c, u)?;
    if !actions(c, u, item)?.contains(&"share") {
        return Err(MISSING);
    }
    media::original_cover_request(c, u, item)
}

async fn native_cover(
    State(s): State<App>,
    h: HeaderMap,
    Path(item): Path<String>,
) -> Api<Response> {
    let _slot = s.image_slot().await?;
    let b = manage::request(&s, &h, false, move |c, u| original(c, u, &item)).await?;
    media::render_cover(&s, b).await
}
