//! Keep the mounted player across browsing and history navigation.
//! A user action supersedes pending links and automatic Read Along turns.
use super::*;
use std::cell::Cell;

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Route {
    Link { play: bool },
    History,
    Turn,
}

thread_local! {
    static LAST: Cell<u32> = const { Cell::new(0) };
    static BUSY: Cell<bool> = const { Cell::new(false) };
}

pub(super) struct Trip {
    pub route: Route,
    id: u32,
}

impl Trip {
    pub fn begin(route: Route) -> Self {
        if route != Route::Turn
            && let Some(error) = get("nav-error")
        {
            error.remove();
        }
        let id = LAST.get().wrapping_add(1);
        LAST.set(id);
        BUSY.set(true);
        Self { route, id }
    }
    pub fn current(&self) -> bool {
        self.id == LAST.get()
    }
}

impl Drop for Trip {
    fn drop(&mut self) {
        if self.current() {
            BUSY.set(false);
        }
    }
}

pub(super) fn turning_allowed() -> bool {
    !get("nav-retry").is_some_and(|b| b.has_attribute("data-history"))
        && !BUSY.get()
        && !["reader", "transport"]
            .iter()
            .any(|id| get(id).is_some_and(|e| e.has_attribute("data-destination")))
}

pub(super) fn internal(link: &Element) -> bool {
    let url = attr(link, "href");
    url.starts_with('/')
        && !url.starts_with("//")
        && (!url.contains('#') || sound().is_some())
        && !link.has_attribute("download")
        && matches!(attr(link, "target").as_str(), "" | "_self")
        && !url.starts_with("/web/")
        && (sound().is_some() || !url.starts_with("/admin"))
        && !matches!(url.as_str(), "/connect" | "/privacy")
}

// Use the browser's entry index when available. App-local counters would
// miss entries made by fragment links and the upload review dialog.
fn entry_index() -> Option<i32> {
    let mut value: JsValue = win().into();
    for key in ["navigation", "currentEntry", "index"] {
        value = js_sys::Reflect::get(&value, &key.into()).ok()?;
    }
    value.as_f64().filter(|n| *n >= 0.).map(|n| n as i32)
}

pub(super) fn remember_page() {
    let location = win().location();
    if let (Ok(path), Ok(query)) = (location.pathname(), location.search()) {
        set(&root(), "data-page", &format!("{path}{query}"));
        if let Some(index) = entry_index() {
            set(&root(), "data-page-index", &index.to_string());
        } else {
            clear(&root(), "data-page-index");
        }
        // A history entry can use a live clock only for its own recording.
        if path.starts_with("/along/")
            && get("follow").is_some()
            && let (Some(live), Ok(history)) = (get("transport"), win().history())
        {
            let _ = history.replace_state_with_url(&attr(&live, "data-book").into(), "", None);
        }
    }
}

// Opening an old history entry must not replay the original seek.
pub(super) fn history_url() -> Option<String> {
    let location = win().location();
    let path = location.pathname().ok()?;
    let query = location.search().ok()?;
    // Fragment-only history (chapter links and bookmarks) stays native.
    if attr(&root(), "data-page") == format!("{path}{query}")
        && !BUSY.get()
        && get("nav-error").is_none()
    {
        return None;
    }
    if let Some(ebook) = path.strip_prefix("/along/")
        && let Some(live) = get("transport")
        && let Some(previous) = win().history().ok()?.state().ok()?.as_string()
    {
        if previous != attr(&live, "data-book") {
            return Some(format!("/book/{ebook}"));
        }
        if !live.has_attribute("data-conflict")
            && let Some(at) = follow::current()
        {
            return Some(format!("{path}?via=player&at={at}"));
        }
    }
    if path.starts_with("/listen/") || path.starts_with("/along/") {
        return Some(path);
    }
    Some(without_clock(&format!("{path}{query}")).to_string())
}

pub(super) fn dismiss() {
    let traversed = get("nav-retry").is_some_and(|b| b.has_attribute("data-history"));
    if let Some(error) = get("nav-error") {
        error.remove();
    }
    // Undo the traversal without replacing the failed destination. A second
    // Back must still return to the library even if the first request failed.
    if traversed && let Ok(history) = win().history() {
        if let (Ok(shown), Some(now)) = (
            attr(&root(), "data-page-index").parse::<i32>(),
            entry_index(),
        ) && shown != now
            && history.go_with_delta(shown - now).is_ok()
        {
            return;
        }
        let _ = history.push_state_with_url(&JsValue::NULL, "", Some(&attr(&root(), "data-page")));
        remember_page();
    }
    follow::tick();
}

pub(super) fn failed(error: JsValue, url: &str, route: Route) {
    let url = without_clock(url);
    if error == JsValue::TRUE {
        if let Some(audio) = sound() {
            let _ = audio.pause();
            audio.set_src("");
        }
        for id in ["dock", "view", "nav-error"] {
            if let Some(el) = get(id) {
                el.remove();
            }
        }
        let _ = win().location().replace(url);
        return;
    }
    if sound().is_none() {
        let loc = win().location();
        let _ = if route == Route::History {
            loc.replace(url)
        } else {
            loc.assign(url)
        };
        return;
    }
    // Keep Retry outside the replaceable chapter so narration can continue.
    if let (Some(shell), Ok(alert), Ok(button), Ok(dismiss)) = (
        get("view").and_then(|v| v.parent_element()),
        doc().create_element("div"),
        doc().create_element("button"),
        doc().create_element("button"),
    ) {
        set(&alert, "id", "nav-error");
        set(&alert, "role", "alert");
        alert.set_text_content(Some("Couldn’t open page."));
        button.set_text_content(Some("Retry"));
        set(&button, "id", "nav-retry");
        set(&button, "data-url", url);
        if route == Route::History {
            set(&button, "data-history", "");
        }
        if route == (Route::Link { play: true }) {
            set(&button, "data-play", "");
        }
        let _ = alert.append_child(&button);
        set(&dismiss, "id", "nav-dismiss");
        set(&dismiss, "aria-label", "Dismiss");
        dismiss.set_text_content(Some("×"));
        let _ = alert.append_child(&dismiss);
        let _ = shell.append_child(&alert);
    }
}
