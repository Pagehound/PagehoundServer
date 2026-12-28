use super::*;

fn job(c: &Connection, e: &Book, a: &Book) -> Api<Option<String>> {
    Ok(c.query_row("SELECT id FROM work WHERE state='ready' AND kind='align' AND ebook=? AND item=? ORDER BY updated DESC,rowid DESC LIMIT 1",params![e.id,a.id],|r|r.get(0)).optional()?)
}
fn cue(c: &Connection, id: &str, at: f64) -> Api<Option<(usize, usize)>> {
    if !at.is_finite() || at < 0. {
        return Err(BAD);
    }
    Ok(c.query_row("SELECT spine,para FROM cues WHERE job=?1 AND ms BETWEEN ?2-5000 AND ?2+800 ORDER BY abs(ms-?2) LIMIT 1",params![id,(at*1000.) as i64],|r|Ok((r.get::<_,u32>(0)? as usize,r.get::<_,u32>(1)? as usize))).optional()?)
}
fn time(c: &Connection, id: &str, part: usize, para: usize) -> Api<Option<f64>> {
    Ok(c.query_row(
        "SELECT ms FROM cues WHERE job=? AND spine=? AND para=? ORDER BY ms LIMIT 1",
        params![id, part as i64, para as i64],
        |r| Ok(r.get::<_, i64>(0)? as f64 / 1000.),
    )
    .optional()?)
}
pub(super) fn summary(c: &Connection, u: &User, e: &Book, a: &Book) -> Api<Markup> {
    let Some(id) = job(c, e, a)? else {
        return Ok(html! {small{"Reading and listening have separate places."}});
    };
    let ep = place(c, u, e)?;
    let ap = place(c, u, a)?;
    Ok(html! {
        a.primary data-voice-book=(a.id) href=(format!("/along/{}",e.id)){"Read along"}
        details{summary{"Your place"}
            a.line href=(format!("/read/{}",e.id)){"Reading · section "(ep.spine+1)}
            a.line href=(format!("/listen/{}?at={}",a.id,ap.seconds)){"Listening · "(view::clock(ap.seconds))}
            @if let Some((part,para))=cue(c,&id,ap.seconds)?{a.line href=(format!("/read/{}?spine={part}&paragraph={para}",e.id)){"Read from narration"}}
            @if let Some(at)=time(c,&id,ep.spine,ep.paragraph)?{a.line href=(format!("/listen/{}?at={at}",a.id)){"Listen from the page"}}
            a.line href="/settings"{"Switching preferences"}
        }
    })
}
pub(super) fn switch(
    c: &Connection,
    u: &User,
    b: &Book,
    p: &Place,
    key: &str,
    q: &Options,
) -> Api<Markup> {
    let mate = other(c, u, b)?;
    let reading = b.kind == "epub";
    let mut target = Options::default();
    if let Some(m) = &mate {
        let (e, a) = if reading { (b, m) } else { (m, b) };
        let mut mp = place(c, u, m)?;
        if reading
            && let Some(now_playing) = q.at
            && now_playing.is_finite()
            && now_playing >= 0.
            && now_playing <= a.duration()
        {
            mp.seconds = now_playing;
            mp.updated = now();
            mp.finished = false;
        }
        let mode = c
            .query_row(
                "SELECT follow FROM preferences WHERE user=?",
                [&u.id],
                |r| r.get::<_, String>(0),
            )
            .optional()?
            .unwrap_or("ask".into());
        if let Some(id) = job(c, e, a)?
            && mode != "apart"
            && mp.updated > p.updated
            && !mp.finished
            && !p.finished
        {
            let choice = if reading {
                if let Some((part, para)) = cue(c, &id, mp.seconds)? {
                    target.spine = Some(part);
                    target.paragraph = Some(para);
                    Some((
                        format!("/read/{}?spine={part}&paragraph={para}", e.id),
                        format!("Read where you listened · {}", view::clock(mp.seconds)),
                        part != p.spine || para.abs_diff(p.paragraph) > 1,
                    ))
                } else {
                    None
                }
            } else if let Some(sec) = time(c, &id, mp.spine, mp.paragraph)? {
                target.at = Some(sec);
                Some((
                    format!("/listen/{}?at={sec}", a.id),
                    format!(
                        "Listen from section {} · {}",
                        mp.spine + 1,
                        view::clock(sec)
                    ),
                    (sec - p.seconds).abs() > 12.,
                ))
            } else {
                None
            };
            if let Some((url, label, different)) = choice
                && different
                && mode == "ask"
                && p.revision > 0
            {
                return Ok(html! {section.panel{
                    a.back href=(format!("/book/{}",b.id)){(b.title)}
                    h1{"Where would you like to continue?"}
                    p{"Your reading and listening places differ. You can return to either from the book."}
                    a.line href=(url){(label)" · "(age(mp.updated))}
                    a.line href=(if reading{format!("/read/{}",b.id)}else{format!("/listen/{}?at={}",b.id,p.seconds)}){(if reading{format!("Resume reading · section {}",p.spine+1)}else{format!("Resume listening · {}",view::clock(p.seconds))})" · "(age(p.updated))}
                    a.line href="/settings"{"Change how you switch"}
                }});
            }
        }
    }
    let _ = q;
    if reading {
        reader(c, u, b, p, key, &target)
    } else {
        player(c, u, b, p, key, &target)
    }
}
fn age(at: i64) -> String {
    let minutes = (now() - at) / 60000;
    if minutes < 1 {
        "Just now".into()
    } else if minutes < 60 {
        format!("{minutes} min ago")
    } else if minutes < 1440 {
        format!("{} hr ago", minutes / 60)
    } else {
        format!("{} days ago", minutes / 1440)
    }
}

pub(super) fn along(c: &Connection, u: &User, e: &Book, key: &str, q: &Options) -> Api<Markup> {
    if e.kind != "epub" {
        return Err(MISSING);
    }
    let a = other(c, u, e)?.ok_or(MISSING)?;
    let id = job(c, e, &a)?.ok_or(MISSING)?;
    let ep = place(c, u, e)?;
    let ap = place(c, u, &a)?;
    let mode = settings::prefs(c, u)?.2;
    let page = time(c, &id, ep.spine, ep.paragraph)?;
    if q.at.is_none()
        && q.spine.is_none()
        && mode == "ask"
        && ep.revision > 0
        && ap.revision > 0
        && let Some(sec) = page
        && (sec - ap.seconds).abs() > 12.
    {
        return Ok(
            html! {section.panel{a.back href=(format!("/book/{}",e.id)){(e.title)}h1{"Where should narration start?"}
                a.line href=(format!("/along/{}?at={sec}",e.id)){"From section "(ep.spine+1)" · "(age(ep.updated))}
                a.line href=(format!("/along/{}?at={}",e.id,ap.seconds)){"From "(view::clock(ap.seconds))" · "(age(ap.updated))}
            }},
        );
    }
    // Chapter turns also carry an audio time. Only a deliberate change of
    // position should seek an already mounted player.
    let mapped = if mode != "apart" && ep.updated > ap.updated && !ep.finished {
        page
    } else {
        None
    };
    let seek = q.via != "player" && q.spine.is_none() && q.at.or(mapped).is_some();
    let at = q.at.or(mapped).unwrap_or(ap.seconds);
    let spot = cue(c, &id, at)?;
    let part = q.spine.or(spot.map(|x| x.0)).unwrap_or(ep.spine);
    let para = q
        .paragraph
        .or(q.spine.map(|_| 0))
        .or(spot.map(|x| x.1))
        .unwrap_or(ep.paragraph);
    let highlight = c
        .prepare("SELECT 1 FROM preferences WHERE user=? AND highlight=1")?
        .exists([&u.id])?;
    let mut st = c.prepare("SELECT ms,spine,para FROM cues WHERE job=? ORDER BY ms")?;
    let mut ranges: Vec<[i64; 4]> = vec![];
    for row in st.query_map([&id], |r| Ok((r.get::<_, i64>(0)?, r.get(1)?, r.get(2)?)))? {
        let (ms, s, p) = row?;
        if let Some(prev) = ranges.last_mut()
            && prev[2] == s
            && prev[3] == p
            && ms - prev[1] <= 5000
        {
            prev[1] = ms
        } else {
            ranges.push([ms, ms, s, p]);
        }
    }
    let reader = Options {
        spine: Some(part),
        paragraph: Some(para),
        via: "along".into(),
        ..Default::default()
    };
    Ok(html! {
        div #follow data-away[q.spine.is_some()&&q.at.is_none()] data-match=(json!(ranges)) data-highlight[highlight]{
            div.row.followtools{
                a.grow href=(format!("/listen/{}",a.id)){"Listen only"}
                a data-read-only href=(format!("/read/{}?spine={part}&paragraph={para}",e.id)){"Read only"}
                button #return-voice hidden{"Return to narration"}
                button #from-here hidden{"Listen from here"}
                span #gap role="status"{}
            }
            (view::read(e,&ep,key,&reader)?)
            (view::listen(&a,&ap,key,&Options{at:Some(at),via:"along".into(),seek,..Default::default()},html!{})?)
        }
        (view::bookmarks(c,u,e,key)?)
    })
}
pub(super) fn player(
    c: &Connection,
    u: &User,
    b: &Book,
    p: &Place,
    key: &str,
    q: &Options,
) -> Api<Markup> {
    let links = if let Some(e) = other(c, u, b)? {
        html! {
            a data-switch-read href=(format!("/switch/{}?via=read",e.id)){(view::icon(false))" Switch to reading"}
            @if job(c,&e,b)?.is_some(){a data-voice-book=(b.id) href=(format!("/along/{}",e.id)){"Read along"}}
        }
    } else {
        html! {}
    };
    Ok(html! {
        (view::listen(b,p,key,q,links)?)
        (view::bookmarks(c,u,b,key)?)
    })
}
pub(super) fn reader(
    c: &Connection,
    u: &User,
    b: &Book,
    p: &Place,
    key: &str,
    q: &Options,
) -> Api<Markup> {
    Ok(html! {
        @if let Some(a)=other(c,u,b)?{
            div.row.readerlinks{
                a href=(format!("/switch/{}?via=listen",a.id)){(view::icon(true))" Listen"}
                @if job(c,b,&a)?.is_some(){a href=(format!("/along/{}",b.id)){"Read along"}}
            }
        }
        (view::read(b,p,key,q)?)(view::bookmarks(c,u,b,key)?)
    })
}
