use super::*;
use std::cell::RefCell;
thread_local! {
    static RANGES:RefCell<Vec<[i64;4]>>=const{RefCell::new(Vec::new())};
}
pub(super) fn configure() {
    RANGES.with(|r| {
        *r.borrow_mut() = get("follow")
            .and_then(|el| serde_json::from_str(&attr(&el, "data-match")).ok())
            .unwrap_or_default()
    });
    if get("follow").is_some_and(|f| f.has_attribute("data-away")) {
        away()
    }
}
pub(super) fn current() -> Option<f64> {
    let e = get("transport")?;
    let track = get(&format!("track-{}", attr(&e, "data-track")))?;
    Some(num(&track, "data-start") + sound()?.current_time())
}
fn here() -> Option<f64> {
    let reader = get("reader")?;
    let part = num(&reader, "data-spine") as i64;
    let para = num(&reader, "data-first") as i64;
    RANGES.with(|r| {
        r.borrow()
            .iter()
            .find(|v| v[2] == part && v[3] == para)
            .map(|v| v[0] as f64 / 1000.)
    })
}
pub(super) fn away() {
    if let Some(f) = get("follow") {
        set(&f, "data-away", "");
        if let Some(btn) = get("return-voice") {
            clear(&btn, "hidden")
        }
        if let Some(btn) = get("from-here") {
            if here().is_some() {
                clear(&btn, "hidden")
            } else {
                set(&btn, "hidden", "")
            }
        }
    }
}
pub(super) fn resume(from_page: bool) {
    if let Some(f) = get("follow") {
        if from_page && let Some(at) = here() {
            jump(at, true)
        }
        clear(&f, "data-away");
        clear(&f, "data-current");
        for name in ["return-voice", "from-here"] {
            if let Some(btn) = get(name) {
                set(&btn, "hidden", "")
            }
        }
        tick()
    }
}
pub(super) fn tick() {
    let (Some(f), Some(at), Some(reader)) = (get("follow"), current(), get("reader")) else {
        return;
    };
    if f.has_attribute("data-away") || f.has_attribute("data-turn") {
        return;
    }
    let ms = (at * 1000.).round() as i64;
    let point = RANGES.with(|r| {
        let ranges = r.borrow();
        let idx = ranges.partition_point(|v| v[0] <= ms);
        idx.checked_sub(1)
            .and_then(|i| ranges.get(i))
            .copied()
            .filter(|v| ms <= v[1])
    });
    let Some([_, _, part, para]) = point else {
        if let Some(e) = get("gap") {
            let later = RANGES.with(|r| r.borrow().last().is_some_and(|last| ms < last[0]));
            e.set_text_content(Some(if later {
                "Waiting for the next matched passage"
            } else {
                "No matching text for the remaining audio"
            }))
        }
        each("[data-voice]", |e| clear(&e, "data-voice"));
        clear(&f, "data-current");
        return;
    };
    if let Some(e) = get("gap") {
        e.set_text_content(None)
    }
    if part.to_string() != attr(&reader, "data-spine") {
        if !navigation::turning_allowed()
            || get("bookmarks").is_some_and(|el| el.has_attribute("open"))
        {
            return;
        }
        set(&f, "data-turn", "");
        let url = format!(
            "/along/{}?at={at}&spine={part}&paragraph={para}",
            attr(&reader, "data-book")
        );
        let trip = Trip::begin(Route::Turn);
        spawn_local(async move {
            let result = navigate(&url, &trip).await;
            clear(&f, "data-turn");
            if let Err(error) = result
                && trip.current()
                && f.is_connected()
            {
                if error == JsValue::TRUE {
                    navigation::failed(error, &url, trip.route);
                    return;
                }
                away();
                if let Some(e) = get("gap") {
                    e.set_text_content(Some("Couldn’t turn the page. Try again."))
                }
            }
        });
        return;
    }
    if attr(&f, "data-current") == para.to_string() {
        return;
    }
    if let Some(p) = get(&format!("p{para}")) {
        set(&f, "data-current", &para.to_string());
        each("[data-voice]", |e| clear(&e, "data-voice"));
        set(&p, "data-voice", "");
        set(&reader, "data-first", &para.to_string());
        page_mark(&reader);
        let rect = p.get_bounding_client_rect();
        if rect.top() < 110.
            || rect.bottom()
                > win()
                    .inner_height()
                    .ok()
                    .and_then(|v| v.as_f64())
                    .unwrap_or(900.)
                    - 180.
        {
            set(&f, "data-auto-scroll", &js_sys::Date::now().to_string());
            p.scroll_into_view();
        }
    }
}
