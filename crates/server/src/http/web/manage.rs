//! Native management operations use the activated device session. A command
//! describes one domain action. The apps own navigation, layout and consent.
use super::*;
use axum::{
    extract::Multipart,
    middleware::{Next, from_fn},
};
use std::collections::HashMap;

const JSON_LIMIT: usize = 512 * 1024;
const FILE_LIMIT: usize = 8 * 1024 * 1024;

pub(super) fn routes() -> Router<App> {
    Router::new()
        .route(
            "/v1/manage",
            post(dispatch).layer(DefaultBodyLimit::max(JSON_LIMIT)),
        )
        .route("/v1/preview/themes", post(theme_preview))
        .route("/v1/preview/{area}/{id}", post(art_preview))
        .layer(DefaultBodyLimit::max(9 * 1024 * 1024))
        .layer(from_fn(errors))
        .route("/v1/art/image/{nonce}", get(artwork::native_image))
        .route("/v1/output/{job}", get(jobs::native_artifact))
        .merge(uploads::native_routes(JSON_LIMIT))
}

pub(super) async fn request<T: Send + 'static>(
    s: &App,
    h: &HeaderMap,
    write: bool,
    work: impl FnOnce(&Connection, &User) -> Api<T> + Send + 'static,
) -> Api<T> {
    s.request(h, write, move |c, u| {
        if !tools::eligible(c, u)? {
            return Err(FORBIDDEN);
        }
        work(c, u)
    })
    .await
}

// Don't expose extractor diagnostics, provider payloads, paths or server errors.
async fn errors(req: axum::extract::Request, next: Next) -> Response {
    let res = next.run(req).await;
    let code = res.status();
    if code.is_success() {
        return res;
    }
    let message = match code {
        Code::UNAUTHORIZED => "Sign in again to continue.",
        Code::FORBIDDEN => "You don’t have permission to do that.",
        Code::NOT_FOUND => "This item is no longer available.",
        Code::CONFLICT => "This name is taken or the information changed. Refresh and try again.",
        Code::GONE => "This preview expired. Create another preview.",
        Code::PAYLOAD_TOO_LARGE => "The file or request is too large.",
        Code::UNPROCESSABLE_ENTITY => "Check the file format and the values you entered.",
        Code::TOO_MANY_REQUESTS => "Pagehound is busy. Try again shortly.",
        Code::BAD_GATEWAY => "The provider didn’t return a usable result.",
        _ if code.is_client_error() => "Check the information you entered.",
        _ => "Pagehound couldn’t complete the request.",
    };
    (code, Json(json!({"code":code.as_u16(),"message":message}))).into_response()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Command {
    pub area: String,
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub action: String,
    #[serde(default)]
    pub revision: String,
    #[serde(default)]
    pub values: HashMap<String, String>,
}
impl Command {
    pub fn get(&self, name: &str) -> &str {
        self.values
            .get(name)
            .map(String::as_str)
            .unwrap_or_default()
    }
    pub fn check(&self, revision: &str) -> Api<()> {
        if self.revision != revision {
            return Err(CONFLICT);
        }
        Ok(())
    }
    pub fn only(&self, keys: &[&str]) -> Api<()> {
        if self.values.keys().all(|k| keys.contains(&k.as_str())) {
            Ok(())
        } else {
            Err(BAD)
        }
    }
}
pub(super) fn changed(message: &str) -> Json<Value> {
    Json(json!({"title":"Pagehound","changed":true,"message":message,"sections":[]}))
}

async fn dispatch(State(s): State<App>, h: HeaderMap, Json(f): Json<Command>) -> Reply {
    let targeted = matches!(f.area.as_str(), "edit" | "covers" | "portraits" | "convert");
    if targeted == f.id.is_empty()
        || f.id.len() > 512
        || f.action.len() > 64
        || f.revision.len() > 256
        || f.values.len() > 256
        || f.action.is_empty() && !f.values.is_empty()
    {
        return Err(BAD);
    }
    let action_login = if f.action.is_empty() {
        None
    } else {
        Some(request(&s, &h, false, |_, u| Ok(u.login.clone())).await?)
    };
    let account_change = matches!(f.area.as_str(), "admin" | "settings") && !f.action.is_empty();
    let app = s.clone();
    let result = match f.area.as_str() {
        "settings" => settings::native(s, h, f).await,
        "admin"
            if matches!(
                f.action.as_str(),
                "create-user"
                    | "edit-user"
                    | "disable-user"
                    | "enable-user"
                    | "reset-password"
                    | "revoke-user"
            ) =>
        {
            members::native(s, h, f).await
        }
        "admin" => settings::native(s, h, f).await,
        "add-reader" => members::native(s, h, f).await,
        "themes" => themes::native(s, h, f).await,
        "edit" => metadata::native(s, h, f).await,
        "covers" | "portraits" => artwork::native(s, h, f).await,
        "convert" | "activity" => jobs::native(s, h, f).await,
        "epub" => import::native(s, h, f).await,
        _ => Err(BAD),
    }?;
    if let Some(login) = action_login {
        sessions::after(&app, login).await;
    }
    if account_change && result.0["changed"] == true {
        // A committed operation must never look uncommitted if housekeeping is busy.
        uploads::prune(&app).await;
    }
    Ok(result)
}

pub(super) struct Upload {
    pub data: axum::body::Bytes,
}
async fn file(mut form: Multipart, theme: bool) -> Api<Upload> {
    let part = form.next_field().await.map_err(|_| BAD)?.ok_or(BAD)?;
    if part.name() != Some("file") {
        return Err(BAD);
    }
    part.file_name()
        .filter(|n| !n.is_empty() && n.len() <= 512 && !n.chars().any(char::is_control))
        .ok_or(BAD)?;
    let data = part.bytes().await.map_err(|e| Error(e.status()))?;
    if data.is_empty() {
        return Err(BAD);
    }
    if data.len() > FILE_LIMIT {
        return Err(Error(Code::PAYLOAD_TOO_LARGE));
    }
    if theme {
        let permission = form.next_field().await.map_err(|_| BAD)?.ok_or(BAD)?;
        if permission.name() != Some("licensed")
            || permission.text().await.map_err(|_| BAD)? != "on"
        {
            return Err(BAD);
        }
    }
    if form.next_field().await.map_err(|_| BAD)?.is_some() {
        return Err(BAD);
    }
    Ok(Upload { data })
}

async fn theme_preview(State(s): State<App>, h: HeaderMap, form: Multipart) -> Reply {
    let login = request(&s, &h, false, |c, u| {
        themes::permit_native(c, u)?;
        Ok(u.login.clone())
    })
    .await?;
    let result = themes::native_upload(s.clone(), h, file(form, true).await?).await?;
    sessions::after(&s, login).await;
    Ok(result)
}

async fn art_preview(
    State(s): State<App>,
    h: HeaderMap,
    Path((area, id)): Path<(String, String)>,
    form: Multipart,
) -> Reply {
    if !matches!(area.as_str(), "covers" | "portraits") || id.len() > 512 {
        return Err(BAD);
    }
    let login = request(&s, &h, false, |c, u| {
        if rights(c, u)?.metadata {
            Ok(u.login.clone())
        } else {
            Err(FORBIDDEN)
        }
    })
    .await?;
    let result = artwork::native_upload(s.clone(), h, area, id, file(form, false).await?).await?;
    sessions::after(&s, login).await;
    Ok(result)
}
