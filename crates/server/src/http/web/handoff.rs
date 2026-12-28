use super::*;

fn available(c: &Connection, u: &User, e: &Book, a: &Book) -> Api<Option<String>> {
    if !u.download || native::blocked(c, u, e, a)? || native::follow(c, u, e, a)?.0 == "apart" {
        return Ok(None);
    }
    native::map_id(c, e, a)
}
pub(super) fn summary(c: &Connection, u: &User, e: &Book, a: &Book) -> Api<Markup> {
    let Some(id) = available(c, u, e, a)? else {
        return Ok(html! {small{"Reading and listening have separate places."}});
    };
    let ep = place(c, u, e)?;
    let ap = place(c, u, a)?;
    Ok(html! {
        a.primary data-voice-book=(a.id) href=(format!("/along/{}",e.id)){"Read along"}
        details{summary{"Your place"}
            a.line href=(format!("/read/{}",e.id)){"Reading · section "(ep.spine+1)}
            a.line href=(format!("/listen/{}?at={}",a.id,ap.seconds)){"Listening · "(view::clock(ap.seconds))}
            @if let Some((part,para))=native::web_cue(c,e,&id,ap.seconds)?{a.line href=(format!("/read/{}?spine={part}&paragraph={para}",e.id)){"Read from narration"}}
            @if let Some(at)=native::web_page(c,u,e,a,&id)?{a.line href=(format!("/listen/{}?at={at}",a.id)){"Listen from the page"}}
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
    let target = Options::default();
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
        let (mode, _) = native::follow(c, u, e, a)?;
        // Automatic movement has already been committed against both
        // revisions. A browser opening a book must never advance it again.
        if let Some(id) = available(c, u, e, a)?
            && mode == "ask"
            && (mp.revision > 0 || q.at.is_some())
            && !native::tied(c, u, e, a, &id)?
            && !mp.finished
            && !p.finished
        {
            let choice = if reading {
                if let Some((part, para)) = native::web_cue(c, e, &id, mp.seconds)? {
                    Some((
                        format!("/read/{}?spine={part}&paragraph={para}", e.id),
                        format!("Read where you listened · {}", view::clock(mp.seconds)),
                        part != p.spine || para.abs_diff(p.paragraph) > 1,
                    ))
                } else {
                    None
                }
            } else if let Some(sec) = native::web_page(c, u, e, a, &id)? {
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
    let Some(id) = available(c, u, e, &a)? else {
        return Ok(html! {section.panel{
            a.back href=(format!("/book/{}",e.id)){(e.title)}
            h1{"Read along is paused"}
            @if native::blocked(c,u,e,&a)? {p{"Resolve the pending places for this book first."}}
            @else if native::follow(c,u,e,&a)?.0=="apart" {p{"Reading and listening are set to stay apart."}}
            @else {p{"This pair needs a verified read-along match."}}
            a.line href=(format!("/read/{}",e.id)){"Read only"}
            a.line href=(format!("/listen/{}",a.id)){"Listen only"}
        }});
    };
    let ep = place(c, u, e)?;
    let ap = place(c, u, &a)?;
    // The writer commits a verified automatic move once. Opening a browser
    // tab never replays it or infers a new tie from the last update time.
    if q.at.is_none()
        && q.spine.is_none()
        && !native::tied(c, u, e, &a, &id)?
        && !ap.finished
        && let Some(sec) = native::web_page(c, u, e, &a, &id)?
        && (sec - ap.seconds).abs() >= 0.001
    {
        return Ok(
            html! {section.panel{a.back href=(format!("/book/{}",e.id)){(e.title)}h1{"Where should narration start?"}
                a.line href=(format!("/along/{}?at={sec}",e.id)){"From section "(ep.spine+1)" · "(age(ep.updated))}
                a.line href=(format!("/along/{}?at={}",e.id,ap.seconds)){"From "(view::clock(ap.seconds))" · "(age(ap.updated))}
            }},
        );
    }
    // Chapter turns and the currently playing track also carry a time.
    // Only a manually selected position may seek a mounted player.
    let seek = q.via != "player" && q.spine.is_none() && q.at.is_some();
    let at = q.at.unwrap_or(ap.seconds);
    let spot = native::web_cue(c, e, &id, at)?;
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
            @if available(c,u,&e,b)?.is_some(){a data-voice-book=(b.id) href=(format!("/along/{}",e.id)){"Read along"}}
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
                @if available(c,u,b,&a)?.is_some(){a href=(format!("/along/{}",b.id)){"Read along"}}
            }
        }
        (view::read(b,p,key,q)?)(view::bookmarks(c,u,b,key)?)
    })
}
