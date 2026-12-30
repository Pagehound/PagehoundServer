//! Keep the server-rendered controls and form ownership intact. Native dialogs
//! provide focus containment, a backdrop, Escape and assistive technology support.
use super::*;
use web_sys::{HtmlDialogElement, HtmlElement};

pub(super) fn focus(e: &Element) {
    if let Some(el) = e.dyn_ref::<HtmlElement>() {
        let options = web_sys::FocusOptions::new();
        options.set_prevent_scroll(true);
        let _ = el.focus_with_options(&options);
    }
}

fn present(content: &Element, title: &str, opener: &Element) -> Result<(), JsValue> {
    let dialog = doc()
        .create_element("dialog")?
        .dyn_into::<HtmlDialogElement>()?;
    // The opener may be a reader toolbar link, far from the saved list.
    js_sys::Reflect::set(&dialog, &"pagehoundOpener".into(), opener)?;
    dialog.set_class_name("sheet temporary");
    set(&dialog, "aria-label", title);
    let x = doc().create_element("button")?;
    x.set_class_name("dismiss");
    set(&x, "type", "button");
    set(&x, "aria-label", "Close");
    set(&x, "data-dismiss", "");
    x.set_text_content(Some("×"));
    dialog.append_child(&x)?;
    let heading = doc().create_element("h2")?;
    heading.set_text_content(Some(title));
    dialog.append_child(&heading)?;
    content.before_with_node_1(&dialog)?;
    dialog.append_child(content)?;
    set(content, "data-sheet", "");
    if content.tag_name() == "DETAILS" {
        set(content, "open", "")
    }
    if let Err(err) = dialog.show_modal() {
        restore(&dialog);
        return Err(err);
    }
    Ok(())
}
fn restore(d: &Element) {
    if let Ok(Some(content)) = d.query_selector(":scope > [data-sheet]") {
        if content.matches(".member").unwrap_or(false) {
            let forms = content.query_selector_all("form").unwrap();
            for i in 0..forms.length() {
                forms
                    .item(i)
                    .unwrap()
                    .unchecked_into::<web_sys::HtmlFormElement>()
                    .reset();
            }
        }
        clear(&content, "data-sheet");
        clear(&content, "open");
        let _ = d.replace_with_with_node_1(&content);
        if let Ok(value) = js_sys::Reflect::get(d, &"pagehoundOpener".into())
            && let Ok(opener) = value.dyn_into::<Element>()
            && opener.is_connected()
        {
            focus(&opener)
        }
    }
}
pub(super) fn bookmarks(el: &Element, opener: &Element) {
    if !el.has_attribute("data-sheet") && present(el, "Bookmarks", opener).is_err() {
        set(el, "open", "");
    }
}
pub(super) fn click(t: &Element, m: &MouseEvent) -> bool {
    if let Ok(Some(btn)) = t.closest("[data-dismiss]") {
        if let Ok(Some(dialog)) = btn.closest("dialog") {
            dialog.unchecked_into::<HtmlDialogElement>().close();
        }
        return true;
    }
    if let Ok(Some(b)) = t.closest("[data-look]")
        && let Some(dialog) = get(&attr(&b, "aria-controls"))
    {
        m.prevent_default();
        appearance::open(&dialog);
        return true;
    }
    if let Ok(Some(s)) = t.closest("summary")
        && let Some(content) = s.parent_element()
    {
        if content.has_attribute("open") {
            return false;
        }
        let label = s
            .get_attribute("aria-label")
            .or_else(|| s.text_content())
            .unwrap_or_default();
        if present(&content, &label, &s).is_ok() {
            m.prevent_default();
            if s.id() == "find"
                && let Some(q) = get("query")
            {
                focus(&q)
            }
            return true;
        }
    }
    false
}
pub(super) fn bind() {
    on(&doc(), "close", |e| {
        if let Some(d) = target(&e)
            && d.tag_name() == "DIALOG"
            && !d.has_attribute("open")
        {
            if d.matches(".look").unwrap_or(false) {
                appearance::closed()
            } else if d.id() == "finished" {
                d.remove();
            } else {
                restore(&d)
            }
        }
    });
    on(&win(), "pageshow", |_| {
        each(".art-search", |form| clear(&form, "aria-busy"))
    });
    on(&doc(), "submit", |ev| {
        if let Some(form) = target(&ev) {
            if form.class_name() == "art-search" {
                if form.has_attribute("aria-busy") {
                    ev.prevent_default()
                } else {
                    set(&form, "aria-busy", "true")
                }
            } else if form.has_attribute("data-choice") {
                ev.prevent_default();
                appearance::save(&form)
            } else if form.class_name() == "search"
                && let Some(q) = get("query")
            {
                ev.prevent_default();
                let query = String::from(js_sys::encode_uri_component(
                    &q.unchecked_into::<HtmlInputElement>().value(),
                ));
                if let Ok(Some(d)) = form.closest("dialog") {
                    d.unchecked_into::<HtmlDialogElement>().close()
                }
                let mut url = format!("/library?q={query}");
                if let Ok(Some(scope)) = form.query_selector("input[name=scope]") {
                    let value = scope.unchecked_into::<HtmlInputElement>().value();
                    if matches!(value.as_str(), "private" | "shared") {
                        url.push_str("&scope=");
                        url.push_str(&value);
                    }
                }
                visit(url, true)
            }
        }
    });
}
