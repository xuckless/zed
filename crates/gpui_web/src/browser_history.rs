// Ported from flutter/flutter @ 3.50.1 (ae9b586f34a8443573f82ef57c3bf914a908cbf7):
// engine/src/flutter/lib/web_ui/lib/src/engine/navigation/history.dart (`SingleEntryBrowserHistory`, and
// `BrowserHistory`'s `exit`, `dispose` and `tearDown`), with its tests from
// engine/src/flutter/lib/web_ui/test/engine/history_test.dart.
// Copyright 2014 The Flutter Authors. BSD-3-Clause, see third_party/flutter/LICENSE.
// Parallax changes: `popRoute` is answered synchronously (GPUI dispatches the back press at once), so an unhandled
// back exits from the origin entry instead of pushing the flutter entry again and tearing it down; the route name
// never changes (no `setRouteName`, no `pushRoute`: the page stack has no named routes on the web), so the flutter
// entry keeps the page's URL. Dropped: `MultiEntriesBrowserHistory` (the Router's history),
// `createHistoryForExistingState`, the URL strategies.

//! Flutter's single-entry browser history: one "flutter" entry pushed on top of the entry the page landed on (the
//! "origin"), so the browser's back button lands on the origin with a `popstate` the app hears. The app's answer
//! decides: it went back, so the flutter entry is pushed again (the trap is set for the next back); or it had
//! nothing to pop, so the history is restored and the browser goes back for real.

/// What a history entry's state says it is (`_isOriginEntry`, `_isFlutterEntry`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EntryKind {
    /// `{origin: true, state: <the page's own state>}`: where the page landed.
    Origin,
    /// `{flutter: true}`: the entry on top of the origin, current while the app runs.
    Flutter,
    /// Anything else, such as an entry the user made by editing the URL's hash.
    Other,
}

/// One step on the browser's history, or a question to the app.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HistoryCall {
    /// `_setupOriginEntry`: `replaceState` with the current state wrapped as the origin's.
    WrapOriginEntry,
    /// `_setupFlutterEntry`: `pushState` of the flutter entry, at the current URL.
    PushFlutterEntry,
    /// `tearDown`'s restore: `replaceState` with the origin's own state unwrapped.
    UnwrapOriginEntry,
    /// `urlStrategy.go(-1)`.
    Back,
    /// `dispose`: stop listening to `popstate`.
    Dispose,
    /// The `popRoute` message: offer a back press to the app, then run `handled` or `unhandled`.
    PopRoute {
        handled: &'static [HistoryCall],
        unhandled: &'static [HistoryCall],
    },
}

use HistoryCall::*;

/// `exit` from the origin entry: forget the trap, restore the origin's state, go back for real.
const EXIT: &[HistoryCall] = &[Dispose, UnwrapOriginEntry, Back];

/// The constructor: the trap is set up unless the page reloaded on the flutter entry ("they land directly on the
/// flutter entry, so there's no need to set up the origin and flutter entries").
pub(crate) fn setup(current: EntryKind) -> &'static [HistoryCall] {
    match current {
        EntryKind::Flutter => &[],
        EntryKind::Origin | EntryKind::Other => &[WrapOriginEntry, PushFlutterEntry],
    }
}

/// `onPopState`: what the browser landed on decides. To change a reaction: its row here and in the tests.
pub(crate) fn on_pop_state(state: EntryKind) -> &'static [HistoryCall] {
    match state {
        // The user went back from the flutter entry: send `popRoute`; set the trap again if the app went back.
        EntryKind::Origin => &[PopRoute {
            handled: &[PushFlutterEntry],
            unhandled: EXIT,
        }],
        // Back on the flutter entry after removing a user-made one: Flutter sends `pushRoute` with the URL the user
        // typed, which a page stack without named routes ignores.
        EntryKind::Flutter => &[],
        // The user has pushed a new entry on top of our flutter entry (by editing the URL's hash): remove it, which
        // takes us back to our flutter entry.
        EntryKind::Other => &[Back],
    }
}

/// The browser's history as the calls need it (Flutter's `UrlStrategy`). The browser's is in url_strategy.rs.
pub(crate) trait UrlStrategy {
    fn wrap_origin_entry(&self);
    fn push_flutter_entry(&self);
    fn unwrap_origin_entry(&self);
    fn back(&self);
    fn dispose(&self);
}

/// Runs `calls` in order; `pop_route` offers a back press to the app and says whether it went back.
pub(crate) fn run(
    calls: &[HistoryCall],
    strategy: &impl UrlStrategy,
    pop_route: &mut impl FnMut() -> bool,
) {
    for call in calls {
        match *call {
            WrapOriginEntry => strategy.wrap_origin_entry(),
            PushFlutterEntry => strategy.push_flutter_entry(),
            UnwrapOriginEntry => strategy.unwrap_origin_entry(),
            Back => strategy.back(),
            Dispose => strategy.dispose(),
            PopRoute { handled, unhandled } => {
                let next = match pop_route() {
                    true => handled,
                    false => unhandled,
                };
                run(next, strategy, pop_route);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;

    /// One history entry: its kind and, for the origin, how many times its state is wrapped.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    struct Entry {
        kind: EntryKind,
        wraps: u32,
    }

    const PAGE: Entry = Entry {
        kind: EntryKind::Other,
        wraps: 0,
    };
    const ORIGIN: Entry = Entry {
        kind: EntryKind::Origin,
        wraps: 1,
    };
    const FLUTTER: Entry = Entry {
        kind: EntryKind::Flutter,
        wraps: 0,
    };

    /// Flutter's `TestUrlStrategy`: a list of entries and the current index (-1 once the app went back past its
    /// first entry); `go` fires `popstate` while listening. A step that would fire `popstate` during another is
    /// queued and fired after it, as the browser fires it after the current task.
    struct TestUrlStrategy {
        history: RefCell<Vec<Entry>>,
        current: RefCell<isize>,
        listening: RefCell<bool>,
        pending_pops: RefCell<u32>,
    }

    impl TestUrlStrategy {
        fn from_entry(entry: Entry) -> Self {
            Self {
                history: RefCell::new(vec![entry]),
                current: RefCell::new(0),
                listening: RefCell::new(true),
                pending_pops: RefCell::new(0),
            }
        }

        fn current_entry(&self) -> Option<Entry> {
            let current = *self.current.borrow();
            usize::try_from(current)
                .ok()
                .and_then(|index| self.history.borrow().get(index).copied())
        }

        fn set_current(&self, entry: Entry) {
            let current = *self.current.borrow();
            if let Ok(index) = usize::try_from(current) {
                self.history.borrow_mut()[index] = entry;
            }
        }

        /// The user presses the browser's back button (or the history moves by script).
        fn go_back(&self, pop_route: &mut impl FnMut() -> bool) {
            self.back();
            self.fire_pops(pop_route);
        }

        /// The user edits the URL's hash: a new entry on top of the current one.
        fn simulate_user_typing_url(&self, pop_route: &mut impl FnMut() -> bool) {
            let current = *self.current.borrow() + 1;
            let mut history = self.history.borrow_mut();
            history.truncate(current as usize);
            history.push(PAGE);
            drop(history);
            *self.current.borrow_mut() = current;
            // The browser fires no popstate for a typed hash; Flutter's fake fires one for the new entry.
            *self.pending_pops.borrow_mut() += 1;
            self.fire_pops(pop_route);
        }

        fn fire_pops(&self, pop_route: &mut impl FnMut() -> bool) {
            loop {
                let pending = *self.pending_pops.borrow();
                if pending == 0 {
                    return;
                }
                *self.pending_pops.borrow_mut() = pending - 1;
                if let Some(entry) = self.current_entry()
                    && *self.listening.borrow()
                {
                    run(on_pop_state(entry.kind), self, pop_route);
                }
            }
        }
    }

    impl UrlStrategy for TestUrlStrategy {
        fn wrap_origin_entry(&self) {
            if let Some(entry) = self.current_entry() {
                self.set_current(Entry {
                    kind: EntryKind::Origin,
                    wraps: entry.wraps + 1,
                });
            }
        }

        fn push_flutter_entry(&self) {
            let current = *self.current.borrow() + 1;
            let mut history = self.history.borrow_mut();
            history.truncate(current as usize);
            history.push(FLUTTER);
            drop(history);
            *self.current.borrow_mut() = current;
        }

        fn unwrap_origin_entry(&self) {
            if let Some(entry) = self.current_entry() {
                let wraps = entry.wraps.saturating_sub(1);
                let kind = match wraps {
                    0 => EntryKind::Other,
                    _ => EntryKind::Origin,
                };
                self.set_current(Entry { kind, wraps });
            }
        }

        fn back(&self) {
            *self.current.borrow_mut() -= 1;
            *self.pending_pops.borrow_mut() += 1;
        }

        fn dispose(&self) {
            *self.listening.borrow_mut() = false;
        }
    }

    /// A page stack `depth` routes deep: `popRoute` pops one while it can (`maybePop`), and counts the messages.
    struct App {
        depth: usize,
        pop_routes: usize,
    }

    impl App {
        fn pop_route(&mut self) -> bool {
            self.pop_routes += 1;
            let popped = self.depth > 1;
            if popped {
                self.depth -= 1;
            }
            popped
        }
    }

    /// `debugInitializeHistory(strategy, useSingle: true)` on a page that landed on `entry`.
    fn initialize(entry: Entry) -> TestUrlStrategy {
        let strategy = TestUrlStrategy::from_entry(entry);
        run(setup(entry.kind), &strategy, &mut || {
            unreachable!("setup asks nothing")
        });
        strategy
    }

    /// One row per Flutter `SingleEntryBrowserHistory` test (route names dropped: see the header): (name, the app's
    /// depth, the user's steps, then entries, current index, `popRoute` messages and the app's depth).
    #[test]
    fn single_entry_browser_history() {
        #[derive(Clone, Copy)]
        enum Step {
            Back,
            TypeUrl,
            Dispose,
        }
        type Row = (
            &'static str,
            usize,
            &'static [Step],
            &'static [Entry],
            isize,
            usize,
            usize,
        );
        let rows: [Row; 6] = [
            ("basic setup works", 1, &[], &[ORIGIN, FLUTTER], 1, 0, 1),
            (
                "browser back button pops routes correctly",
                2,
                &[Step::Back],
                &[ORIGIN, FLUTTER],
                1,
                1,
                1,
            ),
            (
                "multiple browser back clicks: two pops, then the app exits",
                3,
                &[Step::Back, Step::Back, Step::Back],
                &[PAGE, FLUTTER],
                -1,
                3,
                1,
            ),
            (
                "handle user-provided url: the typed entry is removed, then back pops",
                2,
                &[Step::TypeUrl, Step::Back],
                &[ORIGIN, FLUTTER],
                1,
                1,
                1,
            ),
            (
                "user types unknown url: the flutter entry stays current",
                1,
                &[Step::TypeUrl],
                &[ORIGIN, FLUTTER, PAGE],
                1,
                0,
                1,
            ),
            (
                "disposes of its listener without touching history: back is not heard",
                2,
                &[Step::Dispose, Step::Back],
                &[ORIGIN, FLUTTER],
                0,
                0,
                2,
            ),
        ];
        for (name, depth, steps, entries, current, pop_routes, final_depth) in rows {
            let strategy = initialize(PAGE);
            let app = RefCell::new(App {
                depth,
                pop_routes: 0,
            });
            let mut pop_route = || app.borrow_mut().pop_route();
            for step in steps {
                match step {
                    Step::Back => strategy.go_back(&mut pop_route),
                    Step::TypeUrl => strategy.simulate_user_typing_url(&mut pop_route),
                    Step::Dispose => run(&[Dispose], &strategy, &mut pop_route),
                }
            }
            let app = app.borrow();
            assert_eq!(*strategy.history.borrow(), entries, "{name}: entries");
            assert_eq!(*strategy.current.borrow(), current, "{name}: current");
            assert_eq!(app.pop_routes, pop_routes, "{name}: popRoute messages");
            assert_eq!(app.depth, final_depth, "{name}: depth");
        }
    }

    /// A reload lands on the flutter entry: nothing is set up again (the constructor's `_isFlutterEntry` check).
    #[test]
    fn reload_on_the_flutter_entry_sets_nothing_up() {
        let rows = [
            ("landed on a page", EntryKind::Other, 2),
            ("reloaded on the flutter entry", EntryKind::Flutter, 0),
        ];
        for (name, landed, calls) in rows {
            assert_eq!(setup(landed).len(), calls, "{name}");
        }
    }
}
