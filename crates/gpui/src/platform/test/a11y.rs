//! Accessibility on the test platform: a test plays the screen reader. It turns the adapter on, sends it action
//! requests and reads the tree updates the window sent, so an app's accessibility tree can be checked on a host
//! with no platform adapter.

#[cfg(any(test, feature = "test-support"))]
use crate::VisualTestContext;
use crate::{A11yCallbacks, TestWindow};
use accesskit::{ActionRequest, TreeUpdate};

/// What a test window's accessibility adapter holds: the window's callbacks (`None` until `a11y_init`) and every
/// tree update it received, the activation's initial tree first.
#[derive(Default)]
pub(crate) struct TestA11y {
    pub(crate) callbacks: Option<A11yCallbacks>,
    pub(crate) tree_updates: Vec<TreeUpdate>,
}

impl TestWindow {
    /// Simulates a screen reader connecting: the window builds its accessibility tree from the next frame on.
    pub fn simulate_a11y_activation(&self) {
        // Unlocked while the window answers: it draws its tree then (patch 0094), which locks this window.
        let Some(callbacks) = self.0.lock().a11y.callbacks.take() else {
            return;
        };
        let initial = (callbacks.activation)();
        let mut state = self.0.lock();
        state.a11y.callbacks = Some(callbacks);
        state.a11y.tree_updates.extend(initial);
    }

    /// Simulates the screen reader disconnecting.
    pub fn simulate_a11y_deactivation(&self) {
        if let Some(callbacks) = &self.0.lock().a11y.callbacks {
            (callbacks.deactivation)();
        }
    }

    /// Simulates the screen reader requesting an action on a node.
    pub fn simulate_a11y_action(&self, request: ActionRequest) {
        if let Some(callbacks) = &self.0.lock().a11y.callbacks {
            (callbacks.action)(request);
        }
    }

    /// Every tree update the window sent the adapter, oldest first.
    pub fn a11y_tree_updates(&self) -> Vec<TreeUpdate> {
        self.0.lock().a11y.tree_updates.clone()
    }
}

#[cfg(any(test, feature = "test-support"))]
impl VisualTestContext {
    fn platform_window(&mut self) -> TestWindow {
        let handle = self.update(|window, _| window.window_handle());
        self.test_window(handle)
    }

    /// Simulates a screen reader connecting to this window, then runs until the frame with the tree is drawn.
    pub fn simulate_a11y_activation(&mut self) {
        self.platform_window().simulate_a11y_activation();
        self.run_until_parked();
    }

    /// Simulates the screen reader disconnecting from this window.
    pub fn simulate_a11y_deactivation(&mut self) {
        self.platform_window().simulate_a11y_deactivation();
        self.run_until_parked();
    }

    /// Simulates the screen reader requesting an action on a node of this window, then runs until it is handled.
    pub fn simulate_a11y_action(&mut self, request: ActionRequest) {
        self.platform_window().simulate_a11y_action(request);
        self.run_until_parked();
    }

    /// Every tree update this window sent its adapter, oldest first.
    pub fn a11y_tree_updates(&mut self) -> Vec<TreeUpdate> {
        self.platform_window().a11y_tree_updates()
    }
}

#[cfg(test)]
mod tests {
    use crate::{
        Context, InteractiveElement as _, IntoElement, ParentElement as _, Render, StatefulInteractiveElement as _,
        TestAppContext, Window, div,
    };
    use accesskit::{Action, ActionRequest, Role, TreeId};
    use std::{cell::Cell, rc::Rc};

    /// One labelled button that counts its `Click` actions.
    struct Button(Rc<Cell<usize>>);

    impl Render for Button {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let presses = self.0.clone();
            div().child(
                div()
                    .id("button")
                    .role(Role::Button)
                    .aria_label("Press")
                    .on_a11y_action(Action::Click, move |_, _, _| {
                        presses.set(presses.get() + 1)
                    }),
            )
        }
    }

    /// Before activation the window sends no tree; after it, the tree holds the button, and the screen reader's
    /// Click reaches the button's listener.
    #[gpui::test]
    fn a_test_screen_reader_activates_reads_and_acts(cx: &mut TestAppContext) {
        let presses = Rc::new(Cell::new(0));
        let (_, cx) = cx.add_window_view({
            let presses = presses.clone();
            move |_, _| Button(presses)
        });
        cx.run_until_parked();
        assert!(cx.a11y_tree_updates().is_empty(), "no tree before activation");

        cx.simulate_a11y_activation();
        let updates = cx.a11y_tree_updates();
        let button = updates
            .iter()
            .rev()
            .flat_map(|update| &update.nodes)
            .find(|(_, node)| node.role() == Role::Button)
            .map(|(id, node)| (*id, node.label().map(str::to_owned)));
        let Some((target, label)) = button else {
            panic!("no button after activation: {updates:?}");
        };
        assert_eq!(label.as_deref(), Some("Press"), "the button's label");

        cx.simulate_a11y_action(ActionRequest {
            action: Action::Click,
            target_tree: TreeId::ROOT,
            target_node: target,
            data: None,
        });
        assert_eq!(presses.get(), 1, "the Click reached the listener");
    }

    /// A one-shot client (uiautomator without TalkBack) reads the activation's answer and leaves before the next
    /// frame: that answer is the whole tree, not only the root (patch 0094).
    #[gpui::test]
    fn activation_answers_with_the_whole_tree(cx: &mut TestAppContext) {
        let (_, cx) = cx.add_window_view(|_, _| Button(Rc::new(Cell::new(0))));
        cx.run_until_parked();
        cx.simulate_a11y_activation();
        let updates = cx.a11y_tree_updates();
        let answer = updates.first().map(|update| {
            update
                .nodes
                .iter()
                .map(|(_, node)| node.role())
                .collect::<Vec<_>>()
        });
        assert!(
            answer
                .as_ref()
                .is_some_and(|roles| roles.contains(&Role::Button)),
            "the activation's answer holds the button: {answer:?}"
        );
    }
}
