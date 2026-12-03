//! Relations a node claims to other nodes: `aria_controls` (the nodes it controls, named by their
//! `accessibility_id`) and `aria_active_descendant_for` (the node a focused handle's node reports as its active
//! descendant).
//!
//! Both are claimed while elements prepaint and resolved once the frame's tree is whole, so the related nodes may
//! be anywhere in it: a combobox's listbox is a deferred popup under the window root, never under its field, and
//! it prepaints after the field. AccessKit carries both as relations (`Node::controls`,
//! `Node::active_descendant`); its consumer, which every adapter reads focus through, reports a focused node's
//! active descendant as the focus, while the tree's focus stays on the field that holds keyboard focus (as the
//! web's container-side `aria-activedescendant` does).

use super::A11yNodeBuilder;
use crate::SharedString;
use accesskit::{NodeId, TreeUpdate};
use gpui_util::collections::FxHashMap;
use smallvec::SmallVec;

/// This frame's relation claims and the author ids they can name. Cleared with the frame.
#[derive(Default)]
pub(crate) struct Relations {
    /// Each node's author id (`accessibility_id`), for `controls` to name.
    author_ids: FxHashMap<String, NodeId>,
    /// Nodes and the author ids of the nodes each controls.
    controls: Vec<(NodeId, SmallVec<[SharedString; 1]>)>,
    /// The node claimed as the focused node's active descendant.
    active_descendant: Option<NodeId>,
}

impl Relations {
    pub(super) fn clear(&mut self) {
        self.author_ids.clear();
        self.controls.clear();
        self.active_descendant = None;
    }

    /// Records a node added this frame, so a `controls` claim can name it by its author id.
    pub(super) fn note(&mut self, id: NodeId, node: &accesskit::Node) {
        if let Some(author_id) = node.author_id() {
            self.author_ids.insert(author_id.to_string(), id);
        }
    }

    /// Sets each claimed relation on the nodes of `update`. A name no node carries, and a claim by or for a node not
    /// in the tree, are dropped: the related node may come and go (a closed popup).
    pub(super) fn apply(&self, update: &mut TreeUpdate) {
        let focus = update.focus;
        let active_descendant = self
            .active_descendant
            .filter(|active| *active != focus && update.nodes.iter().any(|(id, _)| id == active));
        for (id, node) in &mut update.nodes {
            if let Some((_, names)) = self.controls.iter().find(|(claimer, _)| claimer == id) {
                let targets = names
                    .iter()
                    .filter_map(|name| self.author_ids.get(name.as_ref()).copied());
                node.set_controls(targets.collect::<Vec<_>>());
            }
            if *id == focus
                && let Some(active) = active_descendant
            {
                node.set_active_descendant(active);
            }
        }
    }
}

impl A11yNodeBuilder {
    /// Claims, for the node `id` (an element's, already pushed), the nodes it controls and whether it is the active
    /// descendant of the focused node (its `aria_active_descendant_for` handle is focused).
    pub(crate) fn claim_relations(
        &mut self,
        id: NodeId,
        controls: &[SharedString],
        active_descendant: bool,
    ) {
        if !controls.is_empty() {
            self.relations
                .controls
                .push((id, controls.iter().cloned().collect()));
        }
        if active_descendant {
            if self
                .relations
                .active_descendant
                .is_some_and(|other| other != id)
            {
                // Reachable (a closing popup or a reorder drag draws a second copy of the active row): not a
                // reason to panic. The last one drawn wins.
                log::warn!(
                    "a11y: two nodes claimed the active descendant in one frame; the last ({id:?}) wins"
                );
            }
            self.relations.active_descendant = Some(id);
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::{
        Context, FocusHandle, InteractiveElement as _, IntoElement, ParentElement as _, Render,
        StatefulInteractiveElement as _, TestAppContext, VisualTestContext, Window, deferred, div,
    };
    use accesskit::{Node, NodeId, Role, TreeUpdate};

    /// A combobox as the APG draws it: keyboard focus stays in its field; its listbox is a deferred popup that
    /// names the highlighted option as the field's active descendant.
    struct Combobox {
        field: FocusHandle,
        other: FocusHandle,
        open: bool,
        /// The options that claim the field's active descendant (one, or two by mistake).
        highlighted: &'static [usize],
        controls: &'static str,
    }

    impl Render for Combobox {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let field = div()
                .id("field")
                .role(Role::ComboBox)
                .track_focus(&self.field)
                .aria_controls(self.controls);
            let other = div()
                .id("other")
                .role(Role::Button)
                .track_focus(&self.other);
            let options = (0..3).map(|ix| {
                let option = div().id(("option", ix)).role(Role::ListBoxOption);
                if self.highlighted.contains(&ix) {
                    option.aria_active_descendant_for(&self.field)
                } else {
                    option
                }
            });
            let listbox = div()
                .id("listbox")
                .role(Role::ListBox)
                .accessibility_id("combobox-listbox")
                .children(options);
            div()
                .child(field)
                .child(other)
                .children(self.open.then(|| deferred(listbox)))
        }
    }

    fn last_update(cx: &mut VisualTestContext) -> TreeUpdate {
        cx.a11y_tree_updates().pop().expect("a tree went out")
    }

    fn node(update: &TreeUpdate, role: Role, nth: usize) -> Option<(NodeId, &Node)> {
        update
            .nodes
            .iter()
            .filter(|(_, node)| node.role() == role)
            .nth(nth)
            .map(|(id, node)| (*id, node))
    }

    /// Who holds focus in a row.
    #[derive(Copy, Clone, Debug)]
    enum Focus {
        Field,
        Other,
    }

    /// (row name, popup open, highlighted options, focus, the field's active descendant is that option, the tree's
    /// focus is the field).
    type Row = (
        &'static str,
        bool,
        &'static [usize],
        Focus,
        Option<usize>,
        bool,
    );
    const ROWS: [Row; 5] = [
        (
            "field focused, option 1 highlighted: the field names it",
            true,
            &[1],
            Focus::Field,
            Some(1),
            true,
        ),
        (
            "field focused, nothing highlighted: no active descendant",
            true,
            &[],
            Focus::Field,
            None,
            true,
        ),
        (
            "focus elsewhere: the claim is ignored",
            true,
            &[1],
            Focus::Other,
            None,
            false,
        ),
        (
            "popup closed: no active descendant",
            false,
            &[],
            Focus::Field,
            None,
            true,
        ),
        (
            "two options claim in one frame: the last drawn wins",
            true,
            &[0, 2],
            Focus::Field,
            Some(2),
            true,
        ),
    ];

    #[crate::test]
    fn active_descendant_for_a_focus_handle(cx: &mut TestAppContext) {
        for (name, open, highlighted, focus, expected, field_focused) in ROWS {
            let (view, cx) = cx.add_window_view(move |_, cx| Combobox {
                field: cx.focus_handle(),
                other: cx.focus_handle(),
                open,
                highlighted,
                controls: "combobox-listbox",
            });
            cx.update(|window, cx| {
                let handle = view.read_with(cx, |this, _| match focus {
                    Focus::Field => this.field.clone(),
                    Focus::Other => this.other.clone(),
                });
                window.focus(&handle, cx);
            });
            cx.simulate_a11y_activation();
            let update = last_update(cx);
            let (field_id, field) = node(&update, Role::ComboBox, 0).expect("field node");
            let option =
                expected.map(|ix| node(&update, Role::ListBoxOption, ix).expect("option").0);
            assert_eq!(field.active_descendant(), option, "{name}");
            assert_eq!(
                update.focus == field_id,
                field_focused,
                "{name}: tree focus"
            );
        }
    }

    /// (row name, popup open, the name the field controls, the field controls the listbox).
    const CONTROLS: [(&str, bool, &str, bool); 3] = [
        (
            "open popup: the field controls its listbox",
            true,
            "combobox-listbox",
            true,
        ),
        (
            "closed popup: controls nothing",
            false,
            "combobox-listbox",
            false,
        ),
        (
            "a name no node has: controls nothing",
            true,
            "nobody",
            false,
        ),
    ];

    #[crate::test]
    fn controls_names_a_node_by_its_accessibility_id(cx: &mut TestAppContext) {
        for (name, open, controls, expected) in CONTROLS {
            let (_, cx) = cx.add_window_view(move |_, cx| Combobox {
                field: cx.focus_handle(),
                other: cx.focus_handle(),
                open,
                highlighted: &[],
                controls,
            });
            cx.simulate_a11y_activation();
            let update = last_update(cx);
            let (_, field) = node(&update, Role::ComboBox, 0).expect("field node");
            let listbox = node(&update, Role::ListBox, 0).map(|(id, _)| vec![id]);
            assert_eq!(
                field.controls().to_vec(),
                listbox.filter(|_| expected).unwrap_or_default(),
                "{name}"
            );
        }
    }
}
