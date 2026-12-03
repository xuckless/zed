//! The `key_char` of a named key that is text to macOS: Enter's "\n" and Tab's "\t" (AppKit's `characters`). GPUI
//! reads a keystroke with no `key_char` as an IME composition (`Keystroke::is_ime_in_progress`), so without these
//! every Enter and Tab on the web looked like one and widgets that skip compositions dropped them. Pure, so it is
//! tested on any host; `events.rs` reads the browser's event and asks here.

/// GPUI key → its `key_char`, as macOS gives it. To add a key, add a row.
const NAMED_KEY_CHARS: [(&str, &str); 2] = [("enter", "\n"), ("tab", "\t")];

/// The `key_char` of a named key, or `None`: not a row, or the key arrives during an IME composition (the browser's
/// `isComposing`), where it confirms or moves the composition rather than being typed, as macOS's marked text keeps
/// it from the app.
pub(crate) fn named_key_char(gpui_key: &str, composing: bool) -> Option<String> {
    if composing {
        return None;
    }
    NAMED_KEY_CHARS
        .iter()
        .find(|(key, _)| *key == gpui_key)
        .map(|(_, key_char)| key_char.to_string())
}

/// Whether the platform inserts this `key_char` as text when no binding takes the keystroke, or the software
/// keyboard edits it into the IME mirror: control characters (Enter's, Tab's) never are, as on macOS, where they
/// become commands (`insertNewline:`, `insertTab:`).
pub(crate) fn inserts_text(key_char: &str) -> bool {
    !key_char.chars().any(char::is_control)
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{Keystroke, Modifiers};

    #[test]
    fn named_key_chars() {
        // (name, GPUI key, composing) → key_char.
        let rows: [(&str, &str, bool, Option<&str>); 6] = [
            ("Enter is a line feed, as on macOS", "enter", false, Some("\n")),
            ("Tab is a tab, as on macOS", "tab", false, Some("\t")),
            ("Enter confirming a composition is not typed", "enter", true, None),
            ("Tab during a composition is not typed", "tab", true, None),
            ("a key without a row has none here", "escape", false, None),
            ("an arrow has none", "left", false, None),
        ];
        for (name, key, composing, expected) in rows {
            assert_eq!(named_key_char(key, composing).as_deref(), expected, "{name}");
        }
    }

    #[test]
    fn enter_and_tab_are_not_compositions() {
        // The bug: a keystroke without a key_char is an IME composition to GPUI.
        for (key, modifiers) in [
            ("enter", Modifiers::none()),
            ("tab", Modifiers::none()),
            ("tab", Modifiers::shift()),
        ] {
            let keystroke = Keystroke {
                modifiers,
                key: key.into(),
                key_char: named_key_char(key, false),
            };
            assert!(!keystroke.is_ime_in_progress(), "{key} {modifiers:?}");
        }
    }

    #[test]
    fn control_characters_are_not_inserted() {
        let rows: [(&str, &str, bool); 5] = [
            ("a letter", "a", true),
            ("a space", " ", true),
            ("an accented letter", "é", true),
            ("Enter's line feed", "\n", false),
            ("Tab's tab", "\t", false),
        ];
        for (name, key_char, expected) in rows {
            assert_eq!(inserts_text(key_char), expected, "{name}");
        }
    }
}
