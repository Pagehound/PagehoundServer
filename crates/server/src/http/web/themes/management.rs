use super::*;

pub(in crate::http::web) fn permit_native(c: &Connection, u: &User) -> Api<()> {
    if settings::install(c, u)? {
        Ok(())
    } else {
        Err(FORBIDDEN)
    }
}

fn theme_list(c: &Connection, u: &User) -> Reply {
    permit_native(c, u)?;
    let mut sections = vec![json!({"title":"Open VSX","actions":[
        {"id":"search","label":"Search","fields":[
          {"key":"q","label":"Theme","kind":"text","required":true}
        ]}
    ]})];
    let (default, palettes) = available(c)?;
    for (id, name, _, _) in palettes.into_iter().skip(2) {
        let mut actions = vec![];
        if admin(u) && id != default {
            actions.push(json!({
                "id":"remove","label":"Remove theme","destructive":true,
                "confirmation":format!("Remove {name} for everyone? Readers using it will switch to the server default."),
                "values":{"id":id}
            }));
        }
        sections.push(json!({"title":name,"actions":actions}));
    }
    let revision = if admin(u) {
        settings::admin_revision(c, u)?
    } else {
        String::new()
    };
    Ok(Json(
        json!({"title":"Themes","revision":revision,"changed":false,"sections":sections}),
    ))
}
fn candidates(entries: Value) -> Reply {
    let extensions = entries["extensions"]
        .as_array()
        .ok_or(Error(Code::BAD_GATEWAY))?;
    let actions = extensions.iter().take(20).filter_map(|v| {
        let ns = v["namespace"].as_str()?;
        let name = v["name"].as_str()?;
        let version = v["version"].as_str()?;
        if ![ns, name, version].into_iter().all(part) {
            return None;
        }
        let display = metadata::native_text(v["displayName"].as_str().unwrap_or_default(), 160);
        let label = if display.is_empty() { name } else { &display };
        Some(json!({
            "id":"preview","label":format!("Preview {label}"),"detail":format!("{ns} · {version}"),
            "values":{"ns":ns,"name":name,"version":version}
        }))
    }).collect::<Vec<_>>();
    let title = if actions.is_empty() {
        "No themes found"
    } else {
        "Search results"
    };
    Ok(Json(
        json!({"title":"Open VSX","changed":false,"sections":[{"title":title,"actions":actions}]}),
    ))
}
async fn colors(s: App, h: HeaderMap, p: Palette) -> Reply {
    manage::request(&s, &h, true, move |c, u| {
        let nonce = stage(c, u, &p)?;
        let [light, dark] = variants::pair(&p.light, &p.dark);
        let colors = light.split_whitespace().chain(dark.split_whitespace()).collect::<Vec<_>>();
        let note = if p.light.is_empty() {
            " · Light style generated"
        } else if p.dark.is_empty() {
            " · Dark style generated"
        } else {
            ""
        };
        Ok(Json(json!({"title":"Preview theme","changed":false,"revision":nonce,"sections":[{
            "title":metadata::native_text(&p.name,160),"detail":format!("{}{note}",p.source),"actions":[{
                "id":"install","label":"Install theme","colors":colors,
                "confirmation":"Make this theme available to everyone? Each reader keeps their current choice.",
                "values":{"nonce":nonce}
            }]
        }]})))
    }).await
}
pub(in crate::http::web) async fn native_upload(
    s: App,
    h: HeaderMap,
    file: manage::Upload,
) -> Reply {
    let gate = s.provider.clone().try_acquire_owned().map_err(|_| BUSY)?;
    let p = tokio::task::spawn_blocking(move || {
        let _gate = gate;
        Palette::parse(&file.data, "Local import".into())
    })
    .await
    .map_err(|_| BAD)?
    .map_err(|_| Error(Code::UNPROCESSABLE_ENTITY))?;
    colors(s, h, p).await
}

pub(in crate::http::web) async fn native(s: App, h: HeaderMap, f: manage::Command) -> Reply {
    match f.action.as_str() {
        "" => manage::request(&s, &h, false, theme_list).await,
        "remove" => {
            f.only(&["id"])?;
            manage::request(&s, &h, true, move |c, u| {
                if !admin(u) {
                    return Err(FORBIDDEN);
                }
                f.check(&settings::admin_revision(c, u)?)?;
                let key = f.get("id");
                if !c
                    .prepare("SELECT 1 FROM palettes WHERE id=?")?
                    .exists([key])?
                {
                    return Err(MISSING);
                }
                settings::remove_theme(c, u, key)?;
                Ok(manage::changed("Theme removed."))
            })
            .await
        }
        "install" => {
            f.only(&["nonce"])?;
            f.check(f.get("nonce"))?;
            manage::request(&s, &h, true, move |c, u| {
                match install(c, u, f.get("nonce"))? {
                    "ok" => Ok(manage::changed("Theme installed.")),
                    "expired" => Err(Error(Code::GONE)),
                    _ => Err(CONFLICT),
                }
            })
            .await
        }
        "search" | "preview" => {
            manage::request(&s, &h, false, permit_native).await?;
            let gate = s.provider.clone().try_acquire_owned().map_err(|_| BUSY)?;
            if f.action == "search" {
                f.only(&["q"])?;
                if f.get("q").trim().is_empty() || f.get("q").len() > 240 {
                    return Err(BAD);
                }
                let entries = tokio::task::spawn_blocking(move || {
                    let _gate = gate;
                    results(f.get("q"))
                })
                .await
                .map_err(|_| BUSY)?
                .map_err(|_| Error(Code::BAD_GATEWAY))?;
                manage::request(&s, &h, false, permit_native).await?;
                candidates(entries)
            } else {
                let keys = ["ns", "name", "version"];
                f.only(&keys)?;
                if !keys.iter().all(|k| part(f.get(k))) {
                    return Err(BAD);
                }
                let p = tokio::task::spawn_blocking(move || {
                    let _gate = gate;
                    remote(f.get("ns"), f.get("name"), f.get("version"))
                })
                .await
                .map_err(|_| BUSY)?
                .map_err(|_| Error(Code::BAD_GATEWAY))?;
                colors(s, h, p).await
            }
        }
        _ => Err(BAD),
    }
}
