//! Manual changes use the original server form. Only a receipt for a write
//! made by this reader or player may advance the form's expected revisions.
use super::*;
use web_sys::{HtmlElement, HtmlFormElement};

fn input(form: &Element, name: &str) -> Option<HtmlInputElement> {
    form.query_selector(&format!("input[name={name}]"))
        .ok()??
        .dyn_into()
        .ok()
}

pub(super) fn advance(book: &str, base: &str, rev: &str, headers: &web_sys::Headers) {
    let header = |name| headers.get(name).ok().flatten();
    let companion = header("X-Pagehound-Companion");
    let previous = header("X-Pagehound-Companion-Previous");
    let next = header("X-Pagehound-Companion-Base");
    let finished = header("X-Pagehound-Finished");
    let mate_finished = header("X-Pagehound-Companion-Finished");
    each("form[data-progress]", |form| {
        let Some(item) = input(&form, "item") else {
            return;
        };
        let other = input(&form, "other").map(|field| field.value());
        let (own, paired, mate) = if item.value() == book {
            ("base", "other_base", other)
        } else if other.as_deref() == Some(book) {
            ("other_base", "base", Some(item.value()))
        } else {
            return;
        };
        let update_status = |field: &str, status: &Option<String>| {
            if let Some(value) = status
                && form.has_attribute("data-mark")
            {
                set(
                    &form,
                    if field == "base" {
                        "data-finished"
                    } else {
                        "data-other-finished"
                    },
                    value,
                );
            }
        };
        if let Some(field) = input(&form, own)
            && field.value() == base
        {
            field.set_value(rev);
            update_status(own, &finished);
        }
        if let (Some(id), Some(old), Some(new)) = (&companion, &previous, &next)
            && mate.as_ref() == Some(id)
            && matches!((old.parse::<u64>(), new.parse::<u64>()), (Ok(a), Ok(b)) if b > a)
            && let Some(field) = input(&form, paired)
            && field.value() == *old
        {
            field.set_value(new);
            update_status(paired, &mate_finished);
        }
        // Keep the submitted action and scope stable while a final
        // checkpoint updates the form's expected revisions.
        if !form.has_attribute("aria-busy") {
            refresh_mark(&form);
        }
    })
}

fn refresh_mark(form: &Element) {
    if let Some(prefix) = form.get_attribute("data-mark")
        && let Ok(Some(button)) = form.query_selector("button[name=op]")
    {
        let done = attr(form, "data-finished") == "true";
        let both = input(form, "both").is_some_and(|f| f.value() == "true");
        if both && done != (attr(form, "data-other-finished") == "true") {
            set(form, "hidden", "");
        } else {
            clear(form, "hidden");
        }
        let (action, label) = if done {
            ("unfinished", "unfinished")
        } else {
            ("finish", "finished")
        };
        set(&button, "value", action);
        button.set_text_content(Some(&format!("{prefix} {label}")));
    }
}

// The promise spans the entire coalescing queue, including saves started
// before the user clicked. A failed checkpoint must veto the manual change.
const SAVE: &str = "pagehoundSave";
pub(super) fn start_save(owner: &Element, save: impl AsyncFnOnce(Element) -> bool + 'static) {
    let el = owner.clone();
    let done =
        wasm_bindgen_futures::future_to_promise(async move { Ok(JsValue::from(save(el).await)) });
    let _ = js_sys::Reflect::set(owner, &SAVE.into(), &done);
}

// Give a final keepalive write time to reach the library view, without
// trapping the reader on a slow or disconnected network.
pub(super) async fn before_library(reader: &Element) {
    let Ok(done) = js_sys::Reflect::get(reader, &SAVE.into()) else {
        return;
    };
    let limit = js_sys::Promise::new(&mut |resolve, _| {
        if win()
            .set_timeout_with_callback_and_timeout_and_arguments_0(&resolve, 350)
            .is_err()
        {
            let _ = resolve.call0(&JsValue::NULL);
        }
    });
    let _ = JsFuture::from(js_sys::Promise::race(&js_sys::Array::of2(&done, &limit))).await;
}

pub(super) async fn drained(el: &Element) -> bool {
    // The second queue may have completed (or failed) while waiting for
    // the first. Check the result even if data-saving was already cleared.
    let Ok(done) = js_sys::Reflect::get(el, &SAVE.into()) else {
        return false;
    };
    (done.is_undefined()
        || JsFuture::from(js_sys::Promise::resolve(&done)).await == Ok(JsValue::TRUE))
        && !el.has_attribute("data-saving")
        && !el.has_attribute("data-conflict")
        && !el.has_attribute("data-dirty")
}

fn failed(form: &Element, message: &str) {
    clear(form, "aria-busy");
    if let Ok(alert) = doc().create_element("p") {
        set(&alert, "role", "alert");
        alert.set_text_content(Some(message));
        let _ = form.append_child(&alert);
    }
}

pub(super) fn submit(ev: Event) {
    let Some(form) = target(&ev).filter(|f| f.has_attribute("data-progress")) else {
        return;
    };
    if form.has_attribute("data-submit-once") {
        clear(&form, "data-submit-once");
        return;
    }
    if doc()
        .query_selector("form[data-progress][aria-busy]")
        .ok()
        .flatten()
        .is_some()
    {
        ev.prevent_default();
        return;
    }
    let affected = |el: &Element| {
        let id = attr(el, "data-book");
        ["item", "other"]
            .iter()
            .any(|name| input(&form, name).is_some_and(|field| field.value() == id))
    };
    let player = get("transport").filter(affected);
    let reader = get("reader").filter(affected);
    if player.is_none() && reader.is_none() {
        return;
    }
    ev.prevent_default();
    if let Ok(Some(alert)) = form.query_selector("[role=alert]") {
        alert.remove();
    }
    let submitter = js_sys::Reflect::get(&ev, &"submitter".into())
        .ok()
        .and_then(|v| v.dyn_into::<HtmlElement>().ok())
        .or_else(|| {
            form.query_selector("button[name=op]")
                .ok()??
                .dyn_into()
                .ok()
        });
    let Some(button) = submitter else { return };
    let requested = attr(&button, "value");
    if let Some(player) = &player {
        let Some(a) = sound() else { return };
        if a.pause().is_err() || player.has_attribute("data-switch") {
            failed(&form, "Wait for the track to load, then try again.");
            return;
        }
        let end = a.ended()
            && player.has_attribute("data-track-played")
            && get(&format!("track-{}", num(player, "data-track") as u32 + 1)).is_none();
        remember_audio(end);
    }
    if reader.is_some() {
        mark_read();
    }
    let sources: Vec<_> = player.into_iter().chain(reader).collect();
    set(&form, "aria-busy", "true");
    for el in &sources {
        clear(el, "data-destination");
        set(el, "data-draining", "");
    }
    spawn_local(async move {
        let mut saved = true;
        for el in &sources {
            saved &= drained(el).await;
        }
        // A final checkpoint can itself complete a book. Never let that
        // receipt reverse the action the reader actually pressed.
        // A partial finish still submits the original request for both.
        // The server checks both revisions and leaves an already finished
        // edition (including its natural replay behavior) untouched.
        let desired = if requested == "finish" {
            "true"
        } else {
            "false"
        };
        let satisfied = form.has_attribute("data-mark")
            && attr(&form, "data-finished") == desired
            && (!input(&form, "both").is_some_and(|f| f.value() == "true")
                || attr(&form, "data-other-finished") == desired);
        if saved
            && !satisfied
            && form.is_connected()
            && button.is_connected()
            && sources.iter().all(|e| e.is_connected())
        {
            // Keep the affected controls frozen through pagehide. The POST
            // handles stale forms, redirects and the rating prompt normally.
            set(&form, "data-submit-once", "");
            if form
                .unchecked_ref::<HtmlFormElement>()
                .request_submit_with_submitter(Some(&button))
                .is_ok()
            {
                return;
            }
            clear(&form, "data-submit-once");
        }
        for el in &sources {
            clear(el, "data-draining");
        }
        if saved && satisfied {
            clear(&form, "aria-busy");
            refresh_mark(&form);
            return;
        }
        let message = if sources.iter().any(|el| el.has_attribute("data-conflict")) {
            "Your place changed on another device. Reload this book to review it."
        } else {
            "Couldn’t save your place. Check your connection and try again."
        };
        failed(&form, message);
    });
}
