//! Import only validated color tokens. Never extract files, execute scripts,
//! load theme-supplied CSS, or follow links from an extension manifest.
use super::*;
use anyhow::{Context, Result, ensure};
use axum::extract::Multipart;
use std::collections::HashMap;
use std::io::{Cursor, Read};
mod management;
pub(super) use management::{native, native_upload, permit_native};

const MAX: u64 = 8 * 1024 * 1024;
#[derive(Default)]
struct Palette {
    name: String,
    source: String,
    light: String,
    dark: String,
}

pub(super) fn rgb(s: &str) -> Option<(String, f64)> {
    let hex = s.strip_prefix('#')?;
    let hex = match hex.len() {
        3 => hex.chars().flat_map(|c| [c, c]).collect::<String>(),
        6 => hex.to_string(),
        8 if hex.ends_with("ff") || hex.ends_with("FF") => hex.get(..6)?.into(),
        _ => return None,
    };
    if !hex.bytes().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let channel = |i| {
        let x = u8::from_str_radix(&hex[i..i + 2], 16).unwrap() as f64 / 255.;
        if x < 0.04045 {
            x / 12.92
        } else {
            ((x + 0.055) / 1.055).powf(2.4)
        }
    };
    Some((
        format!("#{hex}"),
        channel(0) * 0.2126 + channel(2) * 0.7152 + channel(4) * 0.0722,
    ))
}
impl Palette {
    fn include(&mut self, v: &Value) -> Result<()> {
        let c = &v["colors"];
        let (bg, b) =
            rgb(c["editor.background"].as_str().unwrap_or("")).context("No background")?;
        let choose = |keys: &[&str]| {
            keys.iter()
                .filter_map(|k| rgb(c[*k].as_str()?))
                .find(|(_, x)| (x.max(b) + 0.05) / (x.min(b) + 0.05) >= 4.5)
                .map(|v| v.0)
        };
        let fg = choose(&["editor.foreground", "foreground"]).context("Low contrast")?;
        let accent = choose(&[
            "textLink.foreground",
            "focusBorder",
            "button.background",
            "activityBarBadge.background",
        ])
        .unwrap_or_else(|| fg.clone());
        let slot = if b < 0.18 {
            &mut self.dark
        } else {
            &mut self.light
        };
        if slot.is_empty() {
            *slot = format!("{bg} {fg} {accent}")
        }
        Ok(())
    }
    fn parse(bytes: &[u8], source: String) -> Result<Self> {
        ensure!(bytes.len() <= MAX as usize, "Too large");
        let mut p = Self {
            source,
            ..Default::default()
        };
        let json = |buf: &[u8]| -> Result<Value> {
            ensure!(buf.len() <= 1024 * 1024, "Too large");
            Ok(jsonc_parser::parse_to_serde_value(
                std::str::from_utf8(buf)?,
                &Default::default(),
            )?)
        };
        if bytes.starts_with(b"PK") {
            let mut zip = zip::ZipArchive::new(Cursor::new(bytes))?;
            ensure!(zip.len() < 4000, "Too many entries");
            let mut read = |name: &str| -> Result<Value> {
                ensure!(
                    !name.contains("..") && !name.contains('\\') && name.starts_with("extension/"),
                    "Invalid path"
                );
                let entry = zip.by_name(name)?;
                ensure!(
                    entry.is_file() && entry.size() <= 1024 * 1024,
                    "Oversize entry"
                );
                let mut buf = vec![];
                entry.take(1024 * 1024 + 1).read_to_end(&mut buf)?;
                json(&buf)
            };
            let manifest = read("extension/package.json")?;
            p.name = manifest["displayName"]
                .as_str()
                .or_else(|| manifest["name"].as_str())
                .unwrap_or("Theme")
                .into();
            for item in manifest["contributes"]["themes"]
                .as_array()
                .context("No themes")?
                .iter()
                .take(12)
            {
                if let Some(path) = item["path"].as_str()
                    && let Ok(colors) =
                        read(&format!("extension/{}", path.trim_start_matches("./")))
                {
                    let _ = p.include(&colors);
                }
            }
        } else {
            let colors = json(bytes)?;
            p.name = colors["name"].as_str().unwrap_or("Imported colors").into();
            p.include(&colors)?;
        }
        ensure!(
            p.name.len() <= 160 && (!p.light.is_empty() || !p.dark.is_empty()),
            "No legible theme"
        );
        Ok(p)
    }
}
fn part(s: &str) -> bool {
    !s.is_empty()
        && s.len() < 120
        && s.bytes()
            .all(|v| v.is_ascii_alphanumeric() || b"._-+".contains(&v))
        && !s.contains("..")
        && s != "."
}
fn remote(ns: &str, name: &str, version: &str) -> Result<Palette> {
    ensure!([ns, name, version].into_iter().all(part), "Invalid name");
    let base = format!("https://open-vsx.org/api/{ns}/{name}/{version}");
    let data: Value = serde_json::from_slice(&metadata::fetch(&base, 1048576, 0)?)?;
    let license = data["license"].as_str().unwrap_or("");
    ensure!(
        matches!(
            license,
            "MIT"
                | "Apache-2.0"
                | "BSD-2-Clause"
                | "BSD-3-Clause"
                | "ISC"
                | "CC0-1.0"
                | "Unlicense"
                | "MPL-2.0"
        ),
        "Unsupported license"
    );
    let asset = |k: &str, ext: &str, limit| -> Result<Vec<u8>> {
        let url = data["files"][k].as_str().context("Missing file")?;
        let file = url
            .strip_prefix(&format!("{base}/file/"))
            .context("Unexpected path")?;
        ensure!(part(file) && file.ends_with(ext), "Bad file");
        metadata::fetch(url, limit, 2)
    };
    let sha = asset("sha256", ".sha256", 512)?;
    let archive = asset("download", ".vsix", MAX)?;
    ensure!(
        std::str::from_utf8(&sha)?.split_whitespace().next()
            == Some(&format!("{:x}", Sha256::digest(&archive))),
        "Checksum mismatch"
    );
    Palette::parse(
        &archive,
        format!("Open VSX · {ns}/{name} {version} · {license}"),
    )
}
pub(super) type Choice = (String, String, String, String);
pub(super) fn available(c: &Connection) -> Api<(String, Vec<Choice>)> {
    let mut st =
        c.prepare("SELECT id,name,light,dark FROM palettes ORDER BY name COLLATE NOCASE,id")?;
    let mut themes = vec![
        (
            "".to_string(),
            "Server default".to_string(),
            String::new(),
            String::new(),
        ),
        (
            "paper".into(),
            "Paper & Ink".into(),
            "#fcfbf8 #272722 #23594a".into(),
            "#211f1c #f6f2e9 #a8d9c4".into(),
        ),
    ];
    for row in st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))? {
        themes.push(row?)
    }
    let default = setting(c, "theme", "paper")?;
    let index = themes
        .iter()
        .position(|(id, _, _, _)| !id.is_empty() && id == &default)
        .unwrap_or(1);
    let (_, name, l, d) = themes[index].clone();
    themes[0] = ("".into(), format!("Server default · {name}"), l, d);
    Ok((themes[index].0.clone(), themes))
}
pub(super) fn page(c: &Connection, u: &User, key: &str, q: &Options) -> Api<Markup> {
    if !settings::install(c, u)? {
        return Err(FORBIDDEN);
    }
    let preview=c.query_row("SELECT nonce,name,source,light,dark FROM theme_preview WHERE user=? AND nonce=? AND expires>?",params![u.id,q.job,now()],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?,r.get::<_,String>(3)?,r.get::<_,String>(4)?))).optional()?;
    Ok(html! {section.panel{
        @if admin(u){a.back href="/admin?view=themes"{"Themes"}}
        @else{a.back href="/server-tools"{"Server tools"}}
        @if let Some((nonce,name,source,l,d))=preview{
            h1{(name)}p{(source)}
            @let [light,dark]=variants::pair(&l,&d);
            div.fields{@for (mode,palette,generated) in [("Light",light,l.is_empty()),("Dark",dark,d.is_empty())]{
                div.preview data-variant=(mode) data-sample=(palette){h2{(mode)}p{"A quiet evening by the sea."}
                    strong{"Continue reading"}
                    @if generated{small{"Generated from the other style"}}
                }
                div.native-sample{
                    h2{(mode)}
                    @if generated{small{"Generated from the other style"}}
                    svg viewBox="0 0 300 76" role="img" aria-label="Background, text and link colors"{
                        @for (i,(color,_)) in palette.split_whitespace().filter_map(rgb).enumerate(){
                            rect x=(100*i) y="0" width="100" height="76" fill=(color){}
                        }
                    }
                }
            }}
            @if l.is_empty() || d.is_empty(){p{"You can pair this with another installed theme in the Theme picker."}}
            p{"This adds the theme for everyone. Each reader keeps their current choice."}
            form.row method="post" action="/web/install"{(field("csrf",key))(field("nonce",&nonce))button.primary{"Install theme"}a href="/themes"{"Cancel"}}
        }@else{
            h1{"Install a theme"}p{"Search Open VSX for color themes. Only colors are imported."}
            @if q.notice=="error"{p.error role="alert"{"Couldn’t import this theme. Check the license, size and text contrast, or try another."}}
            @if q.notice=="duplicate"{p.error{"That name is already installed."}}
            form.row method="post" action="/web/themes"{(field("csrf",key))label.grow{"Open VSX" input type="search" name="q" required maxlength="80" placeholder="Try Nord";}button.primary{"Search"}}
            details{summary{"Import a theme file"}
                form method="post" action="/web/import" enctype="multipart/form-data"{
                    (field("csrf",key))
                    label{"VSIX or JSON color theme · up to 8 MB" input type="file" name="package" required accept=".vsix,.json,.jsonc";}
                    label.line{input type="checkbox" name="licensed" required;"I have permission to use and share these colors."}
                    button{"Preview colors"}
                }
            }
        }
    }})
}
async fn permit(s: &App, h: &HeaderMap, csrf: &str) -> Api<String> {
    let raw = validate(s, h, csrf)?;
    request(s, raw.clone(), false, |c, u, _| {
        if settings::install(c, u)? {
            Ok(())
        } else {
            Err(FORBIDDEN)
        }
    })
    .await?;
    Ok(raw)
}
fn stage(c: &Connection, u: &User, p: &Palette) -> Api<String> {
    permit_native(c, u)?;
    let nonce = id();
    c.execute(
        "INSERT OR REPLACE INTO theme_preview VALUES(?,?,?,?,?,?,?)",
        params![
            u.id,
            nonce,
            p.name,
            p.source,
            p.light,
            p.dark,
            now() + 900000
        ],
    )?;
    Ok(nonce)
}

fn results(q: &str) -> Result<Value> {
    let query = enc(q);
    Ok(serde_json::from_slice(&metadata::fetch(
        &format!("https://open-vsx.org/api/-/search?category=Themes&size=20&query={query}"),
        2097152,
        0,
    )?)?)
}

async fn preview(s: &App, raw: String, result: Result<Palette>) -> Api<Response> {
    let Ok(p) = result else {
        return Ok(Redirect::to("/themes?notice=error").into_response());
    };
    let nonce = request(s, raw, true, move |c, u, _| stage(c, u, &p)).await?;
    Ok(Redirect::to(&format!("/themes?job={nonce}")).into_response())
}
pub(super) async fn search(
    State(s): State<App>,
    h: HeaderMap,
    Form(f): Form<HashMap<String, String>>,
) -> Api<Response> {
    let raw = permit(&s, &h, f.get("csrf").ok_or(BAD)?).await?;
    let gate = s.provider.clone().try_acquire_owned().map_err(|_| BUSY)?;
    if let Some(q) = f.get("q") {
        if q.len() > 240 {
            return Err(BAD);
        }
        let query = q.clone();
        let entries = tokio::task::spawn_blocking(move || {
            let _gate = gate;
            results(&query)
        })
        .await
        .map_err(|_| BUSY)?;
        let Ok(entries) = entries else {
            return Ok(Redirect::to("/themes?notice=error").into_response());
        };
        let key = csrf(&raw);
        let body = html! {section.panel{
            a.back href="/themes"{"New search"}h1{"Themes for “"(q)"”"}
            @if entries["extensions"].as_array().is_none_or(Vec::is_empty){p{"No themes found."}}
            @for v in entries["extensions"].as_array().into_iter().flatten(){
                @let get=|k:&str|v[k].as_str().unwrap_or_default();
                form.line method="post" action="/web/themes"{
                    (field("csrf",&key))(field("ns",get("namespace")))(field("name",get("name")))(field("version",get("version")))
                    span.grow{strong{(get("displayName"))}small{(get("namespace"))" · "(get("version"))}}
                    button{"Preview"}
                }
            }
        }};
        return request(&s, raw, false, move |c, u, key| {
            view::shell(c, u, key, "/themes", &Options::default(), "Open VSX", body)
        })
        .await;
    }
    let result = tokio::task::spawn_blocking(move || {
        let _gate = gate;
        remote(
            f.get("ns").context("Publisher")?,
            f.get("name").context("Theme")?,
            f.get("version").context("Version")?,
        )
    })
    .await
    .map_err(|_| BUSY)?;
    preview(&s, raw, result).await
}
pub(super) async fn upload(
    State(s): State<App>,
    h: HeaderMap,
    mut form: Multipart,
) -> Api<Response> {
    let first = form.next_field().await.map_err(|_| BAD)?.ok_or(BAD)?;
    if first.name() != Some("csrf") {
        return Err(BAD);
    }
    let raw = permit(&s, &h, &first.text().await.map_err(|_| BAD)?).await?;
    let gate = s.provider.clone().try_acquire_owned().map_err(|_| BUSY)?;
    let file = form
        .next_field()
        .await
        .map_err(|_| BAD)?
        .ok_or(BAD)?
        .bytes()
        .await
        .map_err(|_| BAD)?;
    let rights = form.next_field().await.map_err(|_| BAD)?.ok_or(BAD)?;
    if rights.name() != Some("licensed") || rights.text().await.map_err(|_| BAD)? != "on" {
        return Err(BAD);
    }
    let result = tokio::task::spawn_blocking(move || {
        let _gate = gate;
        Palette::parse(&file, "Local import".into())
    })
    .await
    .map_err(|_| BAD)?;
    preview(&s, raw, result).await
}
fn install(c: &Connection, u: &User, nonce: &str) -> Api<&'static str> {
    permit_native(c, u)?;
    if c.query_row("SELECT count(*) FROM palettes", [], |r| r.get::<_, i64>(0))? >= 100 {
        return Err(CONFLICT);
    }
    if !c
        .prepare("SELECT 1 FROM theme_preview WHERE user=? AND nonce=? AND expires>?")?
        .exists(params![u.id, nonce, now()])?
    {
        return Ok("expired");
    }
    let inserted=c.execute("INSERT OR IGNORE INTO palettes SELECT nonce,name,light,dark,source FROM theme_preview WHERE user=? AND nonce=? AND expires>?",params![u.id,nonce,now()])?;
    c.execute(
        "DELETE FROM theme_preview WHERE user=? AND nonce=?",
        params![u.id, nonce],
    )?;
    Ok(if inserted == 1 { "ok" } else { "duplicate" })
}

#[derive(Deserialize)]
pub(super) struct Confirm {
    csrf: String,
    nonce: String,
}
pub(super) async fn confirm(
    State(s): State<App>,
    h: HeaderMap,
    Form(f): Form<Confirm>,
) -> Api<Response> {
    let raw = validate(&s, &h, &f.csrf)?;
    let (ok, is_admin) = request(&s, raw, true, move |c, u, _| {
        Ok((install(c, u, &f.nonce)?, admin(u)))
    })
    .await?;
    Ok(Redirect::to(if ok == "expired" {
        "/themes?notice=error"
    } else if ok == "ok" {
        if is_admin {
            "/admin?view=themes&notice=installed"
        } else {
            "/server-tools?notice=installed"
        }
    } else {
        "/themes?notice=duplicate"
    })
    .into_response())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn palettes_are_data_only_and_require_contrast() {
        let theme=br##"{"name":"Sample","colors":{"editor.background":"#212830","editor.foreground":"#ffeecc","textLink.foreground":"url(untrusted)"}}"##;
        let p = Palette::parse(theme, "Local".into()).unwrap();
        assert_eq!(p.dark, "#212830 #ffeecc #ffeecc");
        assert!(p.light.is_empty());
        assert!(rgb("#ff000000").is_none());
        assert!(
            Palette::parse(
                br##"{"colors":{"editor.background":"#111","editor.foreground":"#222"}}"##,
                String::new()
            )
            .is_err()
        );
        assert!(!part("../path"));
    }
}
