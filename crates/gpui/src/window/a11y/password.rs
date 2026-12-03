//! Password text masked before any tree leaves GPUI: the window's and every native view's grafted tree.
//!
//! Ported from AccessKit consumer/src/node.rs (`PASSWORD_MASKING_CHARACTER`, `write_password_value`) and
//! consumer/src/text.rs (`text_runs_need_masking`) @ accesskit_consumer-v0.39.2 (AccessKit #841). Copyright 2021 The
//! AccessKit Authors. MIT OR Apache-2.0, see third_party/accesskit/.
//!
//! GPUI's adapters are on accesskit_consumer 0.38, which hands a `PasswordInput`'s value and text runs to screen
//! readers as they are: UIA's Value pattern, AX's `AXValue` and AT-SPI's Text interface read the password. 0.39
//! masks them when it reads them; here each tree is masked as a whole just before it is sent (the window's when its
//! frame ends, a graft when the app sets it), so every adapter (and the debug dump) sees the mask, and a node changed
//! after it was pushed (`A11ySubtreeBuilder::parent_node`) is masked too. Differences: every character is masked,
//! always, which makes masking idempotent (AccessKit leaves a value with no two different characters as it is, taking
//! it as masked already, and so shows "a", "1111" or the first typed character); a text run is masked when a password
//! input is among its ancestors; a masked run's character lengths are rewritten to the mask's and its word starts
//! dropped (AccessKit maps offsets instead, and ignores word starts in a password).

use accesskit::{NodeId, Role, TreeUpdate};
use gpui_util::collections::FxHashMap;

/// What a password field shows for each of its characters.
pub const PASSWORD_MASKING_CHARACTER: char = '\u{2022}';

/// Masks every password input's value in `update`, and the text runs inside one.
pub(crate) fn mask_passwords(update: &mut TreeUpdate) {
    let parents: FxHashMap<NodeId, NodeId> = update
        .nodes
        .iter()
        .flat_map(|(id, node)| node.children().iter().map(move |child| (*child, *id)))
        .collect();
    let roles: FxHashMap<NodeId, Role> = update
        .nodes
        .iter()
        .map(|(id, node)| (*id, node.role()))
        .collect();
    // Bounded by the node count: a malformed tree's parent cycle ends the walk.
    let in_password = |id: NodeId| {
        std::iter::successors(parents.get(&id), |parent| parents.get(parent))
            .take(roles.len())
            .any(|ancestor| roles.get(ancestor) == Some(&Role::PasswordInput))
    };
    for (id, node) in &mut update.nodes {
        let Some(value) = node.value() else {
            continue;
        };
        let mask: String = value.chars().map(|_| PASSWORD_MASKING_CHARACTER).collect();
        match node.role() {
            Role::PasswordInput => node.set_value(mask),
            Role::TextRun if in_password(*id) => {
                node.set_character_lengths(
                    mask.chars()
                        .map(|character| character.len_utf8() as u8)
                        .collect::<Vec<_>>(),
                );
                node.clear_word_starts();
                node.set_value(mask);
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::A11yNodeBuilder;
    use super::*;

    fn text_node(role: Role, text: &str) -> accesskit::Node {
        let mut node = accesskit::Node::new(role);
        node.set_value(text);
        node.set_character_lengths(text.chars().map(|c| c.len_utf8() as u8).collect::<Vec<_>>());
        node
    }

    fn mask(text: &str) -> String {
        text.chars().map(|_| PASSWORD_MASKING_CHARACTER).collect()
    }

    // AccessKit's test name (or ours), the field's role, its value, the value an app sets after pushing it (through
    // `A11ySubtreeBuilder::parent_node`), a text run in it → the field's and the run's value as sent. To add a case,
    // add a row.
    #[test]
    fn password_text_is_masked() {
        const M3: &str = "\u{2022}\u{2022}\u{2022}";
        let rows: [(&str, Role, &str, Option<&str>, &str, &str, &str); 9] = [
            (
                "unmasked_password_value_is_masked",
                Role::PasswordInput,
                "a\u{1f44d}b",
                None,
                "a\u{1f44d}b",
                M3,
                M3,
            ),
            (
                "one character",
                Role::PasswordInput,
                "a",
                None,
                "a",
                "\u{2022}",
                "\u{2022}",
            ),
            (
                "the first typed character",
                Role::PasswordInput,
                "",
                Some("p"),
                "p",
                "\u{2022}",
                "\u{2022}",
            ),
            (
                "one character repeated",
                Role::PasswordInput,
                "1111",
                None,
                "1111",
                &mask("1111"),
                &mask("1111"),
            ),
            (
                "a masked value stays masked",
                Role::PasswordInput,
                M3,
                None,
                M3,
                M3,
                M3,
            ),
            (
                "set after it was pushed",
                Role::PasswordInput,
                "",
                Some("hunter2"),
                "",
                &mask("hunter2"),
                "",
            ),
            (
                "text_input_value_is_not_masked",
                Role::TextInput,
                "a\u{1f44d}b",
                None,
                "a\u{1f44d}b",
                "a\u{1f44d}b",
                "a\u{1f44d}b",
            ),
            (
                "unmasked_password_text_is_masked (one run)",
                Role::PasswordInput,
                "",
                None,
                "a\u{1f44d}b",
                "",
                M3,
            ),
            (
                "a run outside a password input",
                Role::GenericContainer,
                "",
                None,
                "abc",
                "",
                "abc",
            ),
        ];
        for (name, role, value, set_later, run, want_value, want_run) in rows {
            let mut builder = A11yNodeBuilder::new();
            builder.begin_frame(None);
            let (field, text_run) = (NodeId(1), NodeId(2));
            assert!(builder.push(field, text_node(role, value)), "{name}");
            if let (Some(later), Some(node)) = (set_later, builder.current_node_mut()) {
                node.set_value(later);
            }
            let mut run_node = text_node(Role::TextRun, run);
            run_node.set_word_starts([0u8]);
            assert!(builder.push_leaf(text_run, run_node), "{name}");
            builder.pop();
            let update = builder.finalize();
            let find = |id| {
                &update
                    .nodes
                    .iter()
                    .find(|(node_id, _)| *node_id == id)
                    .expect("added above")
                    .1
            };
            assert_eq!(
                find(field).value().unwrap_or(""),
                want_value,
                "{name}: field"
            );
            let run_node = find(text_run);
            assert_eq!(run_node.value(), Some(want_run), "{name}: run");
            let lengths: Vec<u8> = want_run.chars().map(|c| c.len_utf8() as u8).collect();
            assert_eq!(
                run_node.character_lengths(),
                lengths.as_slice(),
                "{name}: run lengths"
            );
            let in_password = role == Role::PasswordInput;
            assert_eq!(
                run_node.word_starts().is_empty(),
                in_password,
                "{name}: run word starts"
            );
        }
    }
}
