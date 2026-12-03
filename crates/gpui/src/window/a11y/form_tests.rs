//! The property setters (`aria_has_popup`, `aria_autocomplete`, `aria_invalid`, `aria_required`,
//! `aria_disabled`, `aria_busy`, `aria_modal`, `aria_hidden`) reach the tree a window sends its adapter: one row per setter, drawn on the test platform and read from its tree updates.

use crate::{
    Context, InteractiveElement as _, IntoElement, Render, StatefulInteractiveElement as _,
    TestAppContext, Window, div,
};
use accesskit::{AutoComplete, HasPopup, Invalid, Node, Role};

/// What the field sets, one setter a row.
#[derive(Copy, Clone)]
enum Setter {
    HasPopup(HasPopup),
    AutoComplete(AutoComplete),
    Invalid(bool),
    Required(bool),
    Disabled(bool),
    Busy(bool),
    Modal(bool),
    Hidden(bool),
}

struct Field(Setter);

impl Render for Field {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let field = div().id("field").role(Role::ComboBox);
        match self.0 {
            Setter::HasPopup(has_popup) => field.aria_has_popup(has_popup),
            Setter::AutoComplete(auto_complete) => field.aria_autocomplete(auto_complete),
            Setter::Invalid(invalid) => field.aria_invalid(invalid),
            Setter::Required(required) => field.aria_required(required),
            Setter::Disabled(disabled) => field.aria_disabled(disabled),
            Setter::Busy(busy) => field.aria_busy(busy),
            Setter::Modal(modal) => field.aria_modal(modal),
            Setter::Hidden(hidden) => field.aria_hidden(hidden),
        }
    }
}

type Check = fn(&Node) -> bool;

/// (row name, the setter, what the field's node must say). To cover a new setter, add a `Setter` and a row.
const ROWS: [(&str, Setter, Check); 13] = [
    ("has popup: menu", Setter::HasPopup(HasPopup::Menu), |n| {
        n.has_popup() == Some(HasPopup::Menu)
    }),
    (
        "has popup: listbox",
        Setter::HasPopup(HasPopup::Listbox),
        |n| n.has_popup() == Some(HasPopup::Listbox),
    ),
    (
        "has popup: dialog",
        Setter::HasPopup(HasPopup::Dialog),
        |n| n.has_popup() == Some(HasPopup::Dialog),
    ),
    (
        "autocomplete: list",
        Setter::AutoComplete(AutoComplete::List),
        |n| n.auto_complete() == Some(AutoComplete::List),
    ),
    ("invalid", Setter::Invalid(true), |n| {
        n.invalid() == Some(Invalid::True)
    }),
    ("valid: no invalid flag", Setter::Invalid(false), |n| {
        n.invalid().is_none()
    }),
    ("required", Setter::Required(true), |n| n.is_required()),
    ("not required", Setter::Required(false), |n| {
        !n.is_required()
    }),
    ("disabled", Setter::Disabled(true), |n| n.is_disabled()),
    ("enabled", Setter::Disabled(false), |n| !n.is_disabled()),
    ("busy", Setter::Busy(true), |n| n.is_busy()),
    ("modal", Setter::Modal(true), |n| n.is_modal()),
    ("hidden", Setter::Hidden(true), |n| n.is_hidden()),
];

#[crate::test]
fn form_setters_reach_the_tree(cx: &mut TestAppContext) {
    for (name, setter, check) in ROWS {
        let (_, cx) = cx.add_window_view(move |_, _| Field(setter));
        cx.simulate_a11y_activation();
        let field = cx
            .a11y_tree_updates()
            .pop()
            .and_then(|update| {
                update
                    .nodes
                    .into_iter()
                    .find(|(_, node)| node.role() == Role::ComboBox)
            })
            .map(|(_, node)| node)
            .expect("the field has a node");
        assert!(check(&field), "{name}: {field:?}");
    }
}
