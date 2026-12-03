//! The form and state properties GPUI's builder lacked (`aria_has_popup`, `aria_autocomplete`, `aria_invalid`,
//! `aria_required`, `aria_disabled`, `aria_busy`, `aria_modal`, `aria_hidden`): what an element set, and how it
//! reaches its AccessKit node. Kept out of div.rs so the hook there stays one field and one call.

use accesskit::{AutoComplete, HasPopup, Invalid, Node};

/// What an element's form setters said; each is off until set.
#[derive(Default)]
pub(crate) struct FormProperties {
    pub(crate) has_popup: Option<HasPopup>,
    pub(crate) auto_complete: Option<AutoComplete>,
    pub(crate) invalid: bool,
    pub(crate) required: bool,
    pub(crate) disabled: bool,
    pub(crate) busy: bool,
    pub(crate) modal: bool,
    pub(crate) hidden: bool,
}

type Flag = (fn(&FormProperties) -> bool, fn(&mut Node));

/// (is it set, the node's setter) for each on/off property. To add one, add a field and a row.
const FLAGS: [Flag; 6] = [
    (|p| p.required, Node::set_required),
    (|p| p.disabled, Node::set_disabled),
    (|p| p.busy, Node::set_busy),
    (|p| p.modal, Node::set_modal),
    (|p| p.hidden, Node::set_hidden),
    (|p| p.invalid, |node| node.set_invalid(Invalid::True)),
];

impl FormProperties {
    /// Writes what was set onto the element's node.
    pub(crate) fn write(&self, node: &mut Node) {
        if let Some(has_popup) = self.has_popup {
            node.set_has_popup(has_popup);
        }
        if let Some(auto_complete) = self.auto_complete {
            node.set_auto_complete(auto_complete);
        }
        for (is_set, set) in FLAGS {
            if is_set(self) {
                set(node);
            }
        }
    }
}
