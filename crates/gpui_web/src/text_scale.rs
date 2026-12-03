// `find_browser_text_scale_factor`, `parse_font_size` and `TypographyObserver::new` are ported from flutter/flutter
// engine/src/flutter/lib/web_ui/lib/src/engine/platform_dispatcher.dart (`findBrowserTextScaleFactor`,
// `_addTypographySettingsObserver`, `_updateTextScaleFactor`) and safe_browser_api.dart (`parseFontSize`) @ 3.50.1
// (ae9b586f34a8443573f82ef57c3bf914a908cbf7). Copyright 2014 The Flutter Authors. BSD-3-Clause, see
// third_party/flutter/LICENSE.

//! The browser's text scale: the root element's font size over the default 16 px, which the user's browser font size
//! setting (and some zoom settings) change. Flutter web reads it the same way and follows changes through a hidden
//! paragraph whose size a `ResizeObserver` watches; the paragraph's spacing overrides (line height, letter, word and
//! paragraph spacing) are not ported, as GPUI has nothing to take them.

use std::{cell::Cell, rc::Rc};
use wasm_bindgen::{JsCast, JsValue, closure::Closure};

const DEFAULT_ROOT_FONT_SIZE: f64 = 16.0;

/// `findBrowserTextScaleFactor`: the computed font size of the `<html>` element over 16 px.
pub(crate) fn find_browser_text_scale_factor(browser_window: &web_sys::Window) -> f32 {
    let font_size = browser_window
        .document()
        .and_then(|document| document.document_element())
        .and_then(|root| parse_font_size(browser_window, &root))
        .unwrap_or(DEFAULT_ROOT_FONT_SIZE);
    (font_size / DEFAULT_ROOT_FONT_SIZE) as f32
}

/// `parseFontSize`: the element's font size without its unit, from `computedStyleMap` where the browser has it,
/// else from `getComputedStyle` (Flutter parses that with JavaScript's `parseFloat`, which `"20px"` passes).
fn parse_font_size(browser_window: &web_sys::Window, element: &web_sys::Element) -> Option<f64> {
    let from_style_map = js_sys::Reflect::get(element, &JsValue::from_str("computedStyleMap"))
        .ok()
        .and_then(|method| method.dyn_into::<js_sys::Function>().ok())
        .and_then(|method| method.call0(element).ok())
        .and_then(|map| {
            let get = js_sys::Reflect::get(&map, &JsValue::from_str("get")).ok()?;
            get.dyn_into::<js_sys::Function>()
                .ok()?
                .call1(&map, &JsValue::from_str("font-size"))
                .ok()
        })
        .and_then(|value| js_sys::Reflect::get(&value, &JsValue::from_str("value")).ok())
        .and_then(|value| value.as_f64());
    from_style_map.or_else(|| {
        let style = browser_window.get_computed_style(element).ok().flatten()?;
        let font_size = style.get_property_value("font-size").ok()?;
        let parsed = js_sys::Number::parse_float(&font_size);
        (!parsed.is_nan()).then_some(parsed)
    })
}

/// The text scale GPUI reads, and the hidden paragraph that tells it about changes once [`Self::observe`] started.
pub(crate) struct TypographyObserver {
    factor: Rc<Cell<f32>>,
    following: Option<Following>,
}

/// The paragraph whose size follows the font size, the observer watching it and the observer's callback.
struct Following {
    element: web_sys::HtmlElement,
    observer: web_sys::ResizeObserver,
    _closure: Closure<dyn FnMut(js_sys::Array)>,
}

impl TypographyObserver {
    /// The factor now, not yet followed: [`Self::observe`] starts that.
    pub(crate) fn new(browser_window: &web_sys::Window) -> Self {
        Self {
            factor: Rc::new(Cell::new(find_browser_text_scale_factor(browser_window))),
            following: None,
        }
    }

    pub(crate) fn factor(&self) -> f32 {
        self.factor.get()
    }

    /// `_addTypographySettingsObserver`: a paragraph off screen above the window, hidden from screen readers, whose
    /// size follows the font size; each resize rereads the factor and calls `changed` when it moved
    /// (`_updateTextScaleFactor`, then `invokeOnTextScaleFactorChanged`). Observing again replaces the old paragraph
    /// and callback.
    pub(crate) fn observe(
        &mut self,
        browser_window: &web_sys::Window,
        mut changed: Box<dyn FnMut()>,
    ) {
        // Disconnected before its callback is dropped: the browser must never call a dropped closure.
        self.following = None;
        let Some(document) = browser_window.document() else {
            return;
        };
        let Some(body) = document.body() else {
            return;
        };
        let Some(element) = document
            .create_element("p")
            .ok()
            .and_then(|element| element.dyn_into::<web_sys::HtmlElement>().ok())
        else {
            return;
        };
        element.set_text_content(Some("gpui typography measurement"));
        element.set_attribute("aria-hidden", "true").ok();
        let style = element.style();
        for (property, value) in [
            ("position", "fixed"),
            ("bottom", "100%"),
            ("visibility", "hidden"),
            ("opacity", "0"),
            ("pointer-events", "none"),
            ("width", "auto"),
            ("height", "auto"),
            ("white-space", "nowrap"),
        ] {
            style.set_property(property, value).ok();
        }
        if body.append_child(&element).is_err() {
            return;
        }
        let factor = self.factor.clone();
        let window = browser_window.clone();
        let closure = Closure::wrap(Box::new(move |_entries: js_sys::Array| {
            let computed = find_browser_text_scale_factor(&window);
            if factor.get() != computed {
                factor.set(computed);
                log::info!("text scale factor {computed} (the root font size over 16 px)");
                changed();
            }
        }) as Box<dyn FnMut(js_sys::Array)>);
        let Ok(observer) = web_sys::ResizeObserver::new(closure.as_ref().unchecked_ref()) else {
            element.remove();
            return;
        };
        observer.observe(&element);
        self.following = Some(Following {
            element,
            observer,
            _closure: closure,
        });
    }
}

impl Drop for Following {
    /// `_disconnectTypographySettingsObserver`.
    fn drop(&mut self) {
        self.observer.disconnect();
        self.element.remove();
    }
}
