use super::*;

#[derive(Copy, Clone, PartialEq)]
pub(super) enum Mode {
    Book(bool),
    Setup,
    Read,
    Listen,
    Along,
}

// Preserve the live player's clock and the reader's pending page save when
// switching. The selected mode is deliberately inert, including on reload.
pub(super) fn modes(e: &Book, a: &Book, active: Mode) -> Markup {
    modes_at(e, a, active, None)
}

fn modes_at(e: &Book, a: &Book, active: Mode, page: Option<(usize, usize)>) -> Markup {
    use Mode::*;
    let read = if let Some((part, para)) = page {
        format!("/read/{}?spine={part}&paragraph={para}", e.id)
    } else {
        format!("/switch/{}?via=read", e.id)
    };
    let listen = if active == Along {
        format!("/listen/{}", a.id)
    } else {
        format!("/switch/{}?via=listen", a.id)
    };
    let preferred = match active {
        Book(true) => Read,
        Book(false) => Listen,
        _ => active,
    };
    html! {
        nav.modes.readerlinks[active==Read] aria-label="Reading mode"{
            @for (mode,label,url) in [(Read,"Read",read),(Listen,"Listen",listen),(Along,"Read along",format!("/along/{}",e.id))] {
                @let icon=if mode==Along {
                    html! {svg viewBox="0 0 28 28" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true" {
                        path d="M2 16v-1a12 12 0 0 1 24 0v1M5 14H4a2 2 0 0 0-2 2v4a2 2 0 0 0 2 2h1zM23 14h1a2 2 0 0 1 2 2v4a2 2 0 0 1-2 2h-1zM14 13q-3-2-6-1v11q3-1 6 1 3-2 6-1V12q-3-1-6 1v11"{}
                    }}
                }else{view::icon(mode==Listen)};
                @if mode==active{
                    span role="img" aria-current="page" aria-label=(label) title=(label){(icon)}
                }@else{
                    a.preferred[mode==preferred] href=(url) title=(label) aria-label=(label)
                        data-voice-book=[(mode==Along).then_some(&a.id)]
                        data-switch-read[mode==Read && active==Listen]
                        data-read-only[mode==Read && active==Along]{(icon)}
                }
            }
        }
    }
}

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
                native::web_cue(c, e, &id, mp.seconds)?.map(|(part, para)| {
                    (
                        format!("/read/{}?spine={part}&paragraph={para}", e.id),
                        format!("Read where you listened · {}", view::clock(mp.seconds)),
                        part != p.spine || para.abs_diff(p.paragraph) > 1,
                    )
                })
            } else {
                native::web_page(c, u, e, a, &id)?.map(|sec| {
                    (
                        format!("/listen/{}?at={sec}", a.id),
                        format!(
                            "Listen from section {} · {}",
                            mp.spine + 1,
                            view::clock(sec)
                        ),
                        (sec - p.seconds).abs() > 12.,
                    )
                })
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
            (modes(e,&a,Mode::Setup))
            @if !u.download {h1{"Read along"} p{"Ask your administrator for download permission to use read-along timings."}}
            @else if native::blocked(c,u,e,&a)? {
                h1{"Read along is paused"}
                p{"Resolve the pending places for this book first."}
                a.line href=(format!("/book/{}",e.id)){"Review saved places"}
            }
            @else if native::follow(c,u,e,&a)?.0=="apart" {
                h1{"Read along is paused"}
                p{"Reading and listening are set to stay apart. Check your switching preference for this pair or your account."}
                a.line href="/settings#switching"{"Switching preferences"}
            }
            @else {section #activity data-status-url=(format!("/book/{}",e.id)){
                (activity::status(c,u,&a,key,&Options{job:e.id.clone(),..Default::default()})?)
            }}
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
    let ranges = native::web_ranges(c, e, &id)?;
    let reader = Options {
        spine: Some(part),
        paragraph: Some(para),
        via: "along".into(),
        ..Default::default()
    };
    Ok(html! {
        div #follow data-away[q.spine.is_some()&&q.at.is_none()] data-match=(json!(ranges)) data-highlight[highlight]{
            (view::read(e,&ep,key,&reader,modes_at(e,&a,Mode::Along,Some((part,para))))?)
            (view::listen(&a,&ap,key,&Options{at:q.at,spine:q.spine,via:"along".into(),seek,..Default::default()},html!{})?)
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
        modes(&e, b, Mode::Listen)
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
    let links = if let Some(a) = other(c, u, b)? {
        modes(b, &a, Mode::Read)
    } else {
        html! {}
    };
    Ok(html! {
        (view::read(b,p,key,q,links)?)(view::bookmarks(c,u,b,key)?)
    })
}
