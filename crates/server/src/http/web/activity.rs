use super::*;
use native::waveforms::{Status, Wave};
use view::{Icon, cover, length};

pub(super) fn defaults(
    c: &Connection,
    chapters: usize,
    preferred: &str,
) -> Api<(String, String, String)> {
    let fmt = if preferred.is_empty() {
        setting(c, "format", "m4b")?
    } else {
        preferred.to_owned()
    };
    let format = if chapters < 2 || !matches!(fmt.as_str(), "mp3" | "opus") {
        "m4b"
    } else {
        &fmt
    };
    let kbps = setting(c, "bitrate", jobs::BITRATES[0].0)?;
    let days = setting(c, "zip", "7")?;
    Ok((format.to_owned(), kbps, days))
}

pub(super) fn convert(c: &Connection, u: &User, b: &Book, key: &str, q: &Options) -> Api<Markup> {
    if b.kind != "audio" || !rights(c, u)?.convert {
        return Err(FORBIDDEN);
    }
    let chapters = media::chapters(b);
    let (format, kbps, days) = defaults(c, chapters.len(), &q.format)?;
    let format = format.as_str();
    let source = jobs::estimate_rate(b, format, 2);
    let estimate = kbps.parse::<i64>().unwrap_or(source);
    Ok(html! {section.panel{
        a.back href=(format!("/book/{}",b.id)){(b.title)}
        h1{"Convert audio"}
        p{"The original recording, listening progress and bookmarks stay in place."}
        nav.browse{
            @for (ext,name) in [("m4b","M4B"),("mp3","MP3"),("opus","Opus")]{
                @if ext=="m4b"||chapters.len()>1{a aria-current=[(format==ext).then_some("page")] href=(format!("?format={ext}")){(name)}}
            }
        }
        h2{(if format=="m4b"{"One audiobook"}else{"One file per chapter"})}
        @if format=="m4b"{p{"An AAC copy with chapter markers will appear under Editions."}}
        @else {p{"Download the ZIP from Activity within "(days)" days."}}
        @if chapters.len()<2{small{"Chapter exports need at least two chapters."}}
        details{summary{(b.tracks.len())" source tracks · "(chapters.len())" chapters · "(length(b.duration()))}
            ol{@for t in &b.tracks{li{(t.filename())" · "(length(t.secs))}}}
        }
        form method="post" action="/web/work"{
            (field("csrf",key))(field("item",&b.id))(field("op","start"))(field("kind",format))
            (field("audience",&jobs::audience(c,b)?))
            details{summary{"Audio settings"}
                div.fields{label{"Bitrate" select #kbps name="bitrate"{@for (rate,label) in jobs::BITRATES{option selected[*rate==kbps] value=(rate){(label)}}}}
                label{"Channels" select #channels name="channels"{option value="2"{"Stereo"}option value="1"{"Mono"}}}}
                small{"Match source uses the closest supported rate to the recording’s average."}
            }
            p #estimate data-duration=(b.duration()) data-source=(source) data-mono=(jobs::estimate_rate(b,format,1)){"About "((b.duration()*estimate as f64/8000.).ceil() as i64)" MB"}
            button.primary{"Convert to "(format.to_uppercase())}
        }
    }})
}

// Match the fixed 26-second analysis windows, including short track tails.
fn checked_seconds(b: &Book, mut cursor: i64) -> f64 {
    let mut seconds = 0.;
    for t in &b.tracks {
        if cursor <= 0 {
            break;
        }
        seconds += t.secs.min(cursor as f64 * 26.);
        cursor -= (t.secs / 26.).ceil() as i64;
    }
    seconds
}
fn percent(value: f64) -> String {
    if value > 0. && value < 1. {
        "<1%".into()
    } else {
        format!("{}%", value.floor())
    }
}
// A meter for jobs, including conversions that have no recording yet. Its
// shape is only a drawing. Use sound() wherever it stands for a book's audio.
fn wave(value: f64, compact: bool) -> Markup {
    let count = if compact { 96 } else { 132 };
    let heights = (0..count).map(|i| {
        let x = i as f64 / count as f64;
        let peak = |center: f64, width: f64| (-((x - center) / width).powi(2)).exp();
        3. + (25. * peak(0.01, 0.039)
            + 8. * peak(0.085, 0.043)
            + 27. * peak(0.236, 0.048)
            + 6. * peak(0.35, 0.032)
            + 30. * peak(0.48, 0.06)
            + 7. * peak(0.59, 0.034)
            + 20. * peak(0.724, 0.05)
            + 8. * peak(0.83, 0.035)
            + 27. * peak(0.946, 0.05))
            * (0.88 + 0.12 * (x * 398.).sin())
    });
    meter(heights, value, compact)
}

// The recording's own loudness, at the resolution of a seek bar.
pub(super) fn shape(c: &Connection, b: &Book) -> Api<Vec<f64>> {
    Ok(native::waveforms::levels(c, b)?
        .map(|levels| pagehound_trial::waveform::bars(&levels, 96))
        .unwrap_or_default())
}
// A recording without a waveform yet gets an even line, never a made-up shape.
pub(super) fn sound(shape: &[f64], value: f64) -> Markup {
    let heights = (0..96).map(|i| (shape.get(i).unwrap_or(&0.) * 33.).max(2.));
    meter(heights, value, true)
}

// The seek bar explains an even line instead of leaving the reader to guess.
pub(super) fn sound_note(c: &Connection, state: &Wave) -> Markup {
    let text = match state {
        Wave::Ready => return html! {},
        Wave::Drawing => "Drawing this book’s waveform now.",
        Wave::Failed(_) => "Couldn’t draw this book’s waveform.",
        Wave::TooLong => "This recording is too long for a waveform.",
        Wave::Waiting if !jobs::automatic_hours(c) => {
            "Waveform waiting for your server’s analysis hours."
        }
        Wave::Waiting => "Waveform waiting its turn.",
    };
    html! {p #wave-note{span role="status"{(text)}
        @if !matches!(state,Wave::TooLong){" " a href="/activity"{"See progress"}}
    }}
}
// A mounted player keeps checking until its recording has been drawn.
pub(super) fn drawing(c: &Connection, state: &Wave) -> bool {
    matches!(state, Wave::Drawing) || (matches!(state, Wave::Waiting) && jobs::automatic_hours(c))
}

pub(super) fn time_left(seconds: f64) -> String {
    if seconds < 60. {
        "less than a minute".into()
    } else {
        format!("about {}", length(seconds))
    }
}
// The whole library in two lines. Titles belong to the books listed below it.
fn waveforms(s: &Status) -> Markup {
    let failed = s.failed.len();
    html! {@if s.total>0{section.waveforms data-live[s.live()]{
        div data-meter=(format!("waveforms-{}-{failed}-{}",s.live(),s.retrying.len())){
            div.row.meter-label{
                strong.grow{"Audiobook waveforms"}
                span{@if s.ready==s.total{"All "(s.total)" ready"}@else{(s.ready)" of "(s.total)" ready"}}
            }
            @if s.ready<s.total{
                @if s.waiting>0{(wave(s.ready as f64/s.total as f64*100.,true))}
                p{
                    @if s.waiting>0{
                        (s.waiting)" left to draw"
                        @if s.resting{" during the analysis hours set in Administration"}
                        @else if let Some(left)=s.left{", "(time_left(left))}
                    }
                    @if s.waiting>0&&failed>0{" · "}
                    @if failed==1{"1 needs attention"}@else if failed>1{(failed)" need attention"}
                }
            }
        }
    }}}
}
fn retry_time(at: i64) -> String {
    let left = at - now();
    match (left + HOUR / 2) / HOUR {
        _ if left < HOUR => "within the hour".into(),
        1 => "in about an hour".into(),
        hours => format!("in about {hours} hours"),
    }
}
// One book's waveform, beside its other work.
fn wave_task(s: &Status, item: &str, key: &str, analyze: bool) -> Markup {
    let Some(state) = s.states.get(item) else {
        return html! {};
    };
    // Finished is the normal state. One quiet line is enough.
    if matches!(state, Wave::Ready) {
        return html! {p.wave-ready data-meter=(format!("wave-{item}-Ready")){"Waveform ready"}};
    }
    html! {div.task{
        small{"Waveform"}
        div data-meter=(format!("wave-{item}-{}",state.label())){
            div.row.meter-label{strong.grow{(state.label())}}
        }
        @match state{
            Wave::Failed(at)=>{
                p{"Couldn’t read the audio. Check that its file is available. Pagehound will queue another try "(retry_time(*at))"."}
                @if analyze{form method="post" action="/web/waveforms"{(field("csrf",key))(field("item",item))button{"Try again"}}}
            }
            Wave::Waiting if s.resting=>p{"It will start during the analysis hours set in Administration."},
            Wave::TooLong=>p{"This recording is too long for a waveform."},
            _=>{}
        }
    }}
}
// A drive that goes offline fails many books at once. Give them one entry.
const LISTED: usize = 3;
fn failures(s: &Status, listed: &[Entry], key: &str, analyze: bool) -> Markup {
    // Books with their own entry below keep their title there.
    let rest: Vec<_> = s
        .failed
        .iter()
        .filter(|(id, _)| listed.iter().all(|e| &e.item != id))
        .collect();
    let all: String = s.failed.iter().map(|(id, _)| id.as_str()).collect();
    html! {section.job.failures{
        div.job-body{
            h2 data-meter=(format!("failures-{}",digest(&all))){(s.failed.len())" books couldn’t be read"}
            div.task{
                p{"Pagehound needs their audio to draw a waveform. Check that the files are available. It will queue another try after a day."}
                @if analyze{form method="post" action="/web/waveforms"{(field("csrf",key))(field("item",""))button{"Try all again"}}}
                @if !rest.is_empty(){details{summary{"Show books"}
                    @for (item,title) in &rest{a.line href=(format!("/book/{item}")){(title)}}
                }}
            }
        }
    }}
}
#[derive(Deserialize)]
pub(super) struct Retry {
    csrf: String,
    item: String,
}
pub(super) async fn retry_waveforms(
    State(s): State<App>,
    h: HeaderMap,
    Form(f): Form<Retry>,
) -> Api<Response> {
    let raw = validate(&s, &h, &f.csrf)?;
    request(&s, raw, true, move |c, u, _| {
        native::waveforms::retry(c, u, &f.item)
    })
    .await?;
    Ok(Redirect::to("/activity").into_response())
}

// Chapter starts in a strip above the player's bars, as in the other apps.
// Thin only the painted dots. The chapter list always has every chapter.
fn dots(starts: &[f64], duration: f64, gap: f64) -> Vec<f64> {
    let mut shown: Vec<f64> = vec![];
    for x in starts.iter().map(|s| s / duration * 100.) {
        if (0.9..=99.1).contains(&x) && shown.last().is_none_or(|last| x - last >= gap) {
            shown.push(x);
        }
    }
    shown
}
pub(super) fn chapter_marks(starts: &[f64], duration: f64) -> Markup {
    // At least 8 pixels apart, on a phone and from 520 pixels.
    let sets =
        [("few", 2.4), ("more", 1.55)].map(|(name, gap)| (name, dots(starts, duration, gap)));
    html! {@if !sets[1].1.is_empty(){svg.marks aria-hidden="true"{
        @for (name,xs) in &sets{g class=(name){@for x in xs{circle cx=(format!("{x:.2}%")) cy="2.5" r="1.5"{}}}}
    }}}
}
#[test]
fn chapter_dots_skip_the_start_and_never_touch() {
    assert_eq!(dots(&[0., 50., 51., 53., 99.5], 100., 2.4), [50., 53.]);
    assert_eq!(dots(&[0., 50., 51., 53.], 100., 1.), [50., 51., 53.]);
    assert!(dots(&[0.], 100., 2.4).is_empty());
    assert!(dots(&[0., 5.], 0., 2.4).is_empty());
}

fn meter(heights: impl ExactSizeIterator<Item = f64>, value: f64, compact: bool) -> Markup {
    use std::fmt::Write;
    let mut paths = [String::new(), String::new()];
    let count = heights.len();
    for (i, h) in heights.enumerate() {
        let x = i as f64 / count as f64;
        let h = h.round() as i32;
        let _ = write!(
            paths[usize::from(x * 100. < value)],
            "M{} {}v{}",
            i * 5 + 2,
            36 - h,
            h * 2
        );
    }
    html! {
        svg.wave.compact[compact] viewBox=(format!("0 0 {} 72",count*5)) preserveAspectRatio="none" role="progressbar" aria-label="Progress" aria-valuenow=(value.round() as i64) aria-valuemin="0" aria-valuemax="100" stroke-linecap="round" stroke-width="2.9" fill="none"{
            path.rest d=(&paths[0]){}path d=(&paths[1]){}
        }
    }
}
fn completion(b: &Book, cursor: i64, pct: i64) -> f64 {
    if cursor > 0 && b.duration() > 0. && pct < 100 {
        let exact = (100. * checked_seconds(b, cursor) / b.duration()).min(99.99);
        // The saved percentage is authoritative even for older window sizes.
        if exact.floor() as i64 == pct {
            return exact;
        }
    }
    pct as f64
}
fn analysis_fields(control: &jobs::AnalysisControl) -> Markup {
    html! {
        (field("audience",&control.audience))
        (field("analysis_job",&control.job))
        (field("analysis_revision",&control.revision.to_string()))
    }
}
fn again(
    key: &str,
    audio: &str,
    ebook: &str,
    control: &jobs::AnalysisControl,
    manage: bool,
) -> Markup {
    html! {details.again{
        summary{(if manage{"Analyze again"}else{"Request reanalysis"})}
        p{"Pagehound will match this pair again from the beginning. Existing matches stay available until the new analysis succeeds. Your places and bookmarks are kept."}
        form method="post" action="/web/work"{
            (field("csrf",key))(field("op","start"))(field("kind","align"))(field("item",audio))(field("key",ebook))(analysis_fields(control))
            button.primary{(if manage{"Start new analysis"}else{"Send request"})}
        }
    }}
}
pub(super) fn status(c: &Connection, u: &User, b: &Book, key: &str, q: &Options) -> Api<Markup> {
    let ebook = other(c, u, b)?.filter(|e| e.id == q.job).ok_or(CONFLICT)?;
    let choice = jobs::analysis_control(c, u, b, &ebook)?;
    let row = c
        .query_row(
            "SELECT id,state,progress,cursor,note FROM reader_analysis WHERE user=? AND id=?",
            params![u.id, choice.job],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, i64>(3)?,
                    r.get::<_, String>(4)?,
                ))
            },
        )
        .optional()?;
    let ready = jobs::map_id(c, u, &ebook, b)?.is_some();
    let analyze = rights(c, u)?.analyze;
    let request =
        analyze || (!libraries::private(c, &b.library)? && !libraries::private(c, &ebook.library)?);
    Ok(html! {
        div.row.pane-title{
            h2.grow{"Read Along"}
            @if let Some((id,state,_,_,_))=&row{a href=(format!("/activity?job={id}")){(if matches!(state.as_str(),"running"|"queued"|"paused"){"View progress"}else{"View details"})}}
        }
        @if let Some((id,state,progress,cursor,note))=&row{
            @let note=jobs::analysis_issue(state,note).1;
            @let running=matches!(state.as_str(),"running"|"paused"|"queued");
            @let value=completion(b,*cursor,*progress);
            @let show_progress=running || state=="failed" && *cursor>0;
            div data-meter=(format!("{id}-{state}-{}",choice.revision)){div.row.meter-label data-live[running||state=="requested"]{
                span.grow{(label(state,"align"))} @if show_progress{strong{(percent(value))}}
            }
            @if show_progress{(wave(value,true))}@if (state=="queued" || state=="failed")&&!note.is_empty(){p{(note)}}}
            @if ready && state!="ready"{p{"The previous matches are still available."}}
            @else if state=="mismatch"{p{"These editions don’t match closely enough. You can still read and listen separately."}}
            @if state=="failed" && rights(c,u)?.analyze {
                form method="post" action="/web/work"{
                    (field("csrf",key))(field("item",&b.id))(field("key",id))(analysis_fields(&choice))
                    button.primary name="op" value="resume"{"Retry"}
                }
            }@else if request && matches!(state.as_str(),"ready"|"failed"|"mismatch"|"canceled"){
                (again(key,&b.id,&q.job,&choice,rights(c,u)?.analyze))
            }
        }@else if ready {
            p{"Read Along is ready."}
            @if request {(again(key,&b.id,&q.job,&choice,analyze))}
        }@else if !request {
            @if cfg!(feature="speech") && setting(c,"auto","no")?=="yes" {
                p{"Pagehound will check these editions automatically."}
            } @else {p{"You need analysis permission to match private editions."}}
        }@else{
            p{"Match the narration to the text to switch at the same passage."}
            form method="post" action="/web/work"{
                (field("csrf",key))(field("op","start"))(field("kind","align"))(field("item",&b.id))(field("key",&q.job))(analysis_fields(&choice))
                button{(if rights(c,u)?.analyze{"Analyze editions"}else{"Request analysis"})}
            }
        }
    })
}
pub(super) fn label<'a>(state: &'a str, kind: &str) -> &'a str {
    match state {
        "running" if kind == "align" => "Matching narration",
        "running" => "Converting audio",
        "queued" => "Waiting to start",
        "ready" => "Ready",
        "failed" => "Needs attention",
        "paused" => "Paused",
        "canceled" => "Canceled",
        "requested" => "Awaiting approval",
        "stopping" => "Stopping",
        "mismatch" => "Edition mismatch",
        "expired" | "removed" => "Removed",
        _ => state,
    }
}
pub(super) fn editions(c: &Connection, u: &User, b: &Book, key: &str) -> Api<Markup> {
    let mut st=c.prepare("SELECT id,bitrate FROM current_work WHERE kind='m4b' AND state='ready' AND item=? ORDER BY updated DESC")?;
    Ok(html! {
        @for row in st.query_map([&b.id],|r|Ok((r.get::<_,String>(0)?,r.get::<_,i64>(1)?)))?{
            @let (id,kbps)=row?;
            details{summary{"M4B · "(jobs::rate_label(kbps))}
                @if !tools::embedded(u) {
                    audio controls preload="none" src=(format!("/web/output/{id}?view=play")){}
                    @if u.download{a.line download href=(format!("/web/output/{id}")){(Icon::Download.svg(17)) "Download M4B"}}
                }
                @if rights(c,u)?.convert{form method="post" action="/web/work"{
                    (field("csrf",key))(field("key",&id))(field("item",&b.id))
                    button name="op" value="discard"{"Remove this copy"}
                }}
            }
        }
    })
}
// Browser and app must agree on visible jobs, including which pair is current.
pub(super) fn visible_jobs(c: &Connection) -> Api<rusqlite::Statement<'_>> {
    Ok(c.prepare("SELECT w.id,w.item,w.kind,w.state,w.progress,w.note,w.processor,w.seconds,w.bitrate,w.ebook,w.cursor,w.expires,w.updated,w.claim,w.channels,
      substr(i.title,1,240) AS title,w.owner AS owner,
      coalesce((SELECT revision FROM managed_editions WHERE item=w.item),0) AS audio_revision,
      coalesce((SELECT revision FROM managed_editions WHERE item=w.ebook),0) AS ebook_revision
      FROM current_work w JOIN editions i ON i.id=w.item JOIN library_access g ON g.library=i.library AND g.user=?1 WHERE i.active=1
      AND (w.kind!='align' OR (EXISTS(SELECT 1 FROM joined_books j WHERE j.user=?1 AND j.audio=w.item AND j.ebook=w.ebook)
        AND EXISTS(SELECT 1 FROM reader_analysis v WHERE v.id=w.id AND v.user=?1)))
      AND (?2='' OR w.id=?2)
      AND (?2!='' OR w.kind!='align' OR w.id=(SELECT x.id FROM reader_analysis x WHERE x.item=w.item AND x.ebook=w.ebook AND x.user=?1 ORDER BY x.updated DESC,x.rowid DESC LIMIT 1))
      AND (w.kind IN ('align','m4b') OR ?3) ORDER BY w.state IN ('running','requested','queued','paused') DESC,w.updated DESC LIMIT 80")?)
}
pub(super) fn page(c: &Connection, u: &User, key: &str, q: &Options) -> Api<Markup> {
    let access = rights(c, u)?;
    let mut st = visible_jobs(c)?;
    let mut rows = st.query(params![u.id, q.job, access.convert])?;
    // A book appears once, with all of its work together.
    let mut books: Vec<Entry> = vec![];
    let mut focus = html! {};
    let mut found = false;
    while let Some(r) = rows.next()? {
        let s = |i| r.get::<_, String>(i);
        let (id, item, kind, state, progress) = (s(0)?, s(1)?, s(2)?, s(3)?, r.get::<_, i64>(4)?);
        let b = book(c, &u.id, &item)?;
        let analysis = kind == "align";
        let manage = if analysis {
            access.analyze
        } else {
            access.convert
        };
        let active = jobs::cancelable(&state);
        let detail = !q.job.is_empty();
        let expired = r.get::<_, Option<i64>>(11)?.is_some_and(|v| v <= now());
        let mate = if analysis {
            Some(book(c, &u.id, &s(9)?)?)
        } else {
            None
        };
        let choice = mate
            .as_ref()
            .filter(|_| detail)
            .map(|e| jobs::analysis_control(c, u, &b, e))
            .transpose()?
            .filter(|control| control.job == id);
        let revision = choice.as_ref().map_or(0, |control| control.revision);
        let own = analysis && s(16)? == u.id;
        let can_request = if let Some(e) = &mate {
            manage || (!libraries::private(c, &b.library)? && !libraries::private(c, &e.library)?)
        } else {
            false
        };
        let cursor = r.get::<_, i64>(10)?;
        let stored_note = s(5)?;
        let note = if analysis {
            jobs::analysis_issue(&state, &stored_note).1
        } else {
            &stored_note
        };
        let checkpoint = analysis && state == "failed" && cursor > 0;
        let value = if analysis {
            completion(&b, cursor, progress)
        } else {
            progress as f64
        };
        let elapsed = r.get::<_, f64>(7)?;
        let title = if analysis {
            "Read Along analysis".to_string()
        } else {
            format!("Convert to {}", kind.to_uppercase())
        };
        let voices = view::narrators(&b);
        let url = format!("/book/{item}");
        let status = html! {
                    div data-meter=(format!("{id}-{state}-{}-{revision}",s(6)?)){div.row.meter-label{strong.grow{(label(&state,&kind))} @if active || checkpoint{span{(percent(value))}}}
                    @if active || checkpoint{
                        (wave(value,!detail))
                        div.row.estimate{
                            @if analysis{span.grow{(length(checked_seconds(&b,cursor)))" of "(length(b.duration()))" checked"}}
                            @if state=="running"&&value>0.&&elapsed>2.{
                                span{"About "(length(elapsed*(100.-value)/value))" left"}
                            }
                        }
                        @if detail && analysis && state=="running"{p.muted{"Pagehound is matching spoken passages to the ebook on your server. You can keep reading or listening separately."}}
                        @if s(6)?.starts_with("Downloading "){small{(s(6)?)}}
                    }
                    @if !note.is_empty(){p{(note)}}
                    }
                    @if state=="mismatch"{p{"Too few passages matched. Both saved places are unchanged."}}
                    div.job-links{
                    @if state=="ready" && !expired{
                        @if analysis{a.primary href=(&url){"Choose where to continue"}}
                        @else if u.download && tools::embedded(u){small{"Open Activity in a web browser to download this file."}}
                        @else if u.download{a.primary download href=(format!("/web/output/{id}")){(Icon::Download.svg(17)) "Download "(if kind=="m4b"{"M4B"}else{"ZIP"})}}
                        @if let Some(until)=r.get::<_,Option<i64>>(11)?{small{"Expires in "(length((until-now()) as f64/1000.))}}
                    }
                    @if !detail{a.job-link href=(format!("/activity?job={id}")) aria-label=(format!("{title} details for {}",b.title)){"View details"}}
                    }
        };
        let art = html! {div.duo[analysis]{
            @if let Some(e)=mate.as_ref(){(cover(e,detail))}
            (cover(&b,detail))
        }};
        if !detail {
            let task = html! {div.task{small{(title)}(status)}};
            if let Some(entry) = books.iter_mut().find(|e| e.item == item) {
                entry.tasks.push(task);
                entry.active |= active;
                // Show the pair even when a conversion is the newest work.
                if analysis {
                    entry.art = art;
                }
            } else {
                books.push(Entry {
                    item,
                    title: b.title,
                    art,
                    tasks: vec![task],
                    active,
                });
            }
            continue;
        }
        found = true;
        focus = html! {
            a.back href=(&url){"Book"}
            section.job.focusjob data-live[active]{
                a.job-cover href=(&url) aria-label=(format!("Open {}",b.title)){
                    (art)
                    h2{(b.title)}span{(b.author)}
                    @if !voices.is_empty(){small{"Read by "(voices)}}
                }
                div.job-body{
                    h1{(title)}
                    (status)
                    @if let Some(control)=&choice && can_request && !active && !(manage && state=="failed") && !c.prepare("SELECT 1 FROM reader_analysis WHERE user=? AND item=? AND ebook=? AND state IN ('running','queued','paused','requested','stopping')")?.exists(params![u.id,b.id,s(9)?])?{
                        (again(key,&b.id,&s(9)?,control,manage))
                    }
                    @if (!analysis || choice.is_some()) && ((manage && (analysis||u.download) && (active || state=="failed")) || (own && active)){
                        form.row.job-actions method="post" action="/web/work"{
                            (field("csrf",key))(field("item",&item))(field("key",&id))
                            @if let Some(control)=&choice{(analysis_fields(control))}
                            @if manage && matches!(state.as_str(),"paused"|"requested"|"failed"){
                                button.primary name="op" value="resume"{(match state.as_str(){"requested"=>"Approve","failed"=>"Retry",_=>"Resume"})}
                            }@else if manage {button.primary name="op" value="pause"{svg width="14" height="16" aria-hidden="true" fill="currentColor"{path d="M2 1h3v14H2zM9 1h3v14H9z"{}}"Pause"}}
                            @if active{details{summary{(if !analysis{"Cancel conversion"}else if state=="requested"{"Cancel request"}else{"Cancel analysis"})}
                                @if !analysis{p{"This stops the conversion for everyone."}}
                                button name="op" value="cancel"{"Confirm cancellation"}}}
                        }
                        @if !analysis && active{small{"Resuming a conversion restarts the encoder."}}
                    }
                    details.technical{summary{"Technical details"}
                        @if analysis{p{(s(6)?)}p data-meter=(format!("{id}-windows")){(cursor)" windows processed"}}
                        @else{p{(jobs::rate_label(r.get::<_,i64>(8)?))" · "(b.tracks.len())" source tracks"}}
                    }
                }
            }
        };
    }
    if !q.job.is_empty() {
        return Ok(html! {section.activity-page #activity{
        @if found{(focus)}@else{p{"No jobs here yet. Open a book to analyze its editions or convert audio."}}}});
    }
    let waves = native::waveforms::status(c, u)?;
    // The recording being drawn leads the list, then what needs attention and
    // what someone asked to try again. The rest of the queue is only a count.
    let many = waves.failed.len() > LISTED;
    let mut named: Vec<&String> = waves.current.iter().map(|(id, _)| id).collect();
    if !many {
        named.extend(waves.failed.iter().map(|(id, _)| id));
    }
    if waves.retrying.len() <= LISTED {
        named.extend(waves.retrying.iter().map(|(id, _)| id));
    }
    for id in &named {
        if books.iter().any(|e| &e.item == *id) {
            continue;
        }
        let b = book(c, &u.id, id)?;
        books.push(Entry {
            item: b.id.clone(),
            art: html! {div{(cover(&b,false))}},
            title: b.title,
            tasks: vec![],
            active: false,
        });
    }
    // Stable, so books without waveform news keep the order of their jobs.
    books.sort_by_key(|e| {
        named
            .iter()
            .position(|id| **id == e.item)
            .unwrap_or(named.len())
    });
    for entry in &mut books {
        // One retry covers them all when they share an entry.
        let task = wave_task(&waves, &entry.item, key, access.analyze && !many);
        // Lead with the reason that the book is near the top.
        if named.contains(&&entry.item) {
            entry.tasks.insert(0, task);
        } else {
            entry.tasks.push(task);
        }
    }
    let drawing = usize::from(waves.current.is_some());
    Ok(html! {section.activity-page #activity{
        h1{"Activity"}
        (waveforms(&waves))
        @if books.is_empty() && !many && waves.waiting==0{
            @if waves.total>0{p{"Nothing else is running."}}
            @else{p{"No jobs here yet. Open a book to analyze its editions or convert audio."}}
        }
        @if many && drawing==0{(failures(&waves,&books,key,access.analyze))}
        @for (i,e) in books.iter().enumerate(){
            @let url=format!("/book/{}",e.item);
            section.job data-live[e.active]{
                a.job-cover href=(&url) aria-label=(format!("Open {}",e.title)){(e.art)}
                div.job-body{
                    h2{a href=(&url){(e.title)}}
                    @for task in &e.tasks{(task)}
                }
            }
            @if many && i+1==drawing{(failures(&waves,&books,key,access.analyze))}
        }
    }})
}
struct Entry {
    item: String,
    title: String,
    art: Markup,
    tasks: Vec<Markup>,
    active: bool,
}
#[test]
fn progress_keeps_partial_first_percent() {
    assert_eq!(percent(0.), "0%");
    assert_eq!(percent(0.04), "<1%");
    assert_eq!(percent(78.9), "78%");
    assert_eq!(percent(100.), "100%");
}
