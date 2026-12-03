//! The order a prompt's answers become NSAlert buttons, and which one takes Space.
//!
//! NSAlert makes its first button the default (Return, drawn as the primary button) and lays the rest out after it,
//! as React Native macOS's `RCTAlertManager` adds them; a button's tag maps the response back to the answer, as its
//! `NSAlertFirstButtonReturn` offset does. GPUI's answers come in any order (Zed: "Save, Don't Save, Cancel"; an app
//! writing iOS's order: "Cancel, Delete"), so the order is decided here, the same rule as gpui_ios's alert: the first
//! answer that is not a cancel is the default, then the first cancel (Escape), then the others in their order.

use gpui::PromptButton;

/// The answers' indices in the order NSAlert adds them: the default, the cancel, then the rest.
pub(super) fn alert_order(answers: &[PromptButton]) -> Vec<usize> {
    let default = answers.iter().position(|answer| !answer.is_cancel());
    let cancel = answers.iter().position(PromptButton::is_cancel);
    let rest = (0..answers.len()).filter(|ix| Some(*ix) != default && Some(*ix) != cancel);
    default.into_iter().chain(cancel).chain(rest).collect()
}

/// The button that takes the keyboard focus (Space): the last answer that is neither a cancel nor the default, so
/// the middle button of "Save, Don't Save, Cancel" is reachable from the keyboard. `None` leaves AppKit's focus.
pub(super) fn initial_focus(answers: &[PromptButton]) -> Option<usize> {
    let default = answers.iter().position(|answer| !answer.is_cancel());
    (0..answers.len())
        .rev()
        .find(|ix| !answers[*ix].is_cancel() && Some(*ix) != default)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prompt_button_rows() {
        let ok = PromptButton::new;
        let cancel = PromptButton::cancel;
        // (name, answers, NSAlert's order, the focused answer)
        let rows = [
            (
                "Zed's order keeps its default first",
                vec![ok("Save"), ok("Don't Save"), cancel("Cancel")],
                vec![0, 2, 1],
                Some(1),
            ),
            (
                "iOS's order: the action is the default, Cancel keeps Escape",
                vec![cancel("Cancel"), ok("Delete")],
                vec![1, 0],
                None,
            ),
            (
                "cancel in the middle",
                vec![ok("Keep"), cancel("Cancel"), ok("Discard")],
                vec![0, 1, 2],
                Some(2),
            ),
            ("one answer", vec![ok("OK")], vec![0], None),
            ("only a cancel", vec![cancel("Close")], vec![0], None),
            (
                "two cancels: the first is the cancel",
                vec![cancel("Back"), ok("Go"), cancel("Close")],
                vec![1, 0, 2],
                None,
            ),
            ("no answers", vec![], vec![], None),
        ];
        for (name, answers, order, focus) in rows {
            assert_eq!(alert_order(&answers), order, "{name}: order");
            assert_eq!(initial_focus(&answers), focus, "{name}: focus");
        }
    }
}
