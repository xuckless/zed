//! Where an edit the browser applied to the IME mirror lands in the document.
//!
//! `infer_edit` diffs the mirror's value before and after the edit, so an edit that replaces a
//! selection with text sharing its first or last characters (selecting "#3B82F6" and typing
//! "#ff0000") comes back narrower than the selection: the shared "#" is not part of it. The edit
//! still lands relative to the element's pre-edit selection, never at mirror offsets (they go stale
//! in a collaborative document): each end of the replaced range keeps its signed distance from
//! the matching end of the element's selection, applied to the app's selection queried in the
//! same callback. The upstream rule only moved the ends outward (text removed before or after the
//! selection), so a narrower edit still replaced the whole selection and dropped the shared text.
//!
//! Parallax patch 0134. Upstream could take it as is.

use std::ops::Range;

/// The document range `replaced` (UTF-16 units in the mirror) stands for, given the element's
/// selection before the edit and the app's selection now (UTF-16 units in the document).
pub(crate) fn edit_range(
    replaced: Range<usize>,
    element_selection: (u32, u32),
    app_selection: Range<usize>,
) -> Range<usize> {
    let (selection_start, selection_end) = element_selection;
    let shift = |app: usize, element: u32, mirror: usize| {
        (app as i64 + mirror as i64 - i64::from(element)).max(0) as usize
    };
    let start = shift(app_selection.start, selection_start, replaced.start);
    let end = shift(app_selection.end, selection_end, replaced.end).max(start);
    start..end
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edits_land_relative_to_the_selection() {
        // (name, replaced in the mirror, element selection, app selection, document range)
        let rows = [
            ("typing at a caret", 3..3, (3, 3), 10..10, 10..10),
            ("backspace before a caret", 2..3, (3, 3), 10..10, 9..10),
            ("forward delete after a caret", 3..4, (3, 3), 10..10, 10..11),
            (
                "replacing the whole selection",
                0..7,
                (0, 7),
                20..27,
                20..27,
            ),
            (
                "a word deleted across the caret",
                1..5,
                (3, 3),
                10..10,
                8..12,
            ),
            // Select all of "#3B82F6", insert "#ff0000": the diff keeps the shared "#".
            (
                "a replacement sharing its first character",
                1..7,
                (0, 7),
                0..7,
                1..7,
            ),
            (
                "a replacement sharing its last character",
                0..3,
                (0, 4),
                5..9,
                5..8,
            ),
            (
                "a mirror window offset into the document",
                4..6,
                (4, 6),
                104..106,
                104..106,
            ),
            ("never before the document start", 0..2, (3, 3), 2..2, 0..1),
        ];
        for (name, replaced, element, app, expected) in rows {
            assert_eq!(edit_range(replaced, element, app), expected, "{name}");
        }
    }
}
