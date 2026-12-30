//! Progressive enhancement for the server-rendered reader and audio player.
#![cfg(target_arch = "wasm32")]
mod appearance;
mod dialogs;
mod follow;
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
        && let Some(n) = get("full-note")
    {
        n.set_text_content(Some(msg))
    }
    if let Ok(Some(node)) = e.query_selector("[role=status]") {
        node.set_text_content(Some(msg))
    }
}
async fn post_to(path: &str, body: &str) -> Result<String, JsValue> {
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
        return Ok("conflict".into());
    }
    if !response.ok() {
        return Err(JsValue::NULL);
    }
    JsFuture::from(response.text()?)
        .await?
        .as_string()
        .ok_or(JsValue::NULL)
}
// Serialize saves per open book. When the network lags, retain the most
// recent unsent position and send it with the returned revision.
fn save(e: &Element, fields: String) {
    if e.has_attribute("data-conflict") {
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
    let e = e.clone();
    let book = attr(&e, "data-book");
    set(&e, "data-saving", "");
    spawn_local(async move {
        let mut fields = fields;
        loop {
            let base = attr(&e, "data-base");
            let form = format!("item={book}&csrf={key}&base={base}&{fields}");
            match post_to("/web/position", &form).await {
                Ok(rev) if rev.parse::<u64>().is_ok() => {
                    set(&e, "data-base", &rev);
                    set(&e, "data-last", &fields);
                    value(
                        &format!("form:has(input[name=item][value=\"{book}\"]) input[name=base]"),
                        &rev,
                    );
                    note(&e, "Saved");
                    if fields == "op=finish"
                        && e.is_connected()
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
                    break;
                }
                Err(_) => {
                    if e.id() == "reader" {
                        set(&e, "data-dirty", "");
                    }
                    note(
                        &e,
                        "Couldn’t save your place. Check the connection and sign-in.",
                    );
                    break;
                }
            }
            if !e.has_attribute("data-pending") {
                break;
            }
            fields = attr(&e, "data-pending");
            clear(&e, "data-pending");
            if fields == attr(&e, "data-last") {
                break;
            }
        }
        clear(&e, "data-pending");
        clear(&e, "data-saving");
        if e.is_connected() && e.has_attribute("data-destination") {
            let url = attr(&e, "data-destination");
            clear(&e, "data-destination");
            if !e.has_attribute("data-conflict") && !e.has_attribute("data-dirty") {
                visit(url, true);
            }
        }
    })
}
fn sound() -> Option<HtmlMediaElement> {
    get("sound")?.dyn_into().ok()
}
fn remember_audio(finish: bool) {
    let (Some(e), Some(a)) = (get("transport"), sound()) else {
        return;
    };
    if !e.has_attribute("data-played") || e.has_attribute("data-switch") {
        return;
    }
    let Some(track) = get(&format!("track-{}", attr(&e, "data-track"))) else {
        return;
    };
    let at = (num(&track, "data-start") + a.current_time()).min(num(&e, "data-length"));
    value("#audio-mark input[name=seconds]", &at.to_string());
    if finish {
        clear(&e, "data-played");
        save(&e, "op=finish".into())
    } else {
        save(&e, format!("seconds={at:.3}"))
    }
}
fn jump(at: f64, play: bool) {
    let (Some(e), Some(a)) = (get("transport"), sound()) else {
        return;
    };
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
            if let Some(t) = get(&format!("track-{}", attr(&e, "data-track"))) {
                value(
                    "#audio-mark input[name=seconds]",
                    &(num(&t, "data-start") + a.current_time()).to_string(),
                );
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
    if e.has_attribute("data-dirty") {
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
    if get("bookmarks").is_some_and(|el| el.has_attribute("open")) {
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
        value("#reader input[name=paragraph]", &para);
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
    appearance::update();
    follow::configure();
    upload::resume();
    typography::restore();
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
    if !response.ok() {
        return Err(JsValue::NULL);
    }
    let text = JsFuture::from(response.text()?)
        .await?
        .as_string()
        .ok_or(JsValue::NULL)?;
    let next =
        web_sys::DomParser::new()?.parse_from_string(&text, web_sys::SupportedType::TextHtml)?;
    let view = next.get_element_by_id("view").ok_or(JsValue::NULL)?;
    if attr(&view, "data-csrf") != attr(old, "data-csrf") {
        return Err(JsValue::NULL);
    }
    Ok((next, view))
}
async fn navigate(url: &str, push: bool, navigation: bool) -> Result<(), JsValue> {
    let old = get("view").ok_or(JsValue::NULL)?;
    let (next, view) = load_view(url, &old, navigation).await?;
    if !old.is_connected() {
        return Ok(());
    }
    if let Some(player) = next.get_element_by_id("transport") {
        if let Some(live) = get("transport")
            && attr(&live, "data-book") == attr(&player, "data-book")
        {
            let playing = sound().is_some_and(|a| !a.paused());
            // Reading in Keep together can commit a new listening place.
            // Adopt its time and revision together, only on a paused return.
            // A follow turn and a live-clock handoff carry a transient time.
            let base = attr(&player, "data-base");
            let resume = !playing
                && !live.has_attribute("data-saving")
                && !live.has_attribute("data-conflict")
                && !player.has_attribute("data-transient")
                && matches!((base.parse::<u64>(), attr(&live,"data-base").parse::<u64>()),
                    (Ok(next),Ok(old)) if next > old);
            if resume {
                set(&live, "data-base", &base);
                clear(&live, "data-last");
                note(&live, "");
            }
            if resume || player.has_attribute("data-seek") {
                // Previewing a mapped passage must not overwrite the last played place.
                if !playing {
                    clear(&live, "data-played");
                    clear(&live, "data-track-played");
                }
                jump(num(&player, "data-at"), playing)
            }
            player.remove()
        } else {
            return Err(JsValue::NULL);
        }
    }
    upload::leave();
    old.replace_with_with_node_1(&view)?;
    if push {
        let visible = url
            .split_once("?via=player&at=")
            .map_or(url, |(path, _)| path);
        win()
            .history()?
            .push_state_with_url(&JsValue::NULL, "", Some(visible))?
    }
    doc().set_title(&next.title());
    win().scroll_to_with_x_and_y(0., 0.);
    configure();
    Ok(())
}
fn visit(url: String, push: bool) {
    mark_read();
    if let Some(reader) = get("reader") {
        clear(&reader, "data-destination");
        if push
            && (url.starts_with("/switch/") || url.starts_with("/along/"))
            && reader.has_attribute("data-saving")
        {
            set(&reader, "data-destination", &url);
            return;
        }
    }
    if push && sound().is_none() {
        let _ = win().location().assign(&url);
        return;
    }
    spawn_local(async move {
        if navigate(&url, push, true).await.is_err() {
            let _ = win().location().assign(&url);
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
    if dialogs::click(&t, &m) || ratings::click(&t, &m) || typography::step(&t) {
        return;
    }
    if t.id() == "open-marks"
        && let Some(list) = get("bookmarks")
    {
        dialogs::bookmarks(&list, &t);

        if let Some(edit) = get(&attr(&t, "data-mark")) {
            set(&edit, "open", "");
            edit.scroll_into_view();
            if let Ok(Some(input)) = edit.query_selector("input[name=label]") {
                let _ = input.unchecked_into::<HtmlInputElement>().focus();
            }
        }
        return;
    }
    if let Ok(Some(opener)) = t.closest("[data-show-marks]")
        && let Some(el) = get("bookmarks")
    {
        m.prevent_default();
        dialogs::bookmarks(&el, &opener);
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
        if a.paused() {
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
        && let Ok(Some(link)) = t.closest(".readerlinks a[href]")
    {
        m.prevent_default();
        visit(attr(&link, "href"), true);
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
            if url.starts_with('/')
                && !url.starts_with("//")
                && !link.has_attribute("download")
                && !url.starts_with("/web/")
                && !matches!(url.as_str(), "/connect" | "/privacy")
            {
                m.prevent_default();
                // Read along can open between position saves. Locate the text at the
                // live clock without making the incoming page seek the active player.
                if attr(&link, "data-voice-book") == attr(&e, "data-book")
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
                    && let Some(at) = follow::current()
                {
                    url.push_str(&format!("&at={at}"))
                }
                if link.has_attribute("data-read-only")
                    || link.has_attribute("data-switch-read")
                    || url.starts_with("/switch/") && url.ends_with("via=read")
                {
                    let _ = a.pause();
                    remember_audio(false);
                }
                visit(url, true)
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
        if let Ok(url) = win().location().href() {
            visit(url, false)
        }
    });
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
        if old.query_selector(":focus")?.is_some() {
            old.replace_with_with_node_1(&el)?;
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
fn bookmark(t: &Element) {
    let Some(view) = get("view") else { return };
    let Ok(Some(form)) = t.closest("form") else {
        return;
    };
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
    let Some(panel) = get("bookmarks") else {
        return;
    };
    let item = form
        .query_selector("input[name=item]")
        .ok()
        .flatten()
        .map(|el| attr(&el, "value"))
        .unwrap_or_default();
    spawn_local(async move {
        let mut target = String::new();
        let ok = if op == "bookmark" {
            body.push_str("&inline=true");
            if let Ok(id) = post_to("/web/change", &body).await {
                target = format!("mark-{id}");
                view.is_connected()
                    && panel.is_connected()
                    && refresh_panel(&format!("/book/{item}"), "bookmarks")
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
        if !view.is_connected() {
            return;
        }
        let Some(note) = get("feedback") else { return };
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
        if ok && let Ok(btn) = doc().create_element("button") {
            btn.set_text_content(Some(if op == "bookmark" {
                "Add a note"
            } else {
                "View bookmarks"
            }));
            set(&btn, "id", "open-marks");
            set(&btn, "data-mark", &target);
            let _ = note.append_child(&btn);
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
fn transport() {
    let (Some(a), Some(e), Some(at)) = (sound(), get("transport"), follow::current()) else {
        return;
    };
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
    value("#audio-mark input[name=seconds]", &at.to_string());
}
