//! Progressive enhancement for the server-rendered reader and audio player.
#![cfg(target_arch = "wasm32")]
mod appearance;
mod dialogs;
mod follow;
mod navigation;
use navigation::{Route, Trip};
mod progress;
mod ratings;
mod typography;
mod upload;
use wasm_bindgen::{JsCast, prelude::*};
use wasm_bindgen_futures::{JsFuture, spawn_local};
use web_sys::{
    Document, Element, Event, EventTarget, HtmlInputElement, HtmlMediaElement, HtmlSelectElement,
    MouseEvent, RequestInit, Response, Window,
};

fn win() -> Window {
    web_sys::window().unwrap()
}
fn doc() -> Document {
    win().document().unwrap()
}
fn root() -> Element {
    doc().document_element().unwrap()
}
fn get(id: &str) -> Option<Element> {
    doc().get_element_by_id(id)
}
fn attr(e: &Element, k: &str) -> String {
    e.get_attribute(k).unwrap_or_default()
}
fn num(e: &Element, k: &str) -> f64 {
    attr(e, k).parse().unwrap_or_default()
}
fn set(e: &Element, k: &str, v: &str) {
    let _ = e.set_attribute(k, v);
}
fn clear(e: &Element, k: &str) {
    let _ = e.remove_attribute(k);
}
fn on(t: &EventTarget, name: &str, f: impl FnMut(Event) + 'static) {
    let cb = Closure::<dyn FnMut(Event)>::new(f);
    t.add_event_listener_with_callback_and_bool(name, cb.as_ref().unchecked_ref(), true)
        .unwrap();
    cb.forget()
}
fn each(selector: &str, mut f: impl FnMut(Element)) {
    let nodes = doc().query_selector_all(selector).unwrap();
    for i in 0..nodes.length() {
        if let Some(n) = nodes.item(i) {
            f(n.unchecked_into())
        }
    }
}
fn target(ev: &Event) -> Option<Element> {
    ev.target()?.dyn_into().ok()
}
fn value(sel: &str, val: &str) {
    each(sel, |node| {
        if let Ok(input) = node.dyn_into::<HtmlInputElement>() {
            input.set_value(val)
        }
    });
}
fn note(e: &Element, msg: &str) {
    if e.id() == "transport"
        && e.is_connected()
        && let Some(n) = get("full-note")
    {
        n.set_text_content(Some(msg))
    }
    if let Ok(Some(node)) = e.query_selector("[role=status]") {
        node.set_text_content(Some(msg))
    }
}
async fn post_to(path: &str, body: &str) -> Result<String, JsValue> {
    post_with_headers(path, body).await.map(|(text, _)| text)
}
async fn post_with_headers(path: &str, body: &str) -> Result<(String, web_sys::Headers), JsValue> {
    let init = RequestInit::new();
    init.set_method("POST");
    init.set_body_opt_str(Some(body));
    let headers = web_sys::Headers::new()?;
    headers.set("Content-Type", "application/x-www-form-urlencoded")?;
    init.set_headers(&headers);
    js_sys::Reflect::set(&init, &"keepalive".into(), &JsValue::TRUE)?;
    let response: Response = JsFuture::from(win().fetch_with_str_and_init(path, &init))
        .await?
        .dyn_into()?;
    if response.status() == 409 {
        return Ok(("conflict".into(), response.headers()));
    }
    if !response.ok() {
        return Err(JsValue::NULL);
    }
    let text = JsFuture::from(response.text()?)
        .await?
        .as_string()
        .ok_or(JsValue::NULL)?;
    Ok((text, response.headers()))
}
// Serialize saves per open book. When the network lags, retain the most
// recent unsent position and send it with the returned revision.
fn save(e: &Element, fields: String) {
    if e.has_attribute("data-conflict") || e.has_attribute("data-draining") {
        return;
    }
    if e.has_attribute("data-saving") {
        set(e, "data-pending", &fields);
        return;
    }
    if attr(e, "data-last") == fields {
        return;
    }
    let Some(view) = get("view") else { return };
    let key = attr(&view, "data-csrf");
    let book = attr(e, "data-book");
    set(e, "data-saving", "");
    progress::start_save(e, async move |e| {
        let mut fields = fields;
        let saved = loop {
            let base = attr(&e, "data-base");
            let form = format!("item={book}&csrf={key}&base={base}&{fields}");
            match post_with_headers("/web/position", &form).await {
                Ok((rev, headers))
                    if rev.parse::<u64>().is_ok() && attr(&e, "data-base") == base =>
                {
                    if e.is_connected() {
                        progress::advance(&book, &base, &rev, &headers);
                    }
                    set(&e, "data-base", &rev);
                    set(&e, "data-last", &fields);
                    clear(&e, "data-blocked");
                    note(&e, "Saved");
                    if fields == "op=finish"
                        && e.is_connected()
                        && !e.has_attribute("data-draining")
                        && sound().is_some_and(|a| a.ended())
                    {
                        ratings::after_playback(&e, &book);
                    }
                }
                Ok(_) => {
                    set(&e, "data-conflict", "");
                    note(
                        &e,
                        "Your place changed on another device. Reload to continue from there.",
                    );
                    break false;
                }
                Err(_) => {
                    if e.id() == "reader" {
                        set(&e, "data-dirty", "");
                    }
                    note(
                        &e,
                        "Couldn’t save your place. Check the connection and sign-in.",
                    );
                    break false;
                }
            }
            if !e.has_attribute("data-pending") {
                break true;
            }
            fields = attr(&e, "data-pending");
            clear(&e, "data-pending");
            if fields == attr(&e, "data-last") {
                break true;
            }
        };
        clear(&e, "data-pending");
        clear(&e, "data-saving");
        if e.is_connected()
            && e.has_attribute("data-destination")
            && !e.has_attribute("data-draining")
        {
            let url = attr(&e, "data-destination");
            clear(&e, "data-destination");
            let play = e.has_attribute("data-play-destination");
            clear(&e, "data-play-destination");
            if saved {
                visit_link(url, true, play);
            }
        }
        saved
    })
}
fn sound() -> Option<HtmlMediaElement> {
    get("sound")?.dyn_into().ok()
}
fn remember_audio(finish: bool) {
    let (Some(e), Some(a)) = (get("transport"), sound()) else {
        return;
    };
    if !e.has_attribute("data-played")
        || e.has_attribute("data-switch")
        || e.has_attribute("data-draining")
    {
        return;
    }
    let Some(track) = get(&format!("track-{}", attr(&e, "data-track"))) else {
        return;
    };
    let at = (num(&track, "data-start") + a.current_time()).min(num(&e, "data-length"));
    if finish {
        clear(&e, "data-played");
        save(&e, "op=finish".into())
    } else {
        save(&e, format!("seconds={at}"))
    }
}
fn jump(at: f64, play: bool) {
    let (Some(e), Some(a)) = (get("transport"), sound()) else {
        return;
    };
    if e.has_attribute("data-draining") {
        return;
    }
    let at = at.clamp(0., num(&e, "data-length"));
    let mut i = 0;
    while get(&format!("track-{}", i + 1)).is_some_and(|n| num(&n, "data-start") <= at) {
        i += 1
    }
    let Some(track) = get(&format!("track-{i}")) else {
        return;
    };
    let pos = at - num(&track, "data-start");
    if attr(&e, "data-track") != i.to_string() {
        clear(&e, "data-track-played");
        set(&e, "data-switch", "1");
        set(&e, "data-track", &i.to_string());
        a.set_src(&format!("{}#t={pos:.3}", attr(&track, "data-url")));
        a.load();
    } else {
        a.set_current_time(pos)
    }
    if play {
        let _promise = a.play();
    }
}
fn media(ev: Event) {
    if target(&ev).is_none_or(|e| e.id() != "sound") {
        return;
    }
    let (Some(e), Some(a)) = (get("transport"), sound()) else {
        return;
    };
    if e.has_attribute("data-draining") {
        if !a.paused() {
            let _ = a.pause();
        }
        transport();
        return;
    }
    transport();
    match ev.type_().as_str() {
        "playing" => {
            set(&e, "data-played", "");
            set(&e, "data-track-played", "");
            clear(&e, "data-switch");
        }
        "loadedmetadata" => {
            clear(&e, "data-switch");
            if let Ok(Some(speed)) = e.query_selector(".speed") {
                a.set_playback_rate(
                    speed
                        .unchecked_into::<HtmlSelectElement>()
                        .value()
                        .parse()
                        .unwrap_or(1.),
                )
            }
        }
        // WebKit can emit ended while loading a saved place past a short file.
        // Only a track that actually played may start the next one or finish a book.
        "ended"
            if e.has_attribute("data-track-played")
                && e.has_attribute("data-played")
                && !e.has_attribute("data-switch")
                && a.ended() =>
        {
            if let Some(next) = get(&format!("track-{}", num(&e, "data-track") as u32 + 1)) {
                jump(num(&next, "data-start"), true)
            } else {
                remember_audio(true)
            }
        }
        "seeked" => {
            // A paused scrub can cross a cut (or return from one) without a
            // playing timeupdate. tick also respects manual reading.
            follow::tick();
            if !a.ended() {
                remember_audio(false)
            }
        }
        "pause" if !a.ended() => remember_audio(false),
        "timeupdate" => {
            if !a.paused() {
                follow::tick()
            }
            let now = js_sys::Date::now();
            if !a.paused() && now - num(&e, "data-when") > 12000. {
                set(&e, "data-when", &now.to_string());
                remember_audio(false)
            }
        }
        "error" => note(
            &e,
            "Playback stopped. Check your connection or reopen this book.",
        ),
        _ => {}
    }
}
fn mark_read() {
    let Some(e) = get("reader") else { return };
    if e.has_attribute("data-dirty") && !e.has_attribute("data-draining") {
        clear(&e, "data-dirty");
        save(
            &e,
            format!(
                "spine={}&paragraph={}",
                attr(&e, "data-spine"),
                attr(&e, "data-first")
            ),
        )
    }
}
fn scroll() {
    let Some(e) = get("reader") else { return };
    if e.has_attribute("data-draining")
        || get("bookmarks").is_some_and(|el| el.has_attribute("open"))
    {
        return;
    }
    if let Some(f) = get("follow")
        && !f.has_attribute("data-away")
    {
        if !e.has_attribute("data-scroll")
            || js_sys::Date::now() - num(&f, "data-auto-scroll") < 250.
        {
            return;
        }
        follow::away();
    }
    if !e.has_attribute("data-scroll") {
        return;
    }
    let paras = doc().query_selector_all(".prose p[data-para]").unwrap();
    if paras.length() == 0 {
        return;
    }
    let (mut lo, mut hi) = (0, paras.length());
    while lo < hi {
        let m = (lo + hi) / 2;
        let n: Element = paras.item(m).unwrap().unchecked_into();
        if n.get_bounding_client_rect().bottom() <= 100. {
            lo = m + 1
        } else {
            hi = m
        }
    }
    let para = lo.min(paras.length() - 1).to_string();
    if attr(&e, "data-first") != para {
        set(&e, "data-first", &para);
        page_mark(&e);
        if get("follow").is_some() {
            follow::away();
            return;
        }
        set(&e, "data-dirty", "");
        set(&e, "data-when", &js_sys::Date::now().to_string());
    }
}
fn configure() {
    if let Some(d) = get("finished") {
        let book = attr(&d, "data-book");
        if let Ok(history) = win().history() {
            let _ =
                history.replace_state_with_url(&JsValue::NULL, "", Some(&format!("/book/{book}")));
        }
        ratings::prompt(&book);
    }
    navigation::remember_page();
    appearance::update();
    follow::configure();
    upload::resume();
    typography::restore();
    // Preserve the server-rendered forms (including the no-script inputs)
    // across updates to the saved list. Read Along offers both locations.
    if let Some(actions) = get("mark-actions") {
        for id in ["page-mark", "audio-mark"] {
            if let Some(form) = get(id) {
                let _ = actions.append_child(&form);
            }
        }
    }
    if let (Some(dock), Some(e)) = (get("dock"), get("transport")) {
        if !dock.contains(Some(&e)) {
            let _ = dock.append_child(&e);
        }
        transport();
    }
    if let Some(e) = get("reader") {
        if attr(&e, "data-first") != "0"
            && win().location().hash().unwrap_or_default().is_empty()
            && let Some(p) = get(&format!("p{}", attr(&e, "data-first")))
        {
            p.scroll_into_view()
        }
        if e.has_attribute("data-navigate") {
            set(&e, "data-dirty", "");
            set(&e, "data-when", &js_sys::Date::now().to_string());
        }
        let later = Closure::once_into_js(move || set(&e, "data-scroll", ""));
        let _ =
            win().set_timeout_with_callback_and_timeout_and_arguments_0(later.unchecked_ref(), 240);
    }
    each(".jacket img", |img| {
        let prop = |k: &str| js_sys::Reflect::get(&img, &k.into()).ok();
        if prop("complete") == Some(JsValue::TRUE) && prop("naturalWidth") == Some(0.into()) {
            set(&img, "hidden", "")
        }
    });
}
async fn load_view(
    url: &str,
    old: &Element,
    navigation: bool,
) -> Result<(Document, Element), JsValue> {
    let init = RequestInit::new();
    if navigation {
        // With the player mounted, a real link click uses fetch just like a poll.
        let headers = web_sys::Headers::new()?;
        headers.set("X-Pagehound-Navigation", "1")?;
        init.set_headers(&headers);
    }
    let response: Response = JsFuture::from(win().fetch_with_str_and_init(url, &init))
        .await?
        .dyn_into()?;
    if matches!(response.status(), 401 | 403) {
        return Err(JsValue::TRUE);
    }
    if !response.ok() {
        return Err(JsValue::NULL);
    }
    let text = JsFuture::from(response.text()?)
        .await?
        .as_string()
        .ok_or(JsValue::NULL)?;
    let next =
        web_sys::DomParser::new()?.parse_from_string(&text, web_sys::SupportedType::TextHtml)?;
    if next.query_selector(".signin")?.is_some() {
        return Err(JsValue::TRUE);
    }
    let view = next.get_element_by_id("view").ok_or(JsValue::NULL)?;
    if attr(&view, "data-csrf") != attr(old, "data-csrf") {
        return Err(JsValue::TRUE);
    }
    Ok((next, view))
}
// Only these two URLs carry a mounted player's clock. Times chosen
// explicitly (bookmarks, choice screens) must survive a full navigation.
fn without_clock(url: &str) -> &str {
    if let Some((path, _)) = url.split_once("?via=player&at=") {
        path
    } else if let Some((path, _)) = url.split_once("&at=")
        && path.ends_with("?via=read")
    {
        path
    } else {
        url
    }
}

fn newer_place(player: &Element, live: &Element) -> bool {
    !live.has_attribute("data-saving")
        && !live.has_attribute("data-draining")
        && !live.has_attribute("data-conflict")
        && matches!((attr(player,"data-base").parse::<u64>(), attr(live,"data-base").parse::<u64>()),
            (Ok(next),Ok(old)) if next > old)
}

async fn navigate(url: &str, trip: &Trip) -> Result<(), JsValue> {
    let navigation = trip.route != Route::Turn;
    let history = trip.route == Route::History;
    let play = trip.route == (Route::Link { play: true });
    let push = matches!(trip.route, Route::Link { .. });
    if url == "/library"
        && let Some(reader) = get("reader")
        && reader.has_attribute("data-saving")
    {
        progress::before_library(&reader).await;
        if !trip.current() {
            return Ok(());
        }
    }
    let old = get("view").ok_or(JsValue::NULL)?;
    let mut visible = without_clock(url).to_owned();
    let source = get("transport");
    let (mut next, mut view) = load_view(url, &old, navigation).await?;
    // A checkpoint can be rejected or the pairing changed during fetch.
    // Never attach the discarded clock to a fresh server revision. Fetch
    // the matching passage and player together from the saved position.
    if visible != url
        && old.is_connected()
        && trip.current()
        && !source.as_ref().is_some_and(|live| {
            live.is_connected()
                && !live.has_attribute("data-conflict")
                && (visible.ends_with("?via=read")
                    || next.get_element_by_id("transport").is_some_and(|incoming| {
                        attr(&incoming, "data-book") == attr(live, "data-book")
                            // Reading can advance a paused recording in Keep together.
                            // Load its authoritative time together with its revision.
                            && !(history && sound().is_some_and(|a|a.paused())
                                && newer_place(&incoming,live))
                    }))
        })
    {
        (next, view) = load_view(&visible, &old, navigation).await?;
    }
    if history
        && trip.current()
        && old.is_connected()
        && let (Some(live), Some(incoming)) =
            (get("transport"), next.get_element_by_id("transport"))
        && attr(&incoming, "data-book") != attr(&live, "data-book")
    {
        // The previous recording's controls must never drive the current one.
        visible = format!("/book/{}", attr(&incoming, "data-book"));
        (next, view) = load_view(&visible, &old, true).await?;
    }
    if !trip.current() || !old.is_connected() {
        return Ok(());
    }
    if !navigation
        && (get("bookmarks").is_some_and(|el| el.has_attribute("open"))
            || get("follow").is_none_or(|el| el.has_attribute("data-away"))
            || source.as_ref().is_none_or(|live| {
                !live.is_connected()
                    || next
                        .get_element_by_id("transport")
                        .is_none_or(|p| attr(&p, "data-book") != attr(live, "data-book"))
            }))
    {
        // A Read Along turn started just before the sheet opened. Never
        // replace an in-progress note. The next tick can retry the turn.
        if let Some(f) = get("follow") {
            clear(&f, "data-turn");
        }
        return Ok(());
    }
    // Only a deliberate Listen / Read Along choice may start a recording.
    // A choice screen or an unavailable match has no incoming transport.
    let incoming = next.get_element_by_id("transport");
    let start_audio = play && incoming.is_some();
    if let Some(player) = incoming {
        if let Some(live) = get("transport")
            && attr(&live, "data-book") == attr(&player, "data-book")
            && !(start_audio && live.has_attribute("data-conflict"))
        {
            let playing = sound().is_some_and(|a| !a.paused());
            // Reading in Keep together can commit a new listening place.
            // Adopt its time and revision together, only on a paused return.
            // A follow turn and a live-clock handoff carry a transient time.
            let base = attr(&player, "data-base");
            let resume =
                !playing && !player.has_attribute("data-transient") && newer_place(&player, &live);
            if resume {
                set(&live, "data-base", &base);
                clear(&live, "data-last");
                note(&live, "");
            }
            // An ended audio element replays only its loaded file. The server
            // also treats a pause in the final seconds as a book-level end.
            let replay = start_audio
                && !playing
                && !player.has_attribute("data-transient")
                && !live.has_attribute("data-draining")
                && (sound().is_some_and(|a| a.ended())
                    || (player.has_attribute("data-replay")
                        && base == attr(&live, "data-base")
                        && !live.has_attribute("data-saving")));
            if resume || replay || (!history && player.has_attribute("data-seek")) {
                // Previewing a mapped passage must not overwrite the last played place.
                if !playing {
                    clear(&live, "data-played");
                    clear(&live, "data-track-played");
                }
                let at = if replay && !resume && !player.has_attribute("data-seek") {
                    0.
                } else {
                    num(&player, "data-at")
                };
                jump(at, playing)
            }
            show_wave(&live, &player);
            player.remove()
        } else if !history || get("transport").is_none() {
            // The new transport is inside the incoming view. Keep a different
            // recording mounted until its last position is acknowledged.
            if let (Some(live), Some(audio)) = (get("transport"), sound()) {
                if live.has_attribute("data-draining") {
                    playback_blocked(&live, "Saving your place. Try again in a moment.");
                    return Ok(());
                }
                if live.has_attribute("data-switch") && !live.has_attribute("data-conflict") {
                    playback_blocked(&live, "Track unavailable. Retry or close this player.");
                    return Ok(());
                }
                audio.pause()?;
                remember_audio(false);
                set(&live, "data-draining", "");
                let saved = progress::drained(&live).await;
                clear(&live, "data-draining");
                if !trip.current() || !old.is_connected() || !live.is_connected() {
                    return Ok(());
                }
                // A conflict is a definitive rejection. Keep the other
                // device's position and let the user switch recordings.
                if !saved && !live.has_attribute("data-conflict") {
                    playback_blocked(
                        &live,
                        "Couldn’t save your place. Retry or close this player.",
                    );
                    return Ok(());
                }
                live.remove();
            }
        } else {
            return Err(JsValue::NULL);
        }
    }
    let mounting = get("transport").is_none();
    upload::leave();
    old.replace_with_with_node_1(&view)?;
    if push {
        win()
            .history()?
            .push_state_with_url(&JsValue::NULL, "", Some(&visible))?
    } else if history {
        win()
            .history()?
            .replace_state_with_url(&JsValue::NULL, "", Some(&visible))?;
    }
    doc().set_title(&next.title());
    win().scroll_to_with_x_and_y(0., 0.);
    configure();
    // A new audio element can exhaust its sources in the inert parser
    // document while we await the previous book's final checkpoint.
    if mounting && let Some(audio) = sound() {
        audio.load();
    }
    if history && get("follow").is_some() && sound().is_some_and(|a| a.ready_state() > 0) {
        follow::tick();
    }
    if start_audio
        && let (Some(e), Some(audio)) = (get("transport"), sound())
        && audio.paused()
        && !e.has_attribute("data-draining")
        && !e.has_attribute("data-conflict")
    {
        let result = match audio.play() {
            Ok(promise) => JsFuture::from(promise).await,
            Err(err) => Err(err),
        };
        if let Err(err) = result
            && e.is_connected()
            && audio.paused()
            && js_sys::Reflect::get(&err, &"name".into())
                .ok()
                .and_then(|v| v.as_string())
                .as_deref()
                == Some("NotAllowedError")
        {
            note(&e, "Press Play to start listening.");
        }
    }
    Ok(())
}
fn visit(url: String, push: bool) {
    visit_link(url, push, false)
}
fn visit_link(url: String, push: bool, play: bool) {
    let trip = Trip::begin(if push {
        Route::Link { play }
    } else {
        Route::History
    });
    mark_read();
    if let Some(player) = get("transport") {
        clear(&player, "data-destination");
        if push
            && player.has_attribute("data-saving")
            && sound().is_some_and(|a| a.paused())
            && (url.starts_with("/read/")
                || url.starts_with("/switch/") && url.contains("via=read"))
            && current_recording(&player)
        {
            set(&player, "data-destination", &url);
            return;
        }
    }
    if let Some(reader) = get("reader") {
        clear(&reader, "data-destination");
        clear(&reader, "data-play-destination");
        if push
            && (url.starts_with("/switch/")
                || url.starts_with("/along/")
                || url.starts_with("/book/"))
            && reader.has_attribute("data-saving")
        {
            set(&reader, "data-destination", &url);
            if play {
                set(&reader, "data-play-destination", "");
            }
            return;
        }
    }
    spawn_local(async move {
        if let Err(error) = navigate(&url, &trip).await
            && trip.current()
        {
            navigation::failed(error, &url, trip.route);
        }
    })
}
fn click(ev: Event) {
    let Some(t) = target(&ev) else { return };
    let Ok(m) = ev.dyn_into::<MouseEvent>() else {
        return;
    };
    if m.button() != 0 || m.alt_key() || m.meta_key() || m.shift_key() || m.ctrl_key() {
        return;
    }
    if t.id() == "nav-dismiss" {
        navigation::dismiss();
        return;
    }
    if t.id() == "nav-retry" {
        visit_link(
            attr(&t, "data-url"),
            !t.has_attribute("data-history"),
            t.has_attribute("data-play"),
        );
        return;
    }
    if dialogs::click(&t, &m) || ratings::click(&t, &m) || typography::step(&t) {
        return;
    }
    if let Ok(Some(opener)) = t.closest("[data-show-marks]")
        && let Some(list) = get("bookmarks")
    {
        m.prevent_default();
        dialogs::bookmarks(&list, &opener);
        if let Some(edit) = get(&attr(&opener, "data-mark")) {
            set(&edit, "open", "");
            edit.scroll_into_view();
            if let Ok(Some(input)) = edit.query_selector("input[name=label]") {
                let _ = input.unchecked_into::<HtmlInputElement>().focus();
            }
        }
        return;
    }
    if t.id() == "return-voice" || t.id() == "from-here" {
        follow::resume(t.id() == "from-here");
        return;
    }
    let t = t.closest("button").ok().flatten().unwrap_or(t);
    // The target inside a link can be an SVG, whose className is an
    // SVGAnimatedString rather than a JS string.
    if attr(&t, "class") == "toggle"
        && let Some(a) = sound()
    {
        if get("transport").is_some_and(|e| e.has_attribute("data-draining")) {
            return;
        }
        if a.ended() {
            jump(0., true);
        } else if a.paused() {
            let _promise = a.play();
        } else {
            let _ = a.pause();
        }
        return;
    }
    if attr(&t, "name") == "op"
        && matches!(
            attr(&t, "value").as_str(),
            "bookmark" | "note" | "unmark" | "restore"
        )
    {
        m.prevent_default();
        bookmark(&t);
        return;
    }
    if t.has_attribute("data-keep") {
        if let Some(parent) = t.parent_element()
            && let Ok(Some(input)) = parent.query_selector("input,textarea")
        {
            let _ = js_sys::Reflect::set(&input, &"value".into(), &attr(&t, "data-keep").into());
        }
        return;
    }
    if t.id() == "close-player" {
        remember_audio(false);
        if let Some(a) = sound() {
            let _ = a.pause();
            a.set_src("");
        }
        if let Some(e) = get("transport") {
            e.remove()
        }
        if let Some(m) = get("audio-mark") {
            m.remove()
        }
        root().remove_attribute("data-audio").ok();
        if let Some(r) = get("reader")
            && get("follow").is_some()
        {
            visit(
                format!(
                    "/read/{}?spine={}&paragraph={}",
                    attr(&r, "data-book"),
                    attr(&r, "data-spine"),
                    attr(&r, "data-first")
                ),
                true,
            )
        }
        return;
    }
    if sound().is_none()
        && let Ok(Some(link)) = t.closest("a[href]")
        && navigation::internal(&link)
    {
        m.prevent_default();
        visit_link(
            attr(&link, "href"),
            true,
            link.has_attribute("data-start-voice"),
        );
        return;
    }
    if let (Some(a), Some(e)) = (sound(), get("transport")) {
        if t.has_attribute("data-skip") {
            if let Some(track) = get(&format!("track-{}", attr(&e, "data-track"))) {
                jump(
                    num(&track, "data-start") + a.current_time() + num(&t, "data-skip"),
                    !a.paused(),
                )
            }
            return;
        }
        if let Ok(Some(link)) = t.closest("a[href]") {
            let mut url = attr(&link, "href");
            if link.has_attribute("data-jump") {
                m.prevent_default();
                jump(num(&link, "data-jump"), true);
                return;
            }
            if navigation::internal(&link) {
                m.prevent_default();
                // Read along can open between position saves. Locate the text at the
                // live clock without making the incoming page seek the active player.
                if attr(&link, "data-voice-book") == attr(&e, "data-book")
                    && !e.has_attribute("data-conflict")
                    && !a.ended()
                    && (!a.paused() || get("handoff").is_some())
                    && let Some(at) = follow::current()
                {
                    url.push_str(&format!("?via=player&at={at}"));
                }
                if link.has_attribute("data-read-only")
                    && let Some(r) = get("reader")
                {
                    url = format!(
                        "/read/{}?spine={}&paragraph={}",
                        attr(&r, "data-book"),
                        attr(&r, "data-spine"),
                        attr(&r, "data-first")
                    );
                }
                if link.has_attribute("data-switch-read")
                    && !e.has_attribute("data-conflict")
                    && !a.ended()
                    && let Some(at) = follow::current()
                {
                    url.push_str(&format!("&at={at}"))
                }
                if link.has_attribute("data-read-only")
                    || link.has_attribute("data-switch-read")
                    || url.starts_with("/switch/")
                        && url.ends_with("via=read")
                        && current_recording(&e)
                {
                    let _ = a.pause();
                    remember_audio(false);
                }
                visit_link(url, true, link.has_attribute("data-start-voice"))
            }
        }
    }
}
#[wasm_bindgen(start)]
pub fn start() {
    set(&root(), "data-ready", "");
    configure();
    for ev in [
        "playing",
        "pause",
        "loadedmetadata",
        "timeupdate",
        "ended",
        "seeked",
        "error",
    ] {
        on(&doc(), ev, media)
    }
    dialogs::bind();
    upload::bind();
    on(&doc(), "submit", progress::submit);
    on(&doc(), "click", click);
    on(&doc(), "error", |ev| {
        if let Some(e) = target(&ev)
            && e.tag_name() == "IMG"
        {
            set(&e, "hidden", "")
        }
    });
    on(&doc(), "input", |ev| {
        if let Some(t) = target(&ev) {
            if t.class_name() == "seek" {
                paint_seek(&t);
            } else if t.closest(".typography").ok().flatten().is_some() {
                typography::change(&t);
            }
        }
    });
    on(&doc(), "change", |ev| {
        let Some(t) = target(&ev) else { return };
        if t.closest(".personal-look").ok().flatten().is_some() {
            appearance::changed(&t);
            return;
        }
        if t.class_name() == "seek"
            && let Some(a) = sound()
        {
            let pos = t.unchecked_into::<HtmlInputElement>().value_as_number();
            if pos.is_finite() {
                jump(pos, !a.paused());
            }
            return;
        }
        let Ok(select) = t.dyn_into::<HtmlSelectElement>() else {
            return;
        };
        let id = select.id();
        let v = select.value();
        if matches!(id.as_str(), "mode" | "theme" | "night") {
            appearance::update()
        }
        if matches!(id.as_str(), "kbps" | "channels")
            && let Some(e) = get("estimate")
            && let Some(rate) = get("kbps").and_then(|el| el.dyn_into::<HtmlSelectElement>().ok())
        {
            let kbps = rate.value().parse::<f64>().unwrap_or_else(|_| {
                let mono = get("channels")
                    .and_then(|el| el.dyn_into::<HtmlSelectElement>().ok())
                    .is_some_and(|s| s.value() == "1");
                num(&e, if mono { "data-mono" } else { "data-source" })
            });
            let mb = (num(&e, "data-duration") * kbps / 8000.).ceil();
            e.set_text_content(Some(&format!("About {mb} MB")))
        }
        if select.class_name() == "speed"
            && let Some(audio) = sound()
        {
            audio.set_playback_rate(v.parse().unwrap_or(1.));
            transport();
        }
    });
    let no_dialog = || {
        doc()
            .query_selector("dialog[open]")
            .ok()
            .flatten()
            .is_none()
    };
    // Capture sees scroll events from every element, including dialog contents.
    // Only the document scroll position represents movement through the text.
    on(&win(), "scroll", move |ev| {
        if no_dialog() && ev.target().is_some_and(|t| t.is_instance_of::<Document>()) {
            scroll()
        }
    });
    for event in ["wheel", "touchmove"] {
        on(&win(), event, move |_| {
            if no_dialog() {
                follow::away()
            }
        });
    }
    on(&doc(), "keydown", move |ev| {
        if let Ok(k) = ev.dyn_into::<web_sys::KeyboardEvent>()
            && no_dialog()
            && matches!(
                k.key().as_str(),
                "ArrowDown" | "ArrowUp" | "PageDown" | "PageUp" | "End" | "Home"
            )
        {
            follow::away()
        }
    });
    if let Ok(Some(media)) = win().match_media("(prefers-color-scheme: dark)") {
        on(&media, "change", |_| appearance::update())
    }
    let mut last = js_sys::Date::now();
    let mut refresh = 0.;
    let mut waves = last;
    let timer = Closure::<dyn FnMut()>::new(move || {
        let time = js_sys::Date::now();
        if time - last > 30000. {
            last = time;
            appearance::update();
            appearance::refresh()
        }
        if time - refresh > 5000.
            && !doc().hidden()
            && doc()
                .query_selector("#activity [data-live]")
                .ok()
                .flatten()
                .is_some()
            && doc()
                .query_selector("#activity details[open],#activity dialog[open]")
                .ok()
                .flatten()
                .is_none()
        {
            refresh = time;
            if let Ok(url) = win().location().href() {
                spawn_local(async move {
                    let _ = refresh_panel(&url, "activity").await;
                });
            }
        }
        if time - waves > 10000.
            && !doc().hidden()
            && get("transport").is_some_and(|e| e.has_attribute("data-drawing"))
        {
            waves = time;
            spawn_local(async {
                let _ = refresh_wave().await;
            });
        }
        if let Some(e) = get("reader")
            && js_sys::Date::now() - num(&e, "data-when") > 900.
        {
            mark_read()
        }
    });
    let _ = win().set_interval_with_callback_and_timeout_and_arguments_0(
        timer.as_ref().unchecked_ref(),
        600,
    );
    timer.forget();
    on(&doc(), "visibilitychange", |_| {
        if doc().hidden() {
            remember_audio(false);
            mark_read()
        } else {
            appearance::update();
            appearance::refresh();
        }
    });
    on(&win(), "pagehide", |_| {
        remember_audio(false);
        mark_read()
    });
    on(&win(), "pageshow", |e| {
        if js_sys::Reflect::get(&e, &"persisted".into()) == Ok(JsValue::TRUE) {
            let _ = win().location().reload();
        }
    });
    on(&win(), "popstate", |_| {
        if upload::back() {
            return;
        }
        if let Some(url) = navigation::history_url() {
            visit(url, false)
        }
    });
}
// A mounted player outlives the page that drew it. Give its seek bar the
// waveform from a newer copy, without touching playback or the position.
fn show_wave(live: &Element, fresh: &Element) {
    if fresh.has_attribute("data-drawing") {
        set(live, "data-drawing", "");
    } else {
        clear(live, "data-drawing");
    }
    if let (Ok(Some(old)), Ok(Some(new))) = (
        live.query_selector(".seektrack .bars"),
        fresh.query_selector(".seektrack .bars"),
    ) && let Ok(copy) = new.clone_node_with_deep(true)
    {
        let _ = old.replace_with_with_node_1(&copy);
    }
}
async fn refresh_wave() -> Result<(), JsValue> {
    let player = get("transport").ok_or(JsValue::NULL)?;
    let view = get("view").ok_or(JsValue::NULL)?;
    let url = format!("/listen/{}", attr(&player, "data-book"));
    let (next, _) = load_view(&url, &view, false).await?;
    let fresh = next.get_element_by_id("transport").ok_or(JsValue::NULL)?;
    if !player.is_connected() {
        return Ok(());
    }
    let note = next.get_element_by_id("wave-note");
    if note.is_none() || !fresh.has_attribute("data-drawing") {
        show_wave(&player, &fresh);
    }
    let Some(old) = get("wave-note").filter(|_| view.is_connected()) else {
        return Ok(());
    };
    if let Some(note) = note {
        // Keep the link, which can have focus. Announce only a real change.
        if let (Some(text), Some(new)) = (
            old.query_selector("[role=status]")?,
            note.query_selector("[role=status]")?,
        ) && text.text_content() != new.text_content()
        {
            text.set_text_content(new.text_content().as_deref());
        }
        return Ok(());
    }
    let full = doc().query_selector(".nowplaying .seektrack")?;
    if let Some(track) = &full
        && let (Some(bars), Some(new)) = (
            track.query_selector(".bars")?,
            fresh.query_selector(".seektrack .bars")?,
        )
    {
        bars.replace_with_with_node_1(&new.clone_node_with_deep(true)?)?;
    }
    if old.query_selector(":focus")?.is_some()
        && let Some(seek) = full.and_then(|t| t.query_selector(".seek").ok().flatten())
    {
        dialogs::focus(&seek);
    }
    old.remove();
    Ok(())
}
// Enough to find the same control again after its panel is replaced.
fn control_key(e: &Element) -> String {
    let form = e.closest("form").ok().flatten();
    let hidden = |name: &str| {
        form.as_ref()
            .and_then(|f| {
                f.query_selector(&format!("input[name={name}]"))
                    .ok()
                    .flatten()
            })
            .map(|i| attr(&i, "value"))
            .unwrap_or_default()
    };
    format!(
        "{} {} {} {} {} {} {}",
        e.tag_name(),
        // A cover and a title can link to the same book.
        attr(e, "aria-label"),
        attr(e, "href"),
        attr(e, "value"),
        form.as_ref().map(|f| attr(f, "action")).unwrap_or_default(),
        hidden("item"),
        hidden("key")
    )
}
async fn refresh_panel(url: &str, id: &str) -> Result<(), JsValue> {
    let old = get(id).ok_or(JsValue::NULL)?;
    // When a pair becomes ready /along serves the reader instead of a
    // progress panel. Refresh its status without opening or seeking audio.
    let status = old.get_attribute("data-status-url");
    let url = status.as_deref().unwrap_or(url);
    let res: Response = JsFuture::from(win().fetch_with_str(url))
        .await?
        .dyn_into()?;
    let text = JsFuture::from(res.text()?)
        .await?
        .as_string()
        .ok_or(JsValue::NULL)?;
    replace_panel(&old, &text)
}
fn replace_panel(old: &Element, text: &str) -> Result<(), JsValue> {
    let page =
        web_sys::DomParser::new()?.parse_from_string(text, web_sys::SupportedType::TextHtml)?;
    let el = page.get_element_by_id(&old.id()).ok_or(JsValue::NULL)?;
    if !old.is_connected()
        || attr(
            &page.get_element_by_id("view").ok_or(JsValue::NULL)?,
            "data-csrf",
        ) != attr(&get("view").ok_or(JsValue::NULL)?, "data-csrf")
    {
        return Err(JsValue::NULL);
    }
    if old.id() == "activity" {
        if let Some(url) = old.get_attribute("data-status-url") {
            set(&el, "data-status-url", &url);
        }
        if old.query_selector("dialog[open],details[open]")?.is_some() {
            return Ok(());
        }
        // Keep focus on the existing controls while the counters advance.
        // If the job changed state, replace its actions as well.
        let live = old.query_selector_all("[data-meter]")?;
        let fresh = el.query_selector_all("[data-meter]")?;
        if live.length() > 0
            && live.length() == fresh.length()
            && (0..live.length()).all(|i| {
                let a = live.item(i).unwrap().unchecked_into::<Element>();
                let b = fresh.item(i).unwrap().unchecked_into::<Element>();
                attr(&a, "data-meter") == attr(&b, "data-meter")
            })
        {
            for i in 0..live.length() {
                live.item(i)
                    .unwrap()
                    .unchecked_into::<Element>()
                    .replace_with_with_node_1(&fresh.item(i).unwrap())?;
            }
            return Ok(());
        }
        // The panel itself has focus after a chosen control disappeared.
        if old.matches(":focus")? {
            old.replace_with_with_node_1(&el)?;
            set(&el, "tabindex", "-1");
            dialogs::focus(&el);
            return Ok(());
        }
        if let Some(focused) = old.query_selector(":focus")? {
            let key = control_key(&focused);
            old.replace_with_with_node_1(&el)?;
            let controls = el.query_selector_all("a[href],button,summary")?;
            for i in 0..controls.length() {
                let control = controls.item(i).unwrap().unchecked_into::<Element>();
                if control_key(&control) == key {
                    dialogs::focus(&control);
                    return Ok(());
                }
            }
            set(&el, "tabindex", "-1");
            dialogs::focus(&el);
            return Ok(());
        }
    }
    if old.has_attribute("data-sheet") {
        set(&el, "data-sheet", "")
    }
    if old.has_attribute("open") {
        set(&el, "open", "")
    }
    old.replace_with_with_node_1(&el)?;
    Ok(())
}
fn page_mark(reader: &Element) {
    value(
        "#page-mark input[name=paragraph]",
        &attr(reader, "data-first"),
    );
    if let Some(mark) = get("page-mark")
        && let Ok(Some(location)) = mark.query_selector("small")
    {
        location.set_text_content(Some(&format!(
            "Section {}, paragraph {}",
            num(reader, "data-spine") + 1.,
            num(reader, "data-first") + 1.
        )));
    }
}

fn bookmark(t: &Element) {
    let Some(view) = get("view") else { return };
    let Ok(Some(form)) = t.closest("form") else {
        return;
    };
    let Some(panel) = get("saved-marks") else {
        return;
    };
    if panel.has_attribute("aria-busy") {
        return;
    }
    // Read the clock on activation, including between timeupdate events.
    if form.id() == "audio-mark" {
        let (Some(player), Some(at)) = (get("transport"), follow::current()) else {
            return;
        };
        if player.has_attribute("data-switch") {
            if let Some(status) = get("mark-status") {
                status.set_text_content(Some("Wait for the track to load, then try again."));
            }
            return;
        }
        value(
            "#audio-mark input[name=seconds]",
            &at.min(num(&player, "data-length")).to_string(),
        );
    } else if form.id() == "page-mark"
        && let Some(reader) = get("reader")
    {
        page_mark(&reader);
    }
    set(&panel, "aria-busy", "true");
    let op = attr(t, "value");
    let mut body = format!("op={op}");
    if let Ok(inputs) = form.query_selector_all("input") {
        for i in 0..inputs.length() {
            let el = inputs.item(i).unwrap().unchecked_into::<HtmlInputElement>();
            body.push_str(&format!(
                "&{}={}",
                el.name(),
                String::from(js_sys::encode_uri_component(&el.value()))
            ));
        }
    }
    let item = form
        .query_selector("input[name=item]")
        .ok()
        .flatten()
        .map(|el| attr(&el, "value"))
        .unwrap_or_default();
    let key = form
        .query_selector("input[name=key]")
        .ok()
        .flatten()
        .map(|el| attr(&el, "value"));
    spawn_local(async move {
        let mut target = key.map(|id| format!("mark-{id}")).unwrap_or_default();
        let ok = if op == "bookmark" {
            body.push_str("&inline=true");
            if let Ok(id) = post_to("/web/change", &body).await {
                target = format!("mark-{id}");
                view.is_connected()
                    && panel.is_connected()
                    && refresh_panel(&format!("/book/{item}"), "saved-marks")
                        .await
                        .is_ok()
                    && get(&target).is_some()
            } else {
                false
            }
        } else {
            post_to("/web/change", &body)
                .await
                .is_ok_and(|text| replace_panel(&panel, &text).is_ok())
        };
        clear(&panel, "aria-busy");
        if !view.is_connected() {
            return;
        }
        let open = get("bookmarks").is_some_and(|el| el.has_attribute("open"));
        let Some(note) = get(if open { "mark-status" } else { "feedback" }) else {
            return;
        };
        clear(&note, "hidden");
        note.set_text_content(Some(if ok {
            match op.as_str() {
                "bookmark" => "Bookmark saved. ",
                "note" => "Note saved. ",
                "unmark" => "Bookmark removed. ",
                _ => "Bookmark restored. ",
            }
        } else {
            "Couldn't update bookmarks. Please try again."
        }));
        if ok
            && (!open || op == "bookmark")
            && let Ok(btn) = doc().create_element("button")
        {
            btn.set_text_content(Some(if op == "bookmark" {
                "Add a note"
            } else {
                "View bookmarks"
            }));
            set(&btn, "type", "button");
            set(&btn, "data-show-marks", "");
            if op == "bookmark" {
                set(&btn, "data-mark", &target);
            }
            let _ = note.append_child(&btn);
        } else if ok
            && open
            && let Some(row) = get(&target)
            && let Ok(Some(control)) = row.query_selector("summary,button")
        {
            dialogs::focus(&control);
        }
        if open {
            return;
        }
        let stamp = js_sys::Date::now().to_string();
        set(&note, "data-stamp", &stamp);
        let later = Closure::once_into_js(move || {
            if attr(&note, "data-stamp") == stamp {
                set(&note, "hidden", "")
            }
        });
        let _ = win()
            .set_timeout_with_callback_and_timeout_and_arguments_0(later.unchecked_ref(), 6000);
    });
}
fn stamp(seconds: f64) -> String {
    let t = seconds.max(0.) as u64;
    if t >= 3600 {
        format!("{}:{:02}:{:02}", t / 3600, t / 60 % 60, t % 60)
    } else {
        format!("{}:{:02}", t / 60, t % 60)
    }
}
fn paint_seek(el: &Element) {
    let input = el.unchecked_ref::<HtmlInputElement>();
    let seconds = input.value_as_number();
    let fraction = (seconds / num(el, "max")).clamp(0., 1.);
    if let Some(track) = el.parent_element() {
        let _ = track
            .unchecked_ref::<web_sys::HtmlElement>()
            .style()
            .set_property("--played", &format!("{:.3}%", fraction * 100.));
    }
    set(el, "aria-valuetext", &stamp(seconds));
}
fn current_recording(player: &Element) -> bool {
    let book = attr(player, "data-book");
    get("follow").is_some()
        || doc()
            .query_selector(".detail")
            .ok()
            .flatten()
            .is_some_and(|d| attr(&d, "data-edition") == book || attr(&d, "data-companion") == book)
        || doc()
            .query_selector(".modes [data-voice-book]")
            .ok()
            .flatten()
            .is_some_and(|link| attr(&link, "data-voice-book") == book)
}

fn playback_blocked(player: &Element, message: &str) {
    set(player, "data-blocked", "");
    note(player, message);
    transport();
}

fn transport() {
    let (Some(a), Some(e), Some(at)) = (sound(), get("transport"), follow::current()) else {
        return;
    };
    if let Some(dock) = get("dock") {
        let inside_book =
            get("reader").is_some() || doc().query_selector(".detail").ok().flatten().is_some();
        if a.paused() && inside_book && !current_recording(&e) && !e.has_attribute("data-blocked") {
            set(&dock, "hidden", "");
        } else {
            clear(&dock, "hidden");
        }
    }
    if e.has_attribute("data-switch") {
        return;
    }
    let total = num(&e, "data-length");
    let playing = !a.paused();
    each("button.toggle", |btn| {
        set(&btn, "aria-label", if playing { "Pause" } else { "Play" });
        if let Ok(Some(icon)) = btn.query_selector("path") {
            set(
                &icon,
                "d",
                if playing {
                    "M5 3h5v18H5zM14 3h5v18h-5z"
                } else {
                    "M6 3v18l15-9z"
                },
            )
        }
    });
    each(".seek", |n| {
        if !n.matches(":active").unwrap_or(false) {
            n.unchecked_ref::<HtmlInputElement>()
                .set_value(&at.to_string());
            paint_seek(&n);
        }
    });
    each("time.elapsed", |n| n.set_text_content(Some(&stamp(at))));
    each("time.left", |n| {
        n.set_text_content(Some(&format!("−{}", stamp(total - at))))
    });
    each(".speed", |n| {
        n.unchecked_into::<HtmlSelectElement>()
            .set_value(&a.playback_rate().to_string())
    });
    each(".chapter", |n| {
        if num(&n, "data-jump") <= at && at < num(&n, "data-end") {
            set(&n, "aria-current", "true");
            if let Some(title) = get("chapter-title") {
                title.set_text_content(Some(&attr(&n, "data-name")))
            }
        } else {
            clear(&n, "aria-current")
        }
    });
    if let Some(mark) = get("audio-mark")
        && let Ok(Some(time)) = mark.query_selector("time")
    {
        time.set_text_content(Some(&stamp(at)));
    }
}
