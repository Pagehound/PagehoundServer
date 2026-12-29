use super::*;

pub(super) fn prompt(book: &str) {
    if let Some(d) = get("finished")
        && attr(&d, "data-book") == book
        && doc()
            .query_selector("dialog[open]")
            .ok()
            .flatten()
            .is_none()
    {
        let _ = d.unchecked_ref::<web_sys::HtmlDialogElement>().show_modal();
    }
}

// The mini player outlives the page that started playback. Ask for the
// finished book after the save so a rating made during playback also counts.
pub(super) fn after_playback(player: &Element, book: &str) {
    let Some(view) = get("view") else { return };
    let player = player.clone();
    let book = book.to_owned();
    spawn_local(async move {
        let url = format!("/book/{book}?notice=finished");
        let Ok((page, _)) = load_view(&url, &view, false).await else {
            return;
        };
        if player.is_connected()
            && sound().is_some_and(|a| a.ended())
            && let Some(current) = get("view")
            && attr(&current, "data-csrf") == attr(&view, "data-csrf")
            && let Some(d) = page.get_element_by_id("finished")
            && attr(&d, "data-book") == book
            && doc()
                .query_selector("dialog[open]")
                .ok()
                .flatten()
                .is_none()
        {
            if let Some(old) = get("finished") {
                old.remove()
            }
            if current.append_child(&d).is_ok() {
                prompt(&book)
            }
        }
    });
}

// A mini-player dialog may be open over an unrelated book.
fn matching_detail(id: &str) -> Option<Element> {
    let detail = doc().query_selector(".detail").ok()??;
    if id != attr(&detail, "data-edition") && id != attr(&detail, "data-companion") {
        return None;
    }
    detail.query_selector(".rating").ok()?
}

// A normal form remains available without WASM. Here, leave the player and
// any reading position in place while changing the rating.
pub(super) fn click(target: &Element, m: &MouseEvent) -> bool {
    let Ok(Some(button)) = target.closest(".rating button") else {
        return false;
    };
    let Ok(Some(el)) = button.closest(".rating") else {
        return false;
    };
    let Some(view) = get("view") else {
        return false;
    };
    m.prevent_default();
    // Lock both controls for this work. Escape can remove the dialog before
    // the response arrives, leaving the detail control visible and connected.
    let detail = matching_detail(&attr(&el, "data-item"));
    if el.has_attribute("aria-busy")
        || detail
            .as_ref()
            .is_some_and(|d| d.has_attribute("aria-busy"))
    {
        return true;
    }
    let stars = num(&button, "value") as u8;
    let op = if stars == 0 { "unrate" } else { "rate" };
    let csrf = js_sys::encode_uri_component(&attr(&view, "data-csrf"));
    let item = js_sys::encode_uri_component(&attr(&el, "data-item"));
    let body = format!("csrf={csrf}&item={item}&op={op}&stars={stars}&inline=true");
    set(&el, "aria-busy", "true");
    if let Some(d) = &detail {
        set(d, "aria-busy", "true")
    }
    spawn_local(async move {
        let result = post_to("/web/change", &body).await;
        clear(&el, "aria-busy");
        if let Some(d) = &detail {
            clear(d, "aria-busy")
        }
        let visible = if el.is_connected() {
            &el
        } else if let Some(d) = detail.as_ref().filter(|d| d.is_connected()) {
            d
        } else {
            return;
        };
        let ok = result.as_deref() == Ok("rated");
        if let Ok(Some(status)) = visible.query_selector("[role=status]") {
            status.set_class_name(if ok { "sr" } else { "" });
            status.set_text_content(Some(if !ok {
                "Couldn’t save your rating. Try again."
            } else if stars == 0 {
                "Rating cleared"
            } else {
                "Rating saved"
            }));
        }
        if !ok {
            return;
        }
        if let Ok(Some(d)) = el.closest("dialog") {
            d.unchecked_ref::<web_sys::HtmlDialogElement>().close();
        }
        if !detail.is_some_and(|d| d.is_connected()) {
            return;
        }
        each(".detail .stars button", |star| {
            let n = num(&star, "value") as u8;
            set(
                &star,
                "aria-pressed",
                if n == stars { "true" } else { "false" },
            );
            star.set_class_name(if n <= stars { "filled" } else { "" });
        });
        each(".detail .clear-rating", |clear_button| {
            if stars == 0 {
                set(&clear_button, "hidden", "")
            } else {
                clear(&clear_button, "hidden")
            }
        });
    });
    true
}
