//! The browser's side of browser_history.rs (Flutter's `BrowserPlatformLocation`, history.dart's entry states):
//! `window.history` with Flutter's origin and flutter entries, and the `popstate` listener that asks the app to go
//! back. Installed when the app first says it handles back (`PlatformWindow::set_framework_handles_back`, as
//! Flutter's Navigator selects the single-entry history), or at once when the page loads on its flutter entry (a
//! reload); then kept until an exit that could not leave the page, after which the app's next `true` installs it
//! again.

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

use gpui::{BackGestureEvent, BackGesturePhase, BackGestureSource, PlatformInput};
use wasm_bindgen::{JsCast, JsValue};

use crate::{
    browser_history::{self, EntryKind, UrlStrategy},
    events::EventListenerHandle,
    window::WebWindowInner,
};

/// `_kFlutterTag` and `_kOriginTag`: the keys that mark Flutter's two entries' states.
const FLUTTER_TAG: &str = "flutter";
const ORIGIN_TAG: &str = "origin";

pub(crate) struct BrowserUrlStrategy {
    history: web_sys::History,
    /// Cleared by `dispose`. A flag rather than removing the listener: `dispose` runs inside it. A disposed
    /// strategy is replaced (and its listener removed) by the next install.
    listening: Cell<bool>,
    listener: RefCell<Option<EventListenerHandle>>,
}

/// `_isOriginEntry` / `_isFlutterEntry`: `state is Map && state[tag] == true`.
fn entry_kind(state: &JsValue) -> EntryKind {
    let tagged = |tag: &str| {
        state.is_object()
            && js_sys::Reflect::get(state, &JsValue::from_str(tag))
                .is_ok_and(|value| value == JsValue::TRUE)
    };
    match (tagged(ORIGIN_TAG), tagged(FLUTTER_TAG)) {
        (true, _) => EntryKind::Origin,
        (false, true) => EntryKind::Flutter,
        (false, false) => EntryKind::Other,
    }
}

/// `{tag: true}`, with `state` under `"state"` when given (`_wrapOriginState`).
fn tagged_state(tag: &str, state: Option<&JsValue>) -> JsValue {
    let object = js_sys::Object::new();
    js_sys::Reflect::set(&object, &JsValue::from_str(tag), &JsValue::TRUE).ok();
    if let Some(state) = state {
        js_sys::Reflect::set(&object, &JsValue::from_str("state"), state).ok();
    }
    object.into()
}

impl BrowserUrlStrategy {
    fn state(&self) -> JsValue {
        self.history.state().unwrap_or(JsValue::NULL)
    }
}

// The title argument is Flutter's; browsers ignore it. No URL: every entry keeps the page's (see browser_history.rs).
impl UrlStrategy for BrowserUrlStrategy {
    fn wrap_origin_entry(&self) {
        let state = tagged_state(ORIGIN_TAG, Some(&self.state()));
        self.history.replace_state(&state, "origin").ok();
    }

    fn push_flutter_entry(&self) {
        self.history
            .push_state(&tagged_state(FLUTTER_TAG, None), "flutter")
            .ok();
    }

    fn unwrap_origin_entry(&self) {
        let state = js_sys::Reflect::get(&self.state(), &JsValue::from_str("state"))
            .unwrap_or(JsValue::NULL);
        self.history.replace_state(&state, "flutter").ok();
    }

    fn back(&self) {
        self.history.back().ok();
    }

    fn dispose(&self) {
        self.listening.set(false);
    }
}

impl WebWindowInner {
    /// Sets the trap (`SingleEntryBrowserHistory`'s constructor) unless one listens already: after an exit (the
    /// app had nothing to pop) the old one is disposed, and if the page could not leave, the next push sets it again.
    pub(crate) fn install_browser_history(self: &Rc<Self>) {
        if self
            .browser_history
            .borrow()
            .as_ref()
            .is_some_and(|strategy| strategy.listening.get())
        {
            return;
        }
        let Ok(history) = self.browser_window.history() else {
            return;
        };
        let strategy = Rc::new(BrowserUrlStrategy {
            history,
            listening: Cell::new(true),
            listener: RefCell::new(None),
        });
        // Weak: the window owns the strategy, which owns the listener.
        let (window, weak_strategy) = (Rc::downgrade(self), Rc::downgrade(&strategy));
        let listener = EventListenerHandle::add(
            self.browser_window.as_ref(),
            "popstate",
            move |event: JsValue| {
                let (Some(window), Some(strategy)) = (window.upgrade(), weak_strategy.upgrade())
                else {
                    return;
                };
                if !strategy.listening.get() {
                    return;
                }
                let event: web_sys::PopStateEvent = event.unchecked_into();
                let calls = browser_history::on_pop_state(entry_kind(&event.state()));
                browser_history::run(calls, &*strategy, &mut || window.pop_route());
            },
        );
        *strategy.listener.borrow_mut() = Some(listener);
        let calls = browser_history::setup(entry_kind(&strategy.state()));
        browser_history::run(calls, &*strategy, &mut || false);
        *self.browser_history.borrow_mut() = Some(strategy);
    }

    /// A page that loads on its flutter entry (a reload) gets the trap at once, before the app says it handles back,
    /// so the first back press is the app's to answer (the constructor's `_isFlutterEntry` case: Flutter's Navigator
    /// selects the history at startup).
    pub(crate) fn install_browser_history_on_reload(self: &Rc<Self>) {
        let state = self.browser_window.history().ok().and_then(|history| history.state().ok());
        if state.is_some_and(|state| entry_kind(&state) == EntryKind::Flutter) {
            self.install_browser_history();
        }
    }

    /// `popRoute`: a back press, as a back gesture from a key (Android's back key sends the same) at
    /// `BackGestureEvent::key_press_position`. Whether an element claimed it is whether the app went back.
    fn pop_route(&self) -> bool {
        let start_position = BackGestureEvent::key_press_position(self.state.borrow().bounds.size);
        let dispatch = |phase| {
            let event = PlatformInput::BackGesture(BackGestureEvent {
                phase,
                start_position,
                progress: 0.,
                source: BackGestureSource::Key,
            });
            self.with_callback(|callbacks| &mut callbacks.input, |input| input(event))
        };
        let claimed = dispatch(BackGesturePhase::Started).is_some_and(|result| result.default_prevented);
        if claimed {
            dispatch(BackGesturePhase::Committed);
        }
        claimed
    }
}
