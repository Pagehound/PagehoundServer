//! Paint the saved appearance in the first document, even without the player.
use super::*;
use serde_json::Value;

const DAY: &str = "__Host-pagehound-day";
pub(super) fn clear_hint(res: &mut Response) {
    res.headers_mut().append(
        header::SET_COOKIE,
        format!("{DAY}=; Max-Age=0; Path=/; Secure; SameSite=Strict")
            .parse()
            .unwrap(),
    );
}

pub(super) fn hint(h: &HeaderMap) -> Option<&'static str> {
    let mut values = h
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|s| s.split(';'))
        .filter_map(|p| p.trim().split_once('='))
        .filter_map(|(k, v)| (k == DAY).then_some(v));
    match (values.next(), values.next()) {
        (Some("light"), None) => Some("light"),
        (Some("dark"), None) => Some("dark"),
        _ => None,
    }
}

#[derive(Clone, Default)]
pub(super) struct Appearance {
    pub mode: String,
    pub theme: String,
    pub night: String,
    pub palettes: Value,
    pub revision: String,
    pub choices: Vec<themes::Choice>,
    default_theme: String,
}
impl Appearance {
    pub fn load(c: &Connection, u: &User) -> Api<Self> {
        let (mode, theme, _, _) = settings::prefs(c, u)?;
        let night = settings::night(c, u)?;
        let (default_theme, choices) = themes::available(c)?;
        let generation: i64 =
            c.query_row("SELECT generation FROM native_identity", [], |r| r.get(0))?;
        // An edit is valid only for this account and the same set of offered colors.
        let revision = digest(
            &json!([generation, u.id, mode, theme, night, default_theme, choices]).to_string(),
        );
        let mut palettes = Value::Object(Default::default());
        for (id, _, light, dark) in &choices {
            // Paper & Ink lives in the stylesheet, including the system fallback.
            if id != "paper" && !(id.is_empty() && default_theme == "paper") {
                palettes[id] = json!(variants::pair(light, dark));
            }
        }
        Ok(Self {
            mode,
            theme,
            night,
            palettes,
            revision,
            choices,
            default_theme,
        })
    }
    fn response(&self) -> Reply {
        fn sample(s: &str, generated: bool) -> Api<Value> {
            let mut colors = s.split_ascii_whitespace();
            let mut next = || {
                colors
                    .next()
                    .and_then(themes::rgb)
                    .map(|v| v.0)
                    .ok_or(Error(Code::INTERNAL_SERVER_ERROR))
            };
            let (bg, text, accent) = (next()?, next()?, next()?);
            Ok(json!({"background":bg,"text":text,"accent":accent,"generated":generated}))
        }
        let mut themes = Vec::new();
        for (id, name, l, d) in self.choices.iter().skip(1) {
            let [light, dark] = variants::pair(l, d);
            themes.push(json!({"id":id,"name":name,"light":sample(&light,l.is_empty())?,"dark":sample(&dark,d.is_empty())?}));
        }
        Ok(Json(
            json!({"revision":self.revision,"mode":self.mode,"theme":self.theme,
            "night":self.night,"defaultTheme":self.default_theme,"themes":themes}),
        ))
    }

    fn initial(&self, day: Option<&'static str>) -> (&'static str, String) {
        let mode = match self.mode.as_str() {
            "contrast" => return ("contrast", String::new()),
            "light" => "light",
            "dark" => "dark",
            "day" => day.unwrap_or("system"),
            _ => "system",
        };
        let mut css = String::new();
        for (i, side) in ["light", "dark"].into_iter().enumerate() {
            if mode != "system" && mode != side {
                continue;
            }
            let key = if i == 1 && self.night != "same" {
                &self.night
            } else {
                &self.theme
            };
            let Some(sample) = self.palettes[key][i].as_str() else {
                continue;
            };
            // Only six-digit RGB literals may enter the raw-text style element.
            let mut colors = sample.split_ascii_whitespace();
            let (Some(bg), Some(text), Some(accent), None) =
                (colors.next(), colors.next(), colors.next(), colors.next())
            else {
                continue;
            };
            if ![bg, text, accent].iter().all(|s| {
                s.len() == 7 && s.starts_with('#') && s[1..].bytes().all(|c| c.is_ascii_hexdigit())
            }) {
                continue;
            }
            let rule = format!(
                ":root{{--custom-bg:{bg};--custom-text:{text};--custom-accent:{accent};--hint:var(--text)}}.swatch.default{{color:var(--text)}}"
            );
            if mode == "system" {
                css.push_str(&format!("@media(prefers-color-scheme:{side}){{{rule}}}"));
            } else {
                css.push_str(&rule)
            }
        }
        (mode, css)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Change {
    revision: String,
    mode: String,
    theme: String,
    night: String,
}

pub(super) async fn get(State(s): State<App>, h: HeaderMap) -> Reply {
    s.request(&h, false, |c, u| Appearance::load(c, u)?.response())
        .await
}
pub(super) async fn put(State(s): State<App>, h: HeaderMap, Json(f): Json<Change>) -> Reply {
    s.request(&h, true, move |c, u| {
        if Appearance::load(c, u)?.revision != f.revision {
            return Err(CONFLICT);
        }
        settings::save_appearance(c, u, &f.mode, &f.theme, &f.night)?;
        sessions::record(c, &u.login)?;
        Appearance::load(c, u)?.response()
    })
    .await
}

#[derive(Deserialize)]
pub(super) struct Refresh {
    csrf: String,
    revision: String,
}
pub(super) async fn refresh(
    State(s): State<App>,
    h: HeaderMap,
    Form(f): Form<Refresh>,
) -> Api<Response> {
    let raw = validate(&s, &h, &f.csrf)?;
    request(&s,raw,false,move|c,u,_|{
        let look=Appearance::load(c,u)?;
        if f.revision==look.revision {return Ok("same".into_response())}
        Ok(Html(html! {
            div #appearance-sync data-appearance-revision=(look.revision) data-theme-id=(look.theme) data-night=(look.night) data-mode=(look.mode) data-palettes=(look.palettes) {
                (settings::picker(&look))
                (settings::select("mode",&look.mode))
                (settings::themes(c,&look.theme,true,"theme")?)
                (settings::themes(c,&look.night,true,"night")?)
            }
        }.into_string()).into_response())
    }).await
}

// Defer the head until the web middleware can pair it with the response CSP.
// Ordinary pages carry the same palette snapshot as #view. Standalone forms
// and error pages don't have a shell and need their own authenticated lookup.
#[derive(Clone)]
struct Page {
    title: String,
    body: Markup,
    enhance: bool,
    appearance: Option<Appearance>,
}
pub(super) fn document(title: &str, body: Markup, enhance: bool) -> Response {
    axum::Extension(Page {
        title: title.into(),
        body,
        enhance,
        appearance: None,
    })
    .into_response()
}
pub(super) fn shell(title: &str, body: Markup, appearance: Appearance) -> Response {
    axum::Extension(Page {
        title: title.into(),
        body,
        enhance: true,
        appearance: Some(appearance),
    })
    .into_response()
}

pub(super) async fn finish(
    s: &App,
    res: &mut Response,
    raw: Option<String>,
    day: Option<&'static str>,
) -> String {
    let Some(mut page) = res.extensions_mut().remove::<Page>() else {
        return String::new();
    };
    if page.appearance.is_none()
        && let Some(raw) = raw
    {
        page.appearance = request(s, raw, false, |c, u, _| Appearance::load(c, u))
            .await
            .ok();
    }
    if day.is_some() && page.appearance.as_ref().is_some_and(|p| p.mode != "day") {
        clear_hint(res)
    }
    let (mode, css) = page.appearance.map(|p| p.initial(day)).unwrap_or_default();
    let nonce = if css.is_empty() {
        String::new()
    } else {
        id().replace('-', "")
    };
    let body = markup(&page.title, page.body, page.enhance, mode, &css, &nonce);
    res.headers_mut().remove(header::CONTENT_LENGTH);
    res.headers_mut().insert(
        header::CONTENT_TYPE,
        header::HeaderValue::from_static("text/html; charset=utf-8"),
    );
    *res.body_mut() = axum::body::Body::from(body);
    if css.is_empty() {
        String::new()
    } else {
        format!(" 'nonce-{nonce}'")
    }
}
pub(super) fn markup(
    title: &str,
    body: Markup,
    enhance: bool,
    mode: &str,
    css: &str,
    nonce: &str,
) -> String {
    html!{(DOCTYPE) html lang="en" data-theme=[(!mode.is_empty()).then_some(mode)]{head{
        meta charset="utf-8"; meta name="viewport" content="width=device-width, initial-scale=1, viewport-fit=cover";
        meta name="robots" content="noindex,nofollow";
        title{(title)" · Pagehound"}
        link rel="icon" href="/favicon.ico";link rel="apple-touch-icon" href="/pagehound.png";
        link rel="stylesheet" href="/library.css";
        @if !css.is_empty(){style #initial-colors nonce=(nonce){(css)}}
        @if enhance && cfg!(feature="web-ui"){script type="module" src="/player.js"{}}
    }body{(body)}}}.into_string()
}

#[test]
fn first_paint_uses_only_selected_color_literals() {
    let mut p = Appearance {
        mode: "system".into(),
        theme: "paper".into(),
        night: "ink".into(),
        palettes: serde_json::json!({"ink":["#fefefe #111111 #131313","#131315 #ffffff #aaccff"],"bad":["</style> #123456 #ffffff",""]}),
        ..Default::default()
    };
    let (mode, css) = p.initial(Some("light"));
    assert_eq!(mode, "system");
    assert!(css.starts_with("@media(prefers-color-scheme:dark)"));
    assert!(css.contains("--custom-bg:#131315"));
    assert!(!css.contains("#fefefe"));
    p.mode = "day".into();
    assert_eq!(p.initial(None).0, "system");
    assert!(p.initial(Some("light")).1.is_empty());
    assert!(p.initial(Some("dark")).1.starts_with(":root"));
    p.mode = "light".into();
    p.theme = "bad".into();
    assert!(p.initial(None).1.is_empty());
    p.mode = "contrast".into();
    p.theme = "ink".into();
    assert_eq!(p.initial(None), ("contrast", String::new()));
    let mut h = HeaderMap::new();
    h.append(header::COOKIE, "__Host-pagehound-day=dark".parse().unwrap());
    assert_eq!(hint(&h), Some("dark"));
    h.append(
        header::COOKIE,
        "__Host-pagehound-day=light".parse().unwrap(),
    );
    assert_eq!(hint(&h), None);
}
