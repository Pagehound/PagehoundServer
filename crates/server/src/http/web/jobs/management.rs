//! Native controls use the same jobs, grants and transitions as the browser.
use super::*;

pub(in crate::http::web) async fn native(s: App, h: HeaderMap, f: manage::Command) -> Reply {
    manage::request(&s, &h, !f.action.is_empty(), move |c, u| {
        match (f.area.as_str(), f.action.as_str()) {
            ("convert", "" | "start") => conversion(c, u, &f),
            ("convert", "discard") => control(c, u, &f),
            ("activity", "") => list(c, u),
            ("activity", "retry-waveforms") => {
                f.only(&["item"])?;
                // One book, or every failed recording when there is no item.
                let item = f.get("item");
                if !item.is_empty() {
                    book(c, &u.id, item)?;
                }
                native::waveforms::retry(c, u, item)?;
                Ok(manage::changed(if item.is_empty() {
                    "Those books are next in line."
                } else {
                    "That book is next in line."
                }))
            }
            ("activity", "pause" | "resume" | "cancel" | "discard") => control(c, u, &f),
            _ => Err(BAD),
        }
    })
    .await
}

pub(in crate::http::web) async fn native_artifact(
    State(s): State<App>,
    h: HeaderMap,
    method: Method,
    Path(key): Path<String>,
) -> Api<Response> {
    let path = s.store.0.join("outputs");
    let (b, login, job) = manage::request(&s, &h, false, move |c, u| {
        if !u.download || !rights(c, u)?.convert {
            return Err(FORBIDDEN);
        }
        let (b, _) = open_artifact(c, u, &path, key.clone(), false)?;
        Ok((b, u.login.clone(), key))
    })
    .await?;
    stream::native_output(s, h, method, b, login, job).await
}

fn conversion(c: &Connection, u: &User, f: &manage::Command) -> Reply {
    if !u.download || !rights(c, u)?.convert {
        return Err(FORBIDDEN);
    }
    let b = book(c, &u.id, &f.id)?;
    if b.kind != "audio" {
        return Err(BAD);
    }
    let count = media::chapters(&b).len();
    let (format, kbps, days) = activity::defaults(c, count, "")?;
    // Starting a new job invalidates the form even after that job finishes.
    let latest: Option<String> = c
        .query_row(
            "SELECT id FROM current_work WHERE item=? AND kind!='align' ORDER BY rowid DESC LIMIT 1",
            [&b.id],
            |r| r.get(0),
        )
        .optional()?;
    let revision = digest(
        &json!([
            b.id,
            audience(c, &b)?,
            crate::catalog::recording(&b.tracks),
            b.title,
            b.author,
            count,
            format,
            kbps,
            days,
            latest
        ])
        .to_string(),
    );
    if f.action == "start" {
        f.only(&["format", "bitrate", "channels"])?;
        f.check(&revision)?;
        let kind = f.get("format");
        if !matches!(kind, "m4b" | "opus" | "mp3") {
            return Err(BAD);
        }
        let choice = |name: &str| {
            let raw = f.get(name);
            raw.parse::<i64>()
                .ok()
                .filter(|n| n.to_string() == raw)
                .ok_or(BAD)
        };
        apply(
            c,
            u,
            CommandForm {
                op: "start".into(),
                audience: audience(c, &b)?,
                item: b.id,
                kind: kind.into(),
                bitrate: f.get("bitrate").to_owned(),
                channels: choice("channels")?,
                ..Default::default()
            },
        )?;
        return Ok(manage::changed(
            "Conversion queued. Check Activity for progress.",
        ));
    }

    let mut formats = vec![json!({"value":"m4b","label":"M4B audiobook"})];
    let note = if count > 1 {
        formats.push(json!({"value":"mp3","label":"MP3 chapters (ZIP)"}));
        formats.push(json!({"value":"opus","label":"Opus chapters (ZIP)"}));
        let unit = if days == "1" { "day" } else { "days" };
        format!("Download chapter ZIP files within {days} {unit}.")
    } else {
        "Chapter exports need at least two chapters.".to_owned()
    };
    let rates: Vec<_> = BITRATES
        .iter()
        .map(|(v, label)| json!({"value":v,"label":label}))
        .collect();
    let fields = json!([
        {"key":"format","kind":"choice","label":"Format","value":format,"choices":formats},
        {"key":"bitrate","kind":"choice","label":"Bitrate","value":kbps,"choices":rates},
        {"key":"channels","kind":"choice","label":"Channels","value":"2","choices":[
            {"value":"2","label":"Stereo"},{"value":"1","label":"Mono"}]}
    ]);
    let chapters = if count == 1 { "chapter" } else { "chapters" };
    let mut sections = vec![json!({
        "title":b.title.chars().take(240).collect::<String>(),
        "detail":format!("{count} {chapters} · {}. {note}",view::length(b.duration())),
        "actions":[{"id":"start","label":"Convert audio","fields":fields,
            "confirmation":"Create an audio copy? The original, listening progress and bookmarks will stay in place."}]
    })];
    // Activity shows only the latest 80 jobs across all books. Retained
    // editions remain downloadable from this book regardless of their age.
    let mut st = c.prepare(
        "SELECT id,item,ebook,kind,bitrate,channels,state,updated,claim,expires FROM current_work WHERE item=? AND state='ready'
         AND kind IN ('m4b','mp3','opus') AND ebook IS NULL AND (expires IS NULL OR expires>?)
         ORDER BY updated DESC,rowid DESC",
    )?;
    let mut rows = st.query(params![b.id, now()])?;
    while let Some(r) = rows.next()? {
        let kind = r.get::<_, String>("kind")?;
        sections.push(json!({
            "title":audio_label(r,&kind)?, "output":r.get::<_,String>("id")?,
            "format":kind, "actions":[discard_action(r)?]
        }));
    }
    Ok(Json(
        json!({"title":"Convert audio","revision":revision,"changed":false,"sections":sections}),
    ))
}

fn audio_label(r: &rusqlite::Row<'_>, kind: &str) -> Api<String> {
    let kbps = r.get::<_, i64>("bitrate")?;
    let channels = if r.get::<_, i64>("channels")? == 1 {
        "Mono"
    } else {
        "Stereo"
    };
    Ok(format!(
        "{} · {} · {channels}",
        kind.to_uppercase(),
        rate_label(kbps)
    ))
}

// Keep controls valid while a worker reports progress. A new worker claim,
// pause, retry, cancellation or replacement invalidates the previous form.
fn job_revision(r: &rusqlite::Row<'_>) -> Api<String> {
    let state = r.get::<_, String>("state")?;
    let audiences = if r.get::<_, String>("kind")? == "align" {
        Some([
            r.get::<_, i64>("audio_revision")?,
            r.get::<_, i64>("ebook_revision")?,
        ])
    } else {
        None
    };
    let stamp = if state == "running" {
        0
    } else {
        r.get::<_, i64>("updated")?
    };
    Ok(digest(
        &json!([
            r.get::<_, String>("id")?,
            r.get::<_, String>("item")?,
            r.get::<_, String>("kind")?,
            r.get::<_, Option<String>>("ebook")?,
            state,
            audiences,
            stamp,
            r.get::<_, String>("claim")?,
            r.get::<_, Option<i64>>("expires")?
        ])
        .to_string(),
    ))
}

fn discard_action(r: &rusqlite::Row<'_>) -> Api<Value> {
    Ok(json!({
        "id":"discard","label":"Remove copy","destructive":true,
        "confirmation":"Remove this copy for everyone? The original will stay in place.",
        "values":{"job":r.get::<_,String>("id")?,"revision":job_revision(r)?}
    }))
}

fn list(c: &Connection, u: &User) -> Reply {
    let access = rights(c, u)?;
    let convert = access.convert && u.download;
    let mut st = activity::visible_jobs(c)?;
    let mut rows = st.query(params![u.id, "", convert])?;
    let waves = native::waveforms::status(c, u)?;
    let mut listed = vec![];
    let mut sections = vec![];
    while let Some(r) = rows.next()? {
        let key = r.get::<_, String>("id")?;
        let item = r.get::<_, String>("item")?;
        let kind = r.get::<_, String>("kind")?;
        let analysis = kind == "align";
        let can_manage = if analysis { access.analyze } else { convert };
        let state = r.get::<_, String>("state")?;
        let expires = r.get::<_, Option<i64>>("expires")?;
        let at = now();
        let expired = expires.is_some_and(|v| v <= at);
        let state = if state == "ready" && expired {
            "expired"
        } else {
            &state
        };
        let name = if analysis {
            "Read Along analysis".to_string()
        } else {
            audio_label(r, &kind)?
        };
        let mut detail = format!("{name} · {}", activity::label(state, &kind));
        if matches!(state, "queued" | "running" | "paused" | "failed") {
            let percent = r.get::<_, i64>("progress")?.clamp(0, 100);
            detail += &format!(" · {percent}%");
        }
        let issue = analysis_issue(state, &r.get::<_, String>("note")?).1;
        if !issue.is_empty() {
            detail += &format!("\n{issue}");
        }
        if state == "mismatch" {
            detail += "\nToo few passages matched. Both saved places are unchanged."
        }
        let ready = state == "ready" && matches!(kind.as_str(), "m4b" | "mp3" | "opus") && convert;
        if ready && let Some(until) = expires {
            detail += &format!(
                " · Expires in {}",
                view::length((until - at) as f64 / 1000.)
            );
        }
        if !listed.contains(&item) {
            if let Some(state) = waves.states.get(&item) {
                detail += &format!("\nWaveform · {}", state.label());
            }
            listed.push(item.clone());
        }
        let mut actions = vec![];
        if can_manage || (analysis && r.get::<_, String>("owner")? == u.id) {
            let values = json!({"job":key,"revision":job_revision(r)?});
            let mut action = |id: &str, label: &str, message: &str| {
                actions.push(
                    json!({"id":id,"label":label,"values":values,"confirmation":message,
                    "destructive":matches!(id,"cancel"|"discard")}),
                );
            };
            match state {
                _ if !can_manage => {}
                "queued" | "running" => action(
                    "pause",
                    "Pause",
                    if analysis {
                        "Pause this analysis?"
                    } else {
                        "Pause this conversion for everyone?"
                    },
                ),
                "paused" => action(
                    "resume",
                    "Resume",
                    if analysis {
                        "Resume this analysis?"
                    } else {
                        "Restart the conversion from the beginning?"
                    },
                ),
                "requested" => action("resume", "Approve", "Approve and queue this analysis?"),
                "failed" => action("resume", "Retry", "Try this job again?"),

                _ => {}
            }
            if cancelable(state) {
                action(
                    "cancel",
                    if !analysis {
                        "Cancel conversion"
                    } else if state == "requested" {
                        "Cancel request"
                    } else {
                        "Cancel analysis"
                    },
                    if !analysis {
                        "Stop this conversion for everyone?"
                    } else if state == "requested" {
                        "Cancel this request?"
                    } else {
                        "Cancel this analysis?"
                    },
                );
            }
        }
        if ready {
            actions.push(discard_action(r)?);
        }
        let mut section = json!({"title":r.get::<_,String>("title")?,"item":item,"detail":detail,"actions":actions});
        if ready {
            section["output"] = json!(key);
            section["format"] = json!(kind);
        }
        sections.push(section);
    }
    // Name a book here only if none of the sections above already does.
    if waves.total > 0 {
        let mut detail = format!("{} of {} ready", waves.ready, waves.total);
        if let Some(left) = waves.left {
            detail += &format!(" · {} left", activity::time_left(left));
        }
        if waves.resting {
            detail += "\nWaiting for the analysis hours";
        }
        if let Some((id, title)) = &waves.current
            && !listed.contains(id)
        {
            detail += &format!("\nDrawing now · {title}");
        }
        for (_, title) in waves
            .failed
            .iter()
            .filter(|(id, _)| !listed.contains(id))
            .take(20)
        {
            detail += &format!("\nNeeds attention · {title}");
        }
        if waves.failed.len() > 20 {
            detail += &format!("\n{} books need attention", waves.failed.len());
        }
        let mut actions = vec![];
        if access.analyze && !waves.failed.is_empty() {
            let label = if waves.failed.len() == 1 {
                "Try again"
            } else {
                "Try all again"
            };
            actions.push(json!({"id":"retry-waveforms","label":label,"values":{}}));
        }
        sections.insert(
            0,
            json!({"title":"Audiobook waveforms","detail":detail,"actions":actions}),
        );
    }
    if sections.is_empty() {
        sections.push(json!({"title":"No jobs yet","actions":[]}));
    }
    Ok(Json(
        json!({"title":"Activity","changed":false,"sections":sections}),
    ))
}

fn control(c: &Connection, u: &User, f: &manage::Command) -> Reply {
    f.only(&["job", "revision"])?;
    let key = f.get("job");
    if key.is_empty() {
        return Err(BAD);
    }
    let access = rights(c, u)?;
    let mut st = activity::visible_jobs(c)?;
    let convert = access.convert && u.download;
    let mut rows = st.query(params![u.id, key, convert])?;
    let r = rows.next()?.ok_or(MISSING)?;
    let item = r.get::<_, String>("item")?;
    let analysis = r.get::<_, String>("kind")? == "align";
    if f.area == "convert" && (analysis || f.id != item) {
        return Err(CONFLICT);
    }
    // M4B jobs can still be listed for listeners without conversion access.
    if !analysis && !convert {
        return Err(FORBIDDEN);
    }
    if f.get("revision") != job_revision(r)? {
        return Err(CONFLICT);
    }
    if analysis {
        // A previous failed run must not supersede a newer analysis of the pair.
        let latest:String=c.query_row(
            "SELECT id FROM reader_analysis WHERE user=? AND item=? AND ebook=? ORDER BY updated DESC,rowid DESC LIMIT 1",
            params![u.id,item,r.get::<_,String>("ebook")?], |r|r.get(0)
        )?;
        if key != latest {
            return Err(CONFLICT);
        }
    } else if f.action == "discard"
        && r.get::<_, Option<i64>>("expires")?
            .is_some_and(|v| v <= now())
    {
        return Err(CONFLICT);
    }
    apply(
        c,
        u,
        CommandForm {
            op: f.action.clone(),
            item,
            key: key.into(),
            ..Default::default()
        },
    )?;
    Ok(manage::changed(match f.action.as_str() {
        "pause" => "Job paused.",
        "resume" => "Job queued.",
        "cancel" => "Job canceled.",
        _ => "Copy removed.",
    }))
}
