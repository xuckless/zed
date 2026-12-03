use super::native_view_state::{KeyboardEvent, KeyboardInput};
use super::window::{IosWindowState, WindowReference};
use gpui::{
    Autocapitalize, AutofillHint, KeyboardType, PlatformInputHandler, TextInputAction,
    TextInputConfiguration, TextInputStateChange, px,
};
use objc2::rc::{Retained, Weak};
use objc2::runtime::{AnyObject, ProtocolObject, Sel};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, Message, define_class, msg_send, sel};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_foundation::{
    NSArray, NSAttributedStringKey, NSComparisonResult, NSCopying, NSDictionary,
    NSObjectNSDelayedPerforming, NSObjectProtocol, NSRange, NSSet, NSString, ns_string,
};
use objc2_ui_kit::*;
use std::{
    cell::{Cell, RefCell},
    ops::Range,
    rc::Rc,
};

struct TextPositionIvars {
    offset: usize,
    session: Rc<()>,
}

define_class!(
    #[unsafe(super = UITextPosition)]
    #[thread_kind = MainThreadOnly]
    #[name = "GPUITextPosition"]
    #[ivars = TextPositionIvars]
    struct TextPosition;
    unsafe impl NSObjectProtocol for TextPosition {}
);

impl TextPosition {
    fn new(
        offset: usize,
        session: Rc<()>,
        main_thread: MainThreadMarker,
    ) -> Retained<UITextPosition> {
        let this = Self::alloc(main_thread).set_ivars(TextPositionIvars { offset, session });
        let this: Retained<Self> = unsafe { msg_send![super(this), init] };
        this.into_super()
    }
}

struct TextRangeIvars {
    range: Range<usize>,
    session: Rc<()>,
}

define_class!(
    #[unsafe(super = UITextRange)]
    #[thread_kind = MainThreadOnly]
    #[name = "GPUITextRange"]
    #[ivars = TextRangeIvars]
    struct TextRange;
    unsafe impl NSObjectProtocol for TextRange {}
    impl TextRange {
        #[unsafe(method_id(start))]
        fn start(&self) -> Retained<UITextPosition> {
            TextPosition::new(self.ivars().range.start, self.ivars().session.clone(), self.mtm())
        }
        #[unsafe(method_id(end))]
        fn end(&self) -> Retained<UITextPosition> {
            TextPosition::new(self.ivars().range.end, self.ivars().session.clone(), self.mtm())
        }
        #[unsafe(method(isEmpty))]
        fn is_empty(&self) -> bool { self.ivars().range.is_empty() }
    }
);

impl TextRange {
    fn new(
        range: Range<usize>,
        session: Rc<()>,
        main_thread: MainThreadMarker,
    ) -> Retained<UITextRange> {
        let this = Self::alloc(main_thread).set_ivars(TextRangeIvars { range, session });
        let this: Retained<Self> = unsafe { msg_send![super(this), init] };
        this.into_super()
    }
}

struct SelectionRectIvars {
    rect: CGRect,
    contains_start: bool,
    contains_end: bool,
}

define_class!(
    #[unsafe(super = UITextSelectionRect)]
    #[thread_kind = MainThreadOnly]
    #[name = "GPUITextSelectionRect"]
    #[ivars = SelectionRectIvars]
    struct SelectionRect;
    unsafe impl NSObjectProtocol for SelectionRect {}
    impl SelectionRect {
        #[unsafe(method(rect))]
        fn rect(&self) -> CGRect { self.ivars().rect }
        #[unsafe(method(containsStart))]
        fn contains_start(&self) -> bool { self.ivars().contains_start }
        #[unsafe(method(containsEnd))]
        fn contains_end(&self) -> bool { self.ivars().contains_end }
        #[unsafe(method(isVertical))]
        fn is_vertical(&self) -> bool { false }
        #[unsafe(method(writingDirection))]
        fn writing_direction(&self) -> NSWritingDirection { NSWritingDirection::Natural }
    }
);

define_class!(
    // Ported from flutter/flutter FlutterTextInputPlugin.mm's `FlutterTokenizer` @ 3.50.1.
    // Copyright 2014 The Flutter Authors. BSD-3-Clause, see third_party/flutter/LICENSE.
    #[unsafe(super(UITextInputStringTokenizer, objc2_foundation::NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "GPUITextInputTokenizer"]
    #[ivars = Weak<TextInputView>]
    struct Tokenizer;
    unsafe impl NSObjectProtocol for Tokenizer {}
    unsafe impl UITextInputTokenizer for Tokenizer {
        #[unsafe(method_id(rangeEnclosingPosition:withGranularity:inDirection:))]
        fn range_enclosing_position(&self, position: &UITextPosition, granularity: UITextGranularity, direction: UITextDirection) -> Option<Retained<UITextRange>> {
            if granularity == UITextGranularity::Line {
                // The default UITextInputStringTokenizer does not handle line granularity correctly.
                self.ivars().load().and_then(|view| view.line_enclosing_position(position, direction))
            } else {
                unsafe { msg_send![super(self), rangeEnclosingPosition: position, withGranularity: granularity, inDirection: direction] }
            }
        }
    }
);

define_class!(
    // UIKit's caret for a field whose app paints its own: an empty view, so it draws nothing whatever frame, alpha
    // or hidden flag UIKit gives it. Flutter hides UIKit's caret with a clear `insertionPointColor` below iOS 17 only
    // (on iOS 17+ that colour also fills the selected IME candidate, flutter/flutter#132548); on iOS 17+ the
    // selection display interaction's caret is this view instead.
    #[unsafe(super(UIView, UIResponder, objc2_foundation::NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "GPUIEmptyTextCursorView"]
    #[ivars = Cell<bool>]
    struct EmptyCursorView;
    unsafe impl NSObjectProtocol for EmptyCursorView {}
    unsafe impl UICoordinateSpace for EmptyCursorView {}
    unsafe impl UITextCursorView for EmptyCursorView {
        #[unsafe(method(isBlinking))]
        fn is_blinking(&self) -> bool { self.ivars().get() }
        #[unsafe(method(setBlinking:))]
        fn set_blinking(&self, blinking: bool) { self.ivars().set(blinking) }
        #[unsafe(method(resetBlinkAnimation))]
        fn reset_blink_animation(&self) {}
    }
);

pub(super) struct TextInputIvars {
    window: WindowReference,
    input_field: Cell<Option<gpui::FocusId>>,
    session: RefCell<Rc<()>>,
    configuration: RefCell<TextInputConfiguration>,
    delegate: RefCell<Weak<ProtocolObject<dyn UITextInputDelegate>>>,
    marked_style: RefCell<Option<Retained<NSDictionary<NSAttributedStringKey, AnyObject>>>>,
    keyboard_desired: Cell<bool>,
    keyboard_eligible: Cell<bool>,
    keyboard_input: Cell<KeyboardInput>,
    reconciling_responder: Cell<bool>,
    update_pending: Cell<bool>,
    configuration_changed: Cell<bool>,
    selection_changed: Cell<bool>,
    content_changed: Cell<bool>,
    native_edit: Cell<bool>,
    temporarily_deleted_composed_character: RefCell<Option<Retained<NSString>>>,
    /// UIKit's selection UI (`sync_text_interaction`), installed while this view is first responder.
    text_interaction: RefCell<Option<Retained<UITextInteraction>>>,
}

define_class!(
    #[unsafe(super = UIView)]
    #[thread_kind = MainThreadOnly]
    #[name = "GPUITextInputView"]
    #[ivars = TextInputIvars]
    pub(super) struct TextInputView;

    unsafe impl NSObjectProtocol for TextInputView {}

    impl TextInputView {
        #[unsafe(method(canBecomeFirstResponder))]
        fn can_become_first_responder(&self) -> bool {
            self.ivars().keyboard_desired.get()
                && self.ivars().keyboard_eligible.get()
                && self.ivars().keyboard_input.get() == KeyboardInput::Gpui
        }

        // UIKit can make this view first responder itself (not only `reconcileTextInput`), so the selection UI comes
        // with the responder wherever it starts.
        #[unsafe(method(becomeFirstResponder))]
        fn become_first_responder(&self) -> bool {
            // SAFETY: UIResponder's own `becomeFirstResponder`, on the main thread.
            let became: bool = unsafe { msg_send![super(self), becomeFirstResponder] };
            self.sync_text_interaction();
            became
        }

        #[unsafe(method(resignFirstResponder))]
        fn resign_first_responder(&self) -> bool {
            let was_first_responder = self.isFirstResponder();
            let resigned: bool = unsafe { msg_send![super(self), resignFirstResponder] };
            if resigned && was_first_responder && !self.ivars().reconciling_responder.get() {
                // UIKit can end native editing or transfer it to another view
                // without changing GPUI focus. A repaint must not reclaim it.
                self.ivars().keyboard_desired.set(false);
                self.ivars().keyboard_eligible.set(false);
            }
            self.sync_text_interaction();
            resigned
        }

        // This view covers GPUI's view. While editing, touches on the field's text hit it, for UITextInteraction's
        // gestures; the rest, and every touch while not editing, reach GPUI's view (or UIKit's selection views).
        // The text is where the app's rects for the whole document are (`selectionRectsForRange:`), not wherever
        // `character_index_for_point` answers: an app may clamp that to the nearest character for any point.
        #[unsafe(method_id(hitTest:withEvent:))]
        fn hit_test(&self, point: CGPoint, event: Option<&UIEvent>) -> Option<Retained<UIView>> {
            let editing = self.ivars().text_interaction.borrow().is_some();
            let on_text = editing && (self.on_text(point) || self.near_selection_end(point));
            if on_text {
                Some(self.retain().into_super())
            } else {
                let hit: Option<Retained<UIView>> =
                    unsafe { msg_send![super(self), hitTest: point, withEvent: event] };
                hit.filter(|hit| !std::ptr::eq(Retained::as_ptr(hit).cast::<TextInputView>(), self))
            }
        }

        // Ported from flutter/flutter FlutterTextInputPlugin.mm @ 3.50.1: "Forward touches to the viewResponder to
        // allow tapping inside the UITextField as normal." GPUI's view is the superview. Copyright 2014 The Flutter
        // Authors. BSD-3-Clause, see third_party/flutter/LICENSE.
        #[unsafe(method(touchesBegan:withEvent:))]
        fn touches_began(&self, touches: &NSSet<UITouch>, event: Option<&UIEvent>) {
            if let Some(view) = self.superview() { view.touchesBegan_withEvent(touches, event); }
        }

        #[unsafe(method(touchesMoved:withEvent:))]
        fn touches_moved(&self, touches: &NSSet<UITouch>, event: Option<&UIEvent>) {
            if let Some(view) = self.superview() { view.touchesMoved_withEvent(touches, event); }
        }

        #[unsafe(method(touchesEnded:withEvent:))]
        fn touches_ended(&self, touches: &NSSet<UITouch>, event: Option<&UIEvent>) {
            if let Some(view) = self.superview() { view.touchesEnded_withEvent(touches, event); }
        }

        #[unsafe(method(touchesCancelled:withEvent:))]
        fn touches_cancelled(&self, touches: &NSSet<UITouch>, event: Option<&UIEvent>) {
            if let Some(view) = self.superview() { view.touchesCancelled_withEvent(touches, event); }
        }

        // Ported from flutter/flutter FlutterTextInputPlugin.mm @ 3.50.1 (`selectionHighlightColor`): "Prevent UIKit
        // from showing selection handles or highlights." The app paints its own selection; UIKit's handles stay
        // (Flutter's clear `selectionBarColor` is not ported: GPUI apps have no handles of their own on iOS).
        // Copyright 2014 The Flutter Authors. BSD-3-Clause, see third_party/flutter/LICENSE.
        #[unsafe(method_id(selectionHighlightColor))]
        fn selection_highlight_color(&self) -> Retained<AnyObject> {
            // SAFETY: `+[UIColor clearColor]` returns a UIColor, on the main thread.
            unsafe { msg_send![objc2::class!(UIColor), clearColor] }
        }

        #[unsafe(method(reconcileTextInput))]
        fn reconcile_text_input(&self) {
            self.ivars().update_pending.set(false);
            let eligible = self.ivars().keyboard_desired.get()
                && self.with_handler(|handler| {
                    if !handler.query_accepts_focused_text_input() { return false; }
                    let Some(document) = document_range(handler) else { return false; };
                    handler.selected_text_range(false)
                        .is_some_and(|selection| contains_range(&document, &selection.range))
                }).unwrap_or(false);
            self.ivars().keyboard_eligible.set(eligible);
            if self.canBecomeFirstResponder() {
                if !self.isFirstResponder() { self.becomeFirstResponder(); }
            } else if self.isFirstResponder() {
                let previous = self.ivars().reconciling_responder.replace(true);
                self.resignFirstResponder();
                self.ivars().reconciling_responder.set(previous);
            }
            self.sync_text_interaction();
            if self.ivars().configuration_changed.replace(false) && self.isFirstResponder() {
                self.reloadInputViews();
            }
            let content_changed = self.ivars().content_changed.replace(false);
            let selection_changed = self.ivars().selection_changed.replace(false);
            if content_changed || selection_changed {
                if let Some(delegate) = self.inputDelegate() {
                    let input = Some(ProtocolObject::from_ref(self));
                    // GPUI only reports post-edit invalidation. Defer until its
                    // Window borrow is released before UIKit queries the handler.
                    if content_changed { delegate.textWillChange(input); }
                    delegate.selectionWillChange(input);
                    delegate.selectionDidChange(input);
                    if content_changed { delegate.textDidChange(input); }
                }
            }
        }

        // Ported from flutter/flutter FlutterTextInputPlugin.mm `-canPerformAction:withSender:` and its
        // UIResponderStandardEditActions overrides @ 3.50.1. Copyright 2014 The Flutter Authors. BSD-3-Clause, see
        // third_party/flutter/LICENSE. UIKit's edit menu (UITextInteraction) and hardware shortcuts send these.
        #[unsafe(method(canPerformAction:withSender:))]
        fn can_perform_action(&self, action: Sel, sender: Option<&AnyObject>) -> bool {
            if action == sel!(paste:) {
                // Forbid pasting images, memojis, or other non-string content.
                // SAFETY: the pasteboard is read on the main thread.
                unsafe { pasteboard().hasStrings() }
            } else if action == sel!(copy:) || action == sel!(cut:) || action == sel!(delete:) {
                // Flutter's framework turns copy and cut off for obscured text (`EditableTextState.copyEnabled`,
                // `cutEnabled`).
                let secret = action != sel!(delete:) && self.ivars().configuration.borrow().secure;
                !secret && self.selected_text().is_some_and(|text| text.length() > 0)
            } else if action == sel!(selectAll:) {
                self.hasText()
            } else if action == sel!(captureTextFromCamera:) {
                true
            } else {
                unsafe { msg_send![super(self), canPerformAction: action, withSender: sender] }
            }
        }

        #[unsafe(method(cut:))]
        fn cut_action(&self, _sender: Option<&AnyObject>) {
            self.edit_action(true, || {
                let Some(range) = self.selectedTextRange() else { return; };
                // SAFETY: the pasteboard is written on the main thread.
                unsafe { pasteboard().setString(self.textInRange(&range).as_deref()) };
                self.replaceRange_withText(&range, ns_string!(""));
            });
        }

        #[unsafe(method(copy:))]
        fn copy_action(&self, _sender: Option<&AnyObject>) {
            // SAFETY: the pasteboard is written on the main thread.
            unsafe { pasteboard().setString(self.selected_text().as_deref()) };
        }

        #[unsafe(method(paste:))]
        fn paste_action(&self, _sender: Option<&AnyObject>) {
            self.edit_action(true, || {
                // SAFETY: the pasteboard is read on the main thread.
                if let Some(pasteboard_string) = unsafe { pasteboard().string() } {
                    self.insertText(&pasteboard_string);
                }
            });
        }

        #[unsafe(method(delete:))]
        fn delete_action(&self, _sender: Option<&AnyObject>) {
            self.edit_action(true, || {
                if let Some(range) = self.selectedTextRange() {
                    self.replaceRange_withText(&range, ns_string!(""));
                }
            });
        }

        #[unsafe(method(selectAll:))]
        fn select_all_action(&self, _sender: Option<&AnyObject>) {
            self.edit_action(false, || {
                let all = self.textRangeFromPosition_toPosition(&self.beginningOfDocument(), &self.endOfDocument());
                self.setSelectedTextRange(all.as_deref());
            });
        }
    }

    unsafe impl UIKeyInput for TextInputView {
        #[unsafe(method(hasText))]
        fn has_text(&self) -> bool {
            self.document_range().is_some_and(|range| !range.is_empty())
        }
        #[unsafe(method(insertText:))]
        fn insert_text(&self, text: &NSString) {
            // Workaround for https://github.com/flutter/flutter/issues/111494: after an emoji is deleted, iOS can
            // insert only its first UTF-16 unit (no UTF-8 form); insert the whole deleted character instead.
            let partial = |cached: &Retained<NSString>| {
                text.length() == 1 && is_surrogate(text.characterAtIndex(0)) && text.characterAtIndex(0) == cached.characterAtIndex(0)
            };
            let cached = self.ivars().temporarily_deleted_composed_character.borrow().clone().filter(partial);
            if cached.is_some() {
                self.ivars().temporarily_deleted_composed_character.take();
            }
            let text = cached.map_or_else(|| lossy_string(text), |cached| lossy_string(&cached));
            self.edit(|handler| handler.replace_text_in_range(None, &text));
        }
        #[unsafe(method(deleteBackward))]
        fn delete_backward(&self) {
            let mut deleted_emoji = None;
            self.edit(|handler| {
                let Some(selection) = handler.selected_text_range(false) else { return; };
                let mut range = selection.range;
                if range.is_empty() {
                    let start = handler.text_input_editable_range().map_or(0, |range| range.start);
                    if range.start <= start { return; }
                    let Some(text) = read_text(handler, start..range.start) else { return; };
                    let last = text.length() - 1;
                    let Some(character) = composed_character_range(&text, last) else { return; };
                    // When deleting Thai vowel, delete only a part of grapheme cluster because it is the expected
                    // behavior of Thai input (flutter/flutter#24203, #21745, #39399). If the last character is a
                    // part of emoji, delete the entire emoji to prevent the text from being malformed.
                    range.start = start + if is_emoji(&text, &character) { character.start } else { last_code_point(&text, last) };
                }
                if !allowed_range(handler, &range) { return; }
                // Cache the last deleted emoji to use for an iOS bug where the next insertion corrupts the emoji
                // characters. See: https://github.com/flutter/flutter/issues/111494#issuecomment-1248441346
                if let Some(deleted) = read_text(handler, range.clone()) {
                    if is_emoji(&deleted, &(0..deleted.length())) {
                        deleted_emoji = Some(deleted.substringWithRange(deleted.rangeOfComposedCharacterSequenceAtIndex(0)));
                    }
                }
                handler.replace_text_in_range(Some(range), "");
            });
            if deleted_emoji.is_some() {
                *self.ivars().temporarily_deleted_composed_character.borrow_mut() = deleted_emoji;
            }
        }
    }

    unsafe impl UITextInputTraits for TextInputView {
        // Ported from flutter/flutter FlutterTextInputPlugin.mm's `ToUIKeyboardType` @ 3.50.1, for GPUI's keyboard
        // types. Copyright 2014 The Flutter Authors. BSD-3-Clause, see third_party/flutter/LICENSE.
        #[unsafe(method(keyboardType))]
        fn keyboard_type(&self) -> UIKeyboardType {
            match self.ivars().configuration.borrow().keyboard_type {
                KeyboardType::Text => UIKeyboardType::Default,
                KeyboardType::Number => UIKeyboardType::NumberPad,
                KeyboardType::Decimal => UIKeyboardType::DecimalPad,
                KeyboardType::Phone => UIKeyboardType::PhonePad,
                KeyboardType::Email => UIKeyboardType::EmailAddress,
                KeyboardType::Url => UIKeyboardType::URL,
                KeyboardType::Search => UIKeyboardType::WebSearch,
            }
        }
        // Ported from flutter/flutter FlutterTextInputPlugin.mm's `ToUITextContentType` @ 3.50.1, for GPUI's hints
        // under Flutter's names (`username` is UIKit's own value, which Flutter passes through). No hint is Flutter's
        // `autofill == nil`: "", which turns autofill off. Copyright 2014 The Flutter Authors. BSD-3-Clause, see
        // third_party/flutter/LICENSE.
        #[unsafe(method_id(textContentType))]
        fn text_content_type(&self) -> Retained<NSString> {
            // SAFETY: UIKit's content type constants are immutable strings.
            let content_type: &NSString = unsafe {
                match self.ivars().configuration.borrow().autofill {
                    None => ns_string!(""),
                    Some(AutofillHint::Username) => UITextContentTypeUsername,
                    Some(AutofillHint::Password) => UITextContentTypePassword,
                    Some(AutofillHint::NewPassword) => UITextContentTypeNewPassword,
                    Some(AutofillHint::OneTimeCode) => UITextContentTypeOneTimeCode,
                    Some(AutofillHint::Email) => UITextContentTypeEmailAddress,
                    Some(AutofillHint::Phone) => UITextContentTypeTelephoneNumber,
                    Some(AutofillHint::Name) => UITextContentTypeName,
                    Some(AutofillHint::PostalAddress) => UITextContentTypeFullStreetAddress,
                    Some(AutofillHint::PostalCode) => UITextContentTypePostalCode,
                    Some(AutofillHint::CreditCardNumber) => UITextContentTypeCreditCardNumber,
                }
            };
            content_type.copy()
        }
        #[unsafe(method(isSecureTextEntry))]
        fn is_secure_text_entry(&self) -> bool { self.ivars().configuration.borrow().secure }
        #[unsafe(method(autocorrectionType))]
        fn autocorrection_type(&self) -> UITextAutocorrectionType {
            if self.ivars().configuration.borrow().autocorrect { UITextAutocorrectionType::Yes } else { UITextAutocorrectionType::No }
        }
        #[unsafe(method(autocapitalizationType))]
        fn autocapitalization_type(&self) -> UITextAutocapitalizationType {
            match self.ivars().configuration.borrow().autocapitalize {
                Autocapitalize::None => UITextAutocapitalizationType::None,
                Autocapitalize::Words => UITextAutocapitalizationType::Words,
                Autocapitalize::Sentences => UITextAutocapitalizationType::Sentences,
                Autocapitalize::Characters => UITextAutocapitalizationType::AllCharacters,
            }
        }
        #[unsafe(method(spellCheckingType))]
        fn spell_checking_type(&self) -> UITextSpellCheckingType {
            if self.ivars().configuration.borrow().suggestions { UITextSpellCheckingType::Yes } else { UITextSpellCheckingType::No }
        }
        #[unsafe(method(inlinePredictionType))]
        fn inline_prediction_type(&self) -> UITextInlinePredictionType {
            if self.ivars().configuration.borrow().suggestions { UITextInlinePredictionType::Yes } else { UITextInlinePredictionType::No }
        }
        #[unsafe(method(returnKeyType))]
        fn return_key_type(&self) -> UIReturnKeyType {
            match self.ivars().configuration.borrow().input_action {
                TextInputAction::Unspecified | TextInputAction::Enter | TextInputAction::Previous => UIReturnKeyType::Default,
                TextInputAction::Done => UIReturnKeyType::Done,
                TextInputAction::Go => UIReturnKeyType::Go,
                TextInputAction::Next => UIReturnKeyType::Next,
                TextInputAction::Search => UIReturnKeyType::Search,
                TextInputAction::Send => UIReturnKeyType::Send,
            }
        }
    }

    unsafe impl UITextInput for TextInputView {
        #[unsafe(method_id(textInRange:))]
        fn text_in_range(&self, range: Option<&UITextRange>) -> Option<Retained<NSString>> {
            (|| {
            // UIKit can ask with nil (FlutterTextInputPlugin.mm @ 3.50.1 `textInRange:`).
            let range = self.validated_range(range?)?;
            self.with_handler(|handler| {
                // Sanitize the range to prevent going out of bounds: UIKit keeps ranges across app edits.
                let document = document_range(handler)?;
                let start = range.start.clamp(document.start, document.end);
                read_text(handler, start..range.end.clamp(start, document.end))
            }).flatten()
            })()
        }
        #[unsafe(method(replaceRange:withText:))]
        fn replace_range(&self, range: &UITextRange, text: &NSString) {
            if let Some(range) = self.validated_range(range) {
                self.edit(|handler| {
                    if allowed_range(handler, &range) {
                        handler.replace_text_in_range(Some(range), &lossy_string(text));
                    }
                });
            }
        }
        #[unsafe(method_id(selectedTextRange))]
        fn selected_text_range(&self) -> Option<Retained<UITextRange>> {
            self.with_handler(|handler| {
                let selection = handler.selected_text_range(false)?;
                allowed_range(handler, &selection.range).then_some(selection)
            }).flatten().map(|selection| self.new_range(selection.range))
        }
        #[unsafe(method(setSelectedTextRange:))]
        fn set_selected_text_range(&self, range: Option<&UITextRange>) {
            if let Some(range) = range.and_then(|range| self.validated_range(range)) {
                self.edit(|handler| {
                    if allowed_range(handler, &range) { handler.set_selected_text_range(range); }
                });
            }
        }
        #[unsafe(method_id(markedTextRange))]
        fn marked_text_range(&self) -> Option<Retained<UITextRange>> {
            self.with_handler(|handler| {
                let range = handler.marked_text_range()?;
                allowed_range(handler, &range).then_some(range)
            }).flatten().map(|range| self.new_range(range))
        }
        #[unsafe(method_id(markedTextStyle))]
        fn marked_text_style(&self) -> Option<Retained<NSDictionary<NSAttributedStringKey, AnyObject>>> {
            self.ivars().marked_style.borrow().clone()
        }
        #[unsafe(method(setMarkedTextStyle:))]
        unsafe fn set_marked_text_style(&self, style: Option<&NSDictionary<NSAttributedStringKey, AnyObject>>) {
            *self.ivars().marked_style.borrow_mut() = style.map(|style| style.copy());
        }
        #[unsafe(method(setMarkedText:selectedRange:))]
        fn set_marked_text(&self, text: Option<&NSString>, selection: NSRange) {
            let text = text.map(lossy_string).unwrap_or_default();
            let selection = checked_range(selection.location, selection.length, text.encode_utf16().count());
            self.edit(|handler| handler.replace_and_mark_text_in_range(None, &text, selection));
        }
        #[unsafe(method(unmarkText))]
        fn unmark_text(&self) {
            // Nothing to commit without marked text: the app is left alone.
            self.edit(|handler| if handler.marked_text_range().is_some() { handler.unmark_text() });
        }
        #[unsafe(method_id(beginningOfDocument))]
        fn beginning_of_document(&self) -> Retained<UITextPosition> {
            self.new_position(self.document_range().map_or(0, |range| range.start))
        }
        #[unsafe(method_id(endOfDocument))]
        fn end_of_document(&self) -> Retained<UITextPosition> {
            self.new_position(self.document_range().map_or(0, |range| range.end))
        }
        #[unsafe(method_id(textRangeFromPosition:toPosition:))]
        fn text_range(&self, start: &UITextPosition, end: &UITextPosition) -> Option<Retained<UITextRange>> {
            (|| {
            let start = self.validated_offset(start)?;
            let end = self.validated_offset(end)?;
            Some(self.new_range(start.min(end)..start.max(end)))
            })()
        }
        #[unsafe(method_id(positionFromPosition:offset:))]
        fn position_offset(&self, position: &UITextPosition, offset: isize) -> Option<Retained<UITextPosition>> {
            (|| {
            let position = self.validated_offset(position)?;
            let range = self.document_range()?;
            let offset = checked_offset(position, offset, range.end)?;
            (offset >= range.start).then(|| self.new_position(offset))
            })()
        }
        #[unsafe(method_id(positionFromPosition:inDirection:offset:))]
        fn position_direction(&self, position: &UITextPosition, direction: UITextLayoutDirection, offset: isize) -> Option<Retained<UITextPosition>> {
            (|| {
            self.validated_offset(position)?;
            if direction == UITextLayoutDirection::Left {
                return self.positionFromPosition_offset(position, offset.checked_neg()?);
            }
            if direction == UITextLayoutDirection::Right {
                return self.positionFromPosition_offset(position, offset);
            }
            let rectangle = self.caretRectForPosition(position);
            let sign = if direction == UITextLayoutDirection::Up { -1.0 } else { 1.0 };
            self.closestPositionToPoint(CGPoint::new(rectangle.origin.x, rectangle.origin.y + rectangle.size.height * (0.5 + sign * offset as f64)))
            })()
        }
        #[unsafe(method(comparePosition:toPosition:))]
        fn compare_position(&self, position: &UITextPosition, other: &UITextPosition) -> NSComparisonResult {
            let (Some(position), Some(other)) = (self.validated_offset(position), self.validated_offset(other)) else {
                return NSComparisonResult::Same;
            };
            match position.cmp(&other) {
                std::cmp::Ordering::Less => NSComparisonResult::Ascending,
                std::cmp::Ordering::Equal => NSComparisonResult::Same,
                std::cmp::Ordering::Greater => NSComparisonResult::Descending,
            }
        }
        #[unsafe(method(offsetFromPosition:toPosition:))]
        fn offset_from_position(&self, start: &UITextPosition, end: &UITextPosition) -> isize {
            let (Some(start), Some(end)) = (
                self.validated_offset(start).and_then(|offset| isize::try_from(offset).ok()),
                self.validated_offset(end).and_then(|offset| isize::try_from(offset).ok()),
            ) else { return 0; };
            end.saturating_sub(start)
        }
        #[unsafe(method_id(inputDelegate))]
        fn input_delegate(&self) -> Option<Retained<ProtocolObject<dyn UITextInputDelegate>>> { self.ivars().delegate.borrow().load() }
        #[unsafe(method(setInputDelegate:))]
        fn set_input_delegate(&self, delegate: Option<&ProtocolObject<dyn UITextInputDelegate>>) {
            *self.ivars().delegate.borrow_mut() = delegate.map(Weak::new).unwrap_or_default();
        }
        #[unsafe(method_id(tokenizer))]
        fn input_tokenizer(&self) -> Retained<ProtocolObject<dyn UITextInputTokenizer>> {
            let tokenizer = Tokenizer::alloc(self.mtm()).set_ivars(Weak::new(self));
            let tokenizer: Retained<Tokenizer> = unsafe { msg_send![super(tokenizer), initWithTextInput: self] };
            ProtocolObject::from_retained(tokenizer)
        }
        #[unsafe(method_id(positionWithinRange:farthestInDirection:))]
        fn farthest_position(&self, range: &UITextRange, direction: UITextLayoutDirection) -> Option<Retained<UITextPosition>> {
            (|| {
            let range = self.validated_range(range)?;
            let offset = if direction == UITextLayoutDirection::Left || direction == UITextLayoutDirection::Up { range.start } else { range.end };
            Some(self.new_position(offset))
            })()
        }
        #[unsafe(method_id(characterRangeByExtendingPosition:inDirection:))]
        fn extending_range(&self, position: &UITextPosition, direction: UITextLayoutDirection) -> Option<Retained<UITextRange>> {
            (|| {
            let offset = self.validated_offset(position)?;
            let backwards = direction == UITextLayoutDirection::Left || direction == UITextLayoutDirection::Up;
            self.character_range(if backwards { offset.checked_sub(1)? } else { offset })
            })()
        }
        #[unsafe(method(baseWritingDirectionForPosition:inDirection:))]
        fn base_writing_direction(&self, position: &UITextPosition, _direction: UITextStorageDirection) -> NSWritingDirection {
            if self.validated_offset(position).is_none() { return NSWritingDirection::Natural; }
            NSWritingDirection::Natural
        }
        #[unsafe(method(setBaseWritingDirection:forRange:))]
        fn set_base_writing_direction(&self, direction: NSWritingDirection, range: &UITextRange) {
            if self.validated_range(range).is_none() { return; }
            if direction != NSWritingDirection::Natural {
                log::warn!("GPUI input handlers do not support overriding paragraph writing direction");
            }
        }
        #[unsafe(method(firstRectForRange:))]
        fn first_rect(&self, range: &UITextRange) -> CGRect {
            self.validated_range(range).and_then(|range| self.bounds(range)).unwrap_or(CGRect::ZERO)
        }
        #[unsafe(method(caretRectForPosition:))]
        fn caret_rect(&self, position: &UITextPosition) -> CGRect {
            self.validated_offset(position)
                .and_then(|offset| self.bounds(offset..offset))
                .map(nonempty_caret_rect)
                .unwrap_or(CGRect::ZERO)
        }
        #[unsafe(method_id(selectionRectsForRange:))]
        fn selection_rects(&self, range: &UITextRange) -> Retained<NSArray<UITextSelectionRect>> {
            (|| {
            let Some(range) = self.validated_range(range) else { return NSArray::new(); };
            let bounds = self.with_handler(|handler| {
                if !allowed_range(handler, &range) { return Vec::new(); }
                let rects = handler.selection_bounds_for_range(range.clone());
                // UIKit draws no highlight or handles without rects; an app that gives none (a one-line field)
                // has its first rect.
                if rects.is_empty() { handler.bounds_for_range(range).into_iter().collect() } else { rects }
            }).unwrap_or_default();
            let count = bounds.len();
            let rectangles = bounds.into_iter().enumerate().map(|(index, bounds)| {
                    let this = SelectionRect::alloc(self.mtm()).set_ivars(SelectionRectIvars {
                        rect: native_rect(bounds),
                        contains_start: index == 0,
                        contains_end: index + 1 == count,
                    });
                    let this: Retained<SelectionRect> = unsafe { msg_send![super(this), init] };
                    this.into_super()
            }).collect::<Vec<_>>();
            NSArray::from_retained_slice(&rectangles)
            })()
        }
        #[unsafe(method_id(closestPositionToPoint:))]
        fn closest_position(&self, point: CGPoint) -> Option<Retained<UITextPosition>> {
            self.with_handler(|handler| {
                let offset = handler.character_index_for_point(gpui::point(px(point.x as f32), px(point.y as f32)))?;
                allowed_range(handler, &(offset..offset)).then_some(offset)
            }).flatten()
                .map(|offset| self.new_position(offset))
        }
        #[unsafe(method_id(closestPositionToPoint:withinRange:))]
        fn closest_position_within_range(&self, point: CGPoint, range: &UITextRange) -> Option<Retained<UITextPosition>> {
            (|| {
            let range = self.validated_range(range)?;
            let position = self.closestPositionToPoint(point)?;
            Some(self.new_position(self.validated_offset(&position)?.clamp(range.start, range.end)))
            })()
        }
        #[unsafe(method_id(characterRangeAtPoint:))]
        fn character_range_at_point(&self, point: CGPoint) -> Option<Retained<UITextRange>> {
            (|| {
                let position = self.closestPositionToPoint(point)?;
                self.character_range(self.validated_offset(&position)?)
            })()
        }
        #[unsafe(method(shouldChangeTextInRange:replacementText:))]
        fn should_change_text(&self, _range: &UITextRange, _text: &NSString) -> bool {
            // `temporarily_deleted_composed_character` should only be used during a single text change session.
            // So it needs to be cleared at the start of each text editing session.
            self.ivars().temporarily_deleted_composed_character.take();
            true
        }
        #[unsafe(method_id(textInputView))]
        fn text_input_view(&self) -> Retained<UIView> {
            // This view covers GPUI's view (the window sizes it), so their coordinate spaces are the same.
            self.retain().into_super()
        }
    }

);

impl TextInputView {
    pub(super) fn new(frame: CGRect, main_thread: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(main_thread).set_ivars(TextInputIvars {
            window: WindowReference::default(),
            input_field: Cell::new(None),
            session: RefCell::new(Rc::new(())),
            configuration: RefCell::new(TextInputConfiguration::default()),
            delegate: RefCell::new(Weak::default()),
            marked_style: RefCell::new(None),
            keyboard_desired: Cell::new(false),
            keyboard_eligible: Cell::new(false),
            keyboard_input: Cell::new(KeyboardInput::Gpui),
            reconciling_responder: Cell::new(false),
            update_pending: Cell::new(false),
            configuration_changed: Cell::new(false),
            selection_changed: Cell::new(false),
            content_changed: Cell::new(false),
            native_edit: Cell::new(false),
            temporarily_deleted_composed_character: RefCell::new(None),
            text_interaction: RefCell::new(None),
        });
        unsafe { msg_send![super(this), initWithFrame: frame] }
    }

    pub(super) fn set_window(&self, window: std::rc::Weak<IosWindowState>) {
        *self.ivars().window.0.borrow_mut() = window;
    }

    fn validated_offset(&self, position: &UITextPosition) -> Option<usize> {
        let position = position.downcast_ref::<TextPosition>()?;
        Rc::ptr_eq(&position.ivars().session, &self.ivars().session.borrow())
            .then_some(position.ivars().offset)
    }

    fn validated_range(&self, range: &UITextRange) -> Option<Range<usize>> {
        let range = range.downcast_ref::<TextRange>()?;
        Rc::ptr_eq(&range.ivars().session, &self.ivars().session.borrow())
            .then(|| range.ivars().range.clone())
    }

    fn new_position(&self, offset: usize) -> Retained<UITextPosition> {
        TextPosition::new(offset, self.ivars().session.borrow().clone(), self.mtm())
    }

    fn new_range(&self, range: Range<usize>) -> Retained<UITextRange> {
        TextRange::new(range, self.ivars().session.borrow().clone(), self.mtm())
    }

    fn invalidate_session(&self) {
        // Retaining the token in native objects prevents identity reuse, even
        // after returning to a field or destroying and recreating a responder.
        *self.ivars().session.borrow_mut() = Rc::new(());
        self.ivars().temporarily_deleted_composed_character.take();
    }

    fn with_handler<R>(&self, callback: impl FnOnce(&mut PlatformInputHandler) -> R) -> Option<R> {
        self.ivars()
            .window
            .with_window(|window| window.with_input_handler(callback))
            .flatten()
    }

    fn edit(&self, callback: impl FnOnce(&mut PlatformInputHandler)) {
        let previous = self.ivars().native_edit.replace(true);
        self.with_handler(|handler| {
            let selected = handler.selected_text_range(false);
            let marked = handler.marked_text_range();
            let selection_allowed =
                selected.is_some_and(|selection| allowed_range(handler, &selection.range));
            let marked_allowed = marked.is_none_or(|range| allowed_range(handler, &range));
            if handler.query_accepts_focused_text_input() && selection_allowed && marked_allowed {
                callback(handler);
            }
        });
        self.ivars().native_edit.set(previous);
    }

    fn document_range(&self) -> Option<Range<usize>> {
        self.with_handler(document_range).flatten()
    }

    /// UIKit's own selection UI (caret, handles, loupe, edit menu) while this view edits, as UITextView has: a
    /// `UITextInteraction`, made as Flutter's `-[FlutterTextInputView textInteraction]` (FlutterTextInputPlugin.mm
    /// @ 3.50.1) makes it. Its gestures sit on this view, which claims touches on the field's text (`hitTest:`) and
    /// hands GPUI the ones the gestures leave (`touches…`).
    /// The slot is never borrowed across `addInteraction:` / `removeInteraction:`: UIKit asks this view back
    /// (`hitTest:`) inside them, and a borrow panic there would abort in an `extern "C"` frame.
    fn sync_text_interaction(&self) {
        let installed = self.ivars().text_interaction.borrow().clone();
        match (self.isFirstResponder(), installed) {
            (true, None) => {
                let interaction =
                    UITextInteraction::textInteractionForMode(UITextInteractionMode::Editable, self.mtm());
                // SAFETY: this view implements UITextInput, which `textInput` requires.
                unsafe { interaction.setTextInput(Some(self)) };
                self.ivars().text_interaction.replace(Some(interaction.clone()));
                self.addInteraction(ProtocolObject::from_ref(&*interaction));
                // The interaction brings a selection display interaction (iOS 17+), whose caret the app paints.
                let cursor = EmptyCursorView::alloc(self.mtm()).set_ivars(Cell::new(false));
                let cursor: Retained<EmptyCursorView> = unsafe { msg_send![super(cursor), init] };
                for added in self.interactions() {
                    let added: &AnyObject = (*added).as_ref();
                    if let Some(display) = added.downcast_ref::<UITextSelectionDisplayInteraction>() {
                        // SAFETY: the view implements UITextCursorView, which `cursorView` requires.
                        unsafe { display.setCursorView(&cursor) };
                    }
                }
            }
            (false, Some(interaction)) => {
                self.ivars().text_interaction.replace(None);
                self.removeInteraction(ProtocolObject::from_ref(&*interaction));
            }
            (true, Some(_)) | (false, None) => {}
        }
    }

    /// Whether `point` can grab a selection handle: within half of Apple's 44 pt minimum touch target of either
    /// end's caret, so a knob drawn outside the text still takes its drag.
    fn near_selection_end(&self, point: CGPoint) -> bool {
        const HALF_TOUCH_TARGET: f64 = 22.;
        let near = |caret: CGRect| caret != CGRect::ZERO && within(caret, HALF_TOUCH_TARGET, point);
        self.selectedTextRange().is_some_and(|range| {
            near(self.caretRectForPosition(&range.start())) || near(self.caretRectForPosition(&range.end()))
        })
    }

    /// Whether `point` is on the field's text: inside one of the rects the app gives for its whole document, the
    /// ones UIKit highlights for Select All. An empty field has none; its caret is `near_selection_end`.
    fn on_text(&self, point: CGPoint) -> bool {
        self.textRangeFromPosition_toPosition(&self.beginningOfDocument(), &self.endOfDocument())
            .is_some_and(|document| {
                self.selectionRectsForRange(&document).iter().any(|rect| within(rect.rect(), 0., point))
            })
    }

    /// An edit action is UIKit's call but not the keyboard's edit, so the input delegate hears of it around the
    /// change, as `UITextInput` asks: `selectionWillChange:` before (UIKit's keyboard accepts its autocorrection and
    /// collapses the selection it knows), `selectionDidChange:` after (UIKit's handles follow a paste or cut). Told
    /// only afterwards, as an app edit is, UIKit collapsed select all's new selection to its end.
    fn edit_action(&self, content_changed: bool, action: impl FnOnce()) {
        let delegate = self.inputDelegate();
        let input = Some(ProtocolObject::from_ref(self));
        if let Some(delegate) = &delegate {
            if content_changed { delegate.textWillChange(input); }
            delegate.selectionWillChange(input);
        }
        action();
        if let Some(delegate) = &delegate {
            delegate.selectionDidChange(input);
            if content_changed { delegate.textDidChange(input); }
        }
    }

    fn selected_text(&self) -> Option<Retained<NSString>> {
        let range = self.selectedTextRange()?;
        self.textInRange(&range)
    }

    // Ported from flutter/flutter FlutterTextInputPlugin.mm `-[FlutterTokenizer lineEnclosingPosition:inDirection:]`
    // @ 3.50.1 (its iOS 17 branch). Copyright 2014 The Flutter Authors. BSD-3-Clause, see third_party/flutter/LICENSE.
    fn line_enclosing_position(
        &self,
        position: &UITextPosition,
        direction: UITextDirection,
    ) -> Option<Retained<UITextRange>> {
        // According to the API doc if the text position is at a text-unit boundary, it is considered enclosed only
        // if the next position in the given direction is entirely enclosed. Link:
        // https://developer.apple.com/documentation/uikit/uitextinputtokenizer/1614464-rangeenclosingposition?language=objc
        let index = self.validated_offset(position)?;
        let end = self.validated_offset(&self.endOfDocument())?;
        if index > end || (index == end && direction == UITextStorageDirection::Forward.0) {
            return None;
        }
        // Gets the first line break position after the input position.
        let after = self.textRangeFromPosition_toPosition(position, &self.endOfDocument())?;
        let text_after = self.textInRange(&after)?;
        let lines_after = lossy_string(&text_after);
        let offset_to_line_break = lines_after
            .split('\n')
            .next()
            .unwrap_or_default()
            .encode_utf16()
            .count();
        let line_break_after = self
            .positionFromPosition_offset(position, isize::try_from(offset_to_line_break).ok()?)?;
        // Gets the first line break position before the input position.
        let before =
            self.textRangeFromPosition_toPosition(&self.beginningOfDocument(), position)?;
        let text_before = self.textInRange(&before)?;
        let lines_before = lossy_string(&text_before);
        let offset_from_line_break = lines_before
            .rsplit('\n')
            .next()
            .unwrap_or_default()
            .encode_utf16()
            .count();
        let line_break_before = self.positionFromPosition_offset(
            position,
            -isize::try_from(offset_from_line_break).ok()?,
        )?;
        self.textRangeFromPosition_toPosition(&line_break_before, &line_break_after)
    }

    fn bounds(&self, range: Range<usize>) -> Option<CGRect> {
        self.with_handler(|handler| {
            if !allowed_range(handler, &range) {
                return None;
            }
            handler.bounds_for_range(range)
        })
        .flatten()
        .map(native_rect)
    }

    fn character_range(&self, offset: usize) -> Option<Retained<UITextRange>> {
        let (document_range, text) = self.document_text()?;
        let character = composed_character_range(&text, offset.checked_sub(document_range.start)?)?;
        Some(self.new_range(
            (document_range.start + character.start)..(document_range.start + character.end),
        ))
    }

    fn document_text(&self) -> Option<(Range<usize>, Retained<NSString>)> {
        self.with_handler(|handler| {
            let range = document_range(handler)?;
            let text = read_text(handler, range.clone())?;
            Some((range, text))
        })
        .flatten()
    }

    pub(super) fn set_keyboard_visible(&self, visible: bool) {
        self.ivars().keyboard_desired.set(visible);
        self.refresh_keyboard();
    }

    /// Moves keyboard input to a native view or back to GPUI (native_view_state.rs). Going to a native view, this
    /// view resigns (its keyboard stays wanted); coming back, a field GPUI focused takes the keyboard again, even when
    /// the app's view took first responder from this one, which UIKit counts as ending native editing.
    pub(super) fn move_keyboard_input(&self, event: KeyboardEvent) {
        let input = self.ivars().keyboard_input.get().next(event);
        if self.ivars().keyboard_input.replace(input) == input {
            return;
        }
        if input == KeyboardInput::Gpui && self.ivars().input_field.get().is_some() {
            self.ivars().keyboard_desired.set(true);
        }
        self.refresh_keyboard();
    }

    pub(super) fn set_input_field(&self, field: Option<gpui::FocusId>) {
        // Taking the handler during draw must not clear this identity: the
        // replacement adapter can still represent the same focused document.
        if self.ivars().input_field.replace(field) != field {
            self.invalidate_session();
            if field.is_some() {
                self.ivars().content_changed.set(true);
                self.ivars().selection_changed.set(true);
                self.set_keyboard_visible(true);
            }
        }
    }

    pub(super) fn refresh_keyboard(&self) {
        if self.ivars().update_pending.replace(true) {
            return;
        }
        // Draw temporarily takes the handler and owns the GPUI Window borrow.
        // A single deferred reconciliation observes its final state, never a
        // stale queued request to become first responder after focus was lost.
        unsafe {
            self.performSelector_withObject_afterDelay(sel!(reconcileTextInput), None, 0.0);
        }
    }

    pub(super) fn set_configuration(&self, configuration: &TextInputConfiguration) {
        if *self.ivars().configuration.borrow() == *configuration {
            return;
        }
        *self.ivars().configuration.borrow_mut() = configuration.clone();
        self.ivars().configuration_changed.set(true);
        self.refresh_keyboard();
    }

    pub(super) fn state_changed(&self, change: TextInputStateChange) {
        match change {
            TextInputStateChange::FocusGained => {
                self.ivars().content_changed.set(true);
                self.ivars().selection_changed.set(true);
                self.set_keyboard_visible(true);
            }
            TextInputStateChange::FocusLost => {
                self.invalidate_session();
                self.ivars().input_field.set(None);
                self.set_keyboard_visible(false);
            }
            TextInputStateChange::SelectionChanged | TextInputStateChange::ContentChanged => {
                if self.ivars().native_edit.get() {
                    return;
                }
                self.ivars().selection_changed.set(true);
                if matches!(change, TextInputStateChange::ContentChanged) {
                    self.ivars().content_changed.set(true);
                }
                self.refresh_keyboard();
            }
        }
    }
}

/// The general pasteboard, which the edit actions use. The oracle's binary has no app bundle, so iOS would ask the
/// user before each read and the row would wait forever: its pasteboard is a named one.
fn pasteboard() -> Retained<UIPasteboard> {
    #[cfg(not(test))]
    return UIPasteboard::generalPasteboard();
    #[cfg(test)]
    return UIPasteboard::pasteboardWithName_create(ns_string!("dev.parallax.text-input-oracle"), true)
        .expect("UIKit creates a named pasteboard on request");
}

fn native_rect(bounds: gpui::Bounds<gpui::Pixels>) -> CGRect {
    CGRect::new(
        CGPoint::new(f64::from(bounds.origin.x), f64::from(bounds.origin.y)),
        CGSize::new(f64::from(bounds.size.width), f64::from(bounds.size.height)),
    )
}

/// Whether `point` is inside `rect` grown by `slack` on every side.
fn within(rect: CGRect, slack: f64, point: CGPoint) -> bool {
    (rect.origin.x - slack..=rect.origin.x + rect.size.width + slack).contains(&point.x)
        && (rect.origin.y - slack..=rect.origin.y + rect.size.height + slack).contains(&point.y)
}

fn nonempty_caret_rect(mut rect: CGRect) -> CGRect {
    // GPUI can report a zero-width insertion location; UIKit needs a visible caret.
    rect.size.width = rect.size.width.max(1.);
    rect
}

fn contains_range(outer: &Range<usize>, inner: &Range<usize>) -> bool {
    outer.start <= inner.start && inner.start <= inner.end && inner.end <= outer.end
}

fn document_range(handler: &mut PlatformInputHandler) -> Option<Range<usize>> {
    handler
        .text_input_editable_range()
        .or_else(|| handler.text_length_utf16().map(|length| 0..length))
        .filter(|range| range.start <= range.end)
}

fn allowed_range(handler: &mut PlatformInputHandler, range: &Range<usize>) -> bool {
    document_range(handler).is_some_and(|editable| contains_range(&editable, range))
}

fn read_text(
    handler: &mut PlatformInputHandler,
    range: Range<usize>,
) -> Option<Retained<NSString>> {
    if !allowed_range(handler, &range) {
        return None;
    }
    let mut adjusted = None;
    let text = handler.text_for_range(range.clone(), &mut adjusted)?;
    // UIKit cannot represent an adjusted range alongside the returned string.
    // Do not shift the origin or expose text across an editable-region boundary.
    if adjusted.is_some_and(|adjusted| adjusted != range)
        || text.encode_utf16().count() != range.len()
    {
        return None;
    }
    Some(NSString::from_str(&text))
}

fn checked_range(location: usize, length: usize, document_length: usize) -> Option<Range<usize>> {
    let end = location.checked_add(length)?;
    (end <= document_length).then_some(location..end)
}

/// UIKit's text as GPUI's: an NSString can hold half a surrogate pair, which has no UTF-8 form (objc2's `to_string`
/// reads a NULL `UTF8String`), so it arrives as U+FFFD.
fn lossy_string(text: &NSString) -> String {
    String::from_utf16_lossy(
        &(0..text.length())
            .map(|index| text.characterAtIndex(index))
            .collect::<Vec<_>>(),
    )
}

fn is_surrogate(unit: u16) -> bool {
    (0xD800..=0xDFFF).contains(&unit)
}

/// The start of the code point that ends at `last`: one UTF-16 unit, or two for a surrogate pair.
fn last_code_point(text: &NSString, last: usize) -> usize {
    let low = (0xDC00..=0xDFFF).contains(&text.characterAtIndex(last));
    let pair = low && last > 0 && (0xD800..=0xDBFF).contains(&text.characterAtIndex(last - 1));
    last - usize::from(pair)
}

#[link(name = "icucore")]
unsafe extern "C" {
    // ICU's property lookup, from the system's libicucore (Flutter's `IsEmoji` asks ICU too).
    fn u_hasBinaryProperty(code_point: i32, property: i32) -> i8;
}

/// ICU's `UCHAR_EMOJI`.
const UCHAR_EMOJI: i32 = 57;

// Ported from flutter/flutter FlutterTextInputPlugin.mm `IsEmoji` @ 3.50.1: whether the first code point in `range`
// has the Emoji property. Copyright 2014 The Flutter Authors. BSD-3-Clause, see third_party/flutter/LICENSE.
fn is_emoji(text: &NSString, range: &Range<usize>) -> bool {
    let units = range.clone().map(|index| text.characterAtIndex(index));
    let Some(Ok(code_point)) = char::decode_utf16(units).next() else {
        return false;
    };
    // SAFETY: ICU answers for every code point; `property` is a valid `UProperty`.
    unsafe { u_hasBinaryProperty(code_point as i32, UCHAR_EMOJI) != 0 }
}

fn composed_character_range(text: &NSString, offset: usize) -> Option<Range<usize>> {
    // NSString uses UTF-16 and keeps surrogate pairs, combining marks, and
    // emoji sequences together. Check first: its API raises on an invalid index.
    if offset >= text.length() {
        return None;
    }
    let range = text.rangeOfComposedCharacterSequenceAtIndex(offset);
    checked_range(range.location, range.length, text.length())
}

fn checked_offset(position: usize, offset: isize, document_length: usize) -> Option<usize> {
    let position = position.checked_add_signed(offset)?;
    (position <= document_length).then_some(position)
}

#[cfg(test)]
#[allow(dead_code, reason = "run by the main-thread integration-test harness, tests/text_input.rs")]
#[path = "text_input_flutter_oracle.rs"]
pub(super) mod flutter_oracle;

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    #[test]
    fn insertion_geometry_has_a_visible_caret_width() {
        let rect = nonempty_caret_rect(CGRect::new(CGPoint::new(12., 20.), CGSize::new(0., 30.)));
        assert_eq!(rect.origin, CGPoint::new(12., 20.));
        assert_eq!(rect.size, CGSize::new(1., 30.));
    }

    define_class!(
        #[unsafe(super = UIView)]
        #[thread_kind = MainThreadOnly]
        #[name = "GPUICompetingResponderTestView"]
        struct CompetingResponder;

        unsafe impl NSObjectProtocol for CompetingResponder {}

        impl CompetingResponder {
            #[unsafe(method(canBecomeFirstResponder))]
            fn can_become_first_responder(&self) -> bool { true }
        }
    );

    define_class!(
        #[unsafe(super = objc2_foundation::NSObject)]
        #[thread_kind = MainThreadOnly]
        #[name = "GPUITextInputTestDelegate"]
        #[ivars = RefCell<Vec<&'static str>>]
        struct InputDelegate;

        unsafe impl NSObjectProtocol for InputDelegate {}
        unsafe impl UITextInputDelegate for InputDelegate {
            #[unsafe(method(selectionWillChange:))]
            fn selection_will_change(&self, _input: Option<&ProtocolObject<dyn UITextInput>>) {
                self.ivars().borrow_mut().push("selection-will");
            }
            #[unsafe(method(selectionDidChange:))]
            fn selection_did_change(&self, _input: Option<&ProtocolObject<dyn UITextInput>>) {
                self.ivars().borrow_mut().push("selection-did");
            }
            #[unsafe(method(textWillChange:))]
            fn text_will_change(&self, _input: Option<&ProtocolObject<dyn UITextInput>>) {
                self.ivars().borrow_mut().push("text-will");
            }
            #[unsafe(method(textDidChange:))]
            fn text_did_change(&self, _input: Option<&ProtocolObject<dyn UITextInput>>) {
                self.ivars().borrow_mut().push("text-did");
            }
            #[unsafe(method(conversationContext:didChange:))]
            fn conversation_context_did_change(
                &self,
                _context: Option<&UIConversationContext>,
                _input: Option<&ProtocolObject<dyn UITextInput>>,
            ) {
                self.ivars().borrow_mut().push("conversation-did");
            }
        }
    );

    #[allow(
        dead_code,
        reason = "called by the main-thread integration-test harness"
    )]
    pub(crate) fn native_protocol_smoke_test(main_thread: MainThreadMarker) {
        stale_native_objects_test(main_thread);
        let view = TextInputView::new(CGRect::ZERO, main_thread);
        let position = view.new_position(3);
        assert_eq!(view.validated_offset(&position), Some(3));
        let range = view.new_range(1..3);
        assert_eq!(view.validated_offset(&range.start()), Some(1));
        assert_eq!(view.validated_offset(&range.end()), Some(3));
        assert!(!range.isEmpty());
        assert!(view.new_range(3..3).isEmpty());

        let text = NSString::from_str("a😀e\u{301}👨‍👩‍👧‍👦");
        assert_eq!(composed_character_range(&text, 1), Some(1..3));
        assert_eq!(composed_character_range(&text, 2), Some(1..3));
        assert_eq!(composed_character_range(&text, 4), Some(3..5));
        assert_eq!(composed_character_range(&text, 6), Some(5..16));
        assert_eq!(composed_character_range(&text, 16), None);

        view.set_window(std::rc::Weak::new());
        assert!(!view.canBecomeFirstResponder());
        view.set_keyboard_visible(true);
        view.reconcile_text_input(sel!(reconcileTextInput));
        assert!(!view.canBecomeFirstResponder());
        assert!(!view.hasText());
        assert!(view.selectedTextRange().is_none());
        assert!(view.markedTextRange().is_none());
        assert_eq!(view.validated_offset(&view.beginningOfDocument()), Some(0));
        assert_eq!(view.validated_offset(&view.endOfDocument()), Some(0));
        assert_eq!(
            view.offsetFromPosition_toPosition(&range.start(), &range.end()),
            2
        );
        assert_eq!(
            view.comparePosition_toPosition(&range.start(), &range.end()),
            NSComparisonResult::Ascending
        );
        assert!(
            view.textRangeFromPosition_toPosition(&range.end(), &range.start())
                .is_some()
        );
        view.tokenizer();
        let delegate = InputDelegate::alloc(main_thread).set_ivars(RefCell::default());
        let delegate: Retained<InputDelegate> = unsafe { msg_send![super(delegate), init] };
        view.setInputDelegate(Some(ProtocolObject::from_ref(&*delegate)));
        view.state_changed(TextInputStateChange::ContentChanged);
        view.state_changed(TextInputStateChange::SelectionChanged);
        assert!(delegate.ivars().borrow().is_empty());
        objc2::rc::autoreleasepool(|_| {
            view.reconcile_text_input(sel!(reconcileTextInput));
        });
        assert_eq!(
            *delegate.ivars().borrow(),
            ["text-will", "selection-will", "selection-did", "text-did"]
        );

        // Delegate queries may leave autoreleased references on the native pool.
        objc2::rc::autoreleasepool(|_| {
            let mut fields = slotmap::SlotMap::<gpui::FocusId, ()>::with_key();
            let first_field = fields.insert(());
            let second_field = fields.insert(());
            delegate.ivars().borrow_mut().clear();
            view.set_input_field(Some(first_field));
            view.reconcile_text_input(sel!(reconcileTextInput));
            assert_eq!(
                *delegate.ivars().borrow(),
                ["text-will", "selection-will", "selection-did", "text-did"]
            );

            view.set_keyboard_visible(false);
            view.reconcile_text_input(sel!(reconcileTextInput));
            assert_eq!(view.ivars().input_field.get(), Some(first_field));
            delegate.ivars().borrow_mut().clear();
            view.set_input_field(Some(first_field));
            view.refresh_keyboard();
            view.reconcile_text_input(sel!(reconcileTextInput));
            assert!(!view.ivars().keyboard_desired.get());
            assert!(delegate.ivars().borrow().is_empty());

            view.set_keyboard_visible(true);
            assert_eq!(view.ivars().input_field.get(), Some(first_field));
            assert!(view.ivars().keyboard_desired.get());

            view.set_input_field(Some(second_field));
            assert!(view.ivars().keyboard_desired.get());
            view.reconcile_text_input(sel!(reconcileTextInput));
            assert_eq!(
                *delegate.ivars().borrow(),
                ["text-will", "selection-will", "selection-did", "text-did"]
            );
            view.state_changed(TextInputStateChange::FocusLost);
            assert_eq!(view.ivars().input_field.get(), None);
            assert!(!view.ivars().keyboard_desired.get());
        });

        drop(delegate);
        assert!(view.inputDelegate().is_none());
        view.setMarkedText_selectedRange(Some(&text), NSRange::new(1, 2));
        view.unmarkText();
        view.set_configuration(&TextInputConfiguration {
            autocorrect: true,
            autocapitalize: Autocapitalize::Sentences,
            suggestions: true,
            input_action: TextInputAction::Search,
            ..Default::default()
        });
        assert_eq!(view.autocorrectionType(), UITextAutocorrectionType::Yes);
        assert_eq!(
            view.autocapitalizationType(),
            UITextAutocapitalizationType::Sentences
        );
        assert_eq!(view.spellCheckingType(), UITextSpellCheckingType::Yes);
        assert_eq!(view.returnKeyType(), UIReturnKeyType::Search);
        view.set_keyboard_visible(false);
        view.reconcile_text_input(sel!(reconcileTextInput));
        assert!(!view.canBecomeFirstResponder());

        #[allow(deprecated)] // The standalone protocol harness has no UIApplication scene.
        let window = UIWindow::initWithFrame(
            UIWindow::alloc(main_thread),
            CGRect::new(CGPoint::ZERO, CGSize::new(320., 480.)),
        );
        let controller = UIViewController::new(main_thread);
        controller.setView(Some(&view));
        window.setRootViewController(Some(&controller));
        window.makeKeyAndVisible();
        view.set_keyboard_visible(true);
        // This fixture has no GPUI handler; permit native responder activation
        // directly to isolate UIKit-driven resignation from document queries.
        view.ivars().keyboard_eligible.set(true);
        assert!(view.becomeFirstResponder());
        assert!(view.isFirstResponder());
        // UIKit's selection UI comes with the responder (`becomeFirstResponder`), and leaves with it.
        let interaction = view.ivars().text_interaction.borrow().clone();
        assert_eq!(
            interaction.as_ref().and_then(|interaction| interaction.view()),
            Some(view.clone().into_super())
        );
        // UIKit draws no caret over the app's: its selection display shows the empty cursor view.
        assert!(view.interactions().iter().any(|added| {
            let added: &AnyObject = (*added).as_ref();
            added
                .downcast_ref::<UITextSelectionDisplayInteraction>()
                .is_some_and(|display| display.cursorView().isKindOfClass(<EmptyCursorView as objc2::ClassType>::class()))
        }));
        assert!(view.resignFirstResponder());
        assert!(!view.isFirstResponder());
        assert!(view.ivars().text_interaction.borrow().is_none());
        assert!(interaction.and_then(|interaction| interaction.view()).is_none());
        assert!(
            !view.ivars().keyboard_desired.get(),
            "native resignation must cancel the outstanding keyboard request"
        );

        view.refresh_keyboard();
        view.reconcile_text_input(sel!(reconcileTextInput));
        assert!(!view.ivars().keyboard_desired.get());
        assert!(!view.isFirstResponder());

        view.set_keyboard_visible(true);
        view.ivars().keyboard_eligible.set(true);
        assert!(view.becomeFirstResponder());
        let other = CompetingResponder::alloc(main_thread).set_ivars(());
        let other: Retained<CompetingResponder> =
            unsafe { msg_send![super(other), initWithFrame: CGRect::ZERO] };
        view.addSubview(&other);
        assert!(other.becomeFirstResponder());
        assert!(!view.isFirstResponder());
        assert!(!view.ivars().keyboard_desired.get());
        view.refresh_keyboard();
        view.reconcile_text_input(sel!(reconcileTextInput));
        assert!(other.isFirstResponder());

        view.set_keyboard_visible(true);
        view.ivars().keyboard_eligible.set(true);
        assert!(view.becomeFirstResponder());
        // A temporary lack of an eligible handler during reconciliation must
        // not discard a still-pending application request to show the keyboard.
        view.reconcile_text_input(sel!(reconcileTextInput));
        assert!(!view.isFirstResponder());
        assert!(view.ivars().keyboard_desired.get());
        // Resigning an already inactive view must not cancel a queued request.
        view.resignFirstResponder();
        assert!(view.ivars().keyboard_desired.get());
        window.setHidden(true);
    }

    fn stale_native_objects_test(main_thread: MainThreadMarker) {
        let view = TextInputView::new(CGRect::ZERO, main_thread);
        let mut fields = slotmap::SlotMap::<gpui::FocusId, ()>::with_key();
        let first = fields.insert(());
        let second = fields.insert(());
        view.set_input_field(Some(first));
        let old_start = view.beginningOfDocument();
        let old_range = view.new_range(1..3);
        assert_eq!(view.validated_range(&old_range), Some(1..3));
        assert!(contains_range(&(0..4), &(1..3)));

        // Both documents have the same UTF-16 extent: bounds checks alone
        // cannot distinguish the old A range from a valid B range.
        view.set_input_field(Some(second));
        assert_eq!(
            view.validated_range(&old_range),
            None,
            "A range must be rejected immediately on switching to equally-sized B"
        );
        assert!(
            view.textRangeFromPosition_toPosition(&old_start, &view.endOfDocument())
                .is_none(),
            "the native protocol must reject a stale position before reconciliation"
        );
        let fresh_start = view.beginningOfDocument();
        let fresh_range = view.new_range(1..3);
        assert_eq!(view.validated_offset(&fresh_start), Some(0));
        assert_eq!(view.validated_range(&fresh_range), Some(1..3));
        assert_eq!(view.validated_offset(&old_range.start()), None);
        assert_eq!(view.validated_offset(&old_range.end()), None);
        assert_eq!(
            view.comparePosition_toPosition(&old_range.start(), &fresh_start),
            NSComparisonResult::Same
        );
        assert_eq!(
            view.offsetFromPosition_toPosition(&old_range.start(), &fresh_start),
            0
        );
        assert!(
            view.positionWithinRange_farthestInDirection(&old_range, UITextLayoutDirection::Right)
                .is_none()
        );
        assert!(
            view.positionWithinRange_farthestInDirection(
                &fresh_range,
                UITextLayoutDirection::Right
            )
            .is_some()
        );
        assert!(
            view.positionFromPosition_inDirection_offset(
                &old_start,
                UITextLayoutDirection::Down,
                1
            )
            .is_none()
        );
        assert!(
            view.textRangeFromPosition_toPosition(&fresh_start, &view.endOfDocument())
                .is_some()
        );
        view.set_input_field(Some(first));
        assert_eq!(
            view.validated_range(&old_range),
            None,
            "A→B→A must not revive A objects"
        );
        assert_eq!(view.validated_offset(&old_start), None);
        let returned_start = view.beginningOfDocument();
        let returned_range = view.new_range(1..3);
        view.set_input_field(Some(first));
        view.state_changed(TextInputStateChange::ContentChanged);
        assert_eq!(view.validated_offset(&returned_start), Some(0));
        assert_eq!(view.validated_range(&returned_range), Some(1..3));
        view.state_changed(TextInputStateChange::FocusLost);
        assert_eq!(view.validated_offset(&returned_start), None);
        assert_eq!(view.validated_range(&returned_range), None);
        let foreign = TextInputView::new(CGRect::ZERO, main_thread);
        assert_eq!(foreign.validated_offset(&view.beginningOfDocument()), None);
        assert_eq!(foreign.validated_range(&view.new_range(1..3)), None);
        assert!(
            foreign
                .textRangeFromPosition_toPosition(
                    &view.beginningOfDocument(),
                    &foreign.endOfDocument()
                )
                .is_none()
        );
    }

    #[allow(
        dead_code,
        reason = "called by the main-thread integration-test harness"
    )]
    pub(crate) fn stale_objects_do_not_route_to_handler(
        main_thread: MainThreadMarker,
        handler_queries: impl Fn() -> usize,
    ) {
        let view = TextInputView::new(CGRect::ZERO, main_thread);
        let mut fields = slotmap::SlotMap::<gpui::FocusId, ()>::with_key();
        view.set_input_field(Some(fields.insert(())));
        let old_range = view.new_range(1..3);
        let old_position = old_range.start();
        view.set_input_field(Some(fields.insert(())));
        let queries_before = handler_queries();
        let replacement = NSString::from_str("x");
        view.replaceRange_withText(&old_range, &replacement);
        view.setSelectedTextRange(Some(&old_range));
        assert!(view.textInRange(&old_range).is_none());
        assert_eq!(view.firstRectForRange(&old_range), CGRect::ZERO);
        assert_eq!(view.caretRectForPosition(&old_position), CGRect::ZERO);
        assert!(view.selectionRectsForRange(&old_range).is_empty());
        assert!(view.positionFromPosition_offset(&old_position, 1).is_none());
        assert!(
            view.characterRangeByExtendingPosition_inDirection(
                &old_position,
                UITextLayoutDirection::Right
            )
            .is_none()
        );
        assert!(
            view.closestPositionToPoint_withinRange(CGPoint::ZERO, &old_range)
                .is_none()
        );
        assert_eq!(
            handler_queries(),
            queries_before,
            "stale mutations and reads must be rejected before resolving B's handler"
        );

        // The fixture has no GPUI document, but counts attempts to resolve one.
        // Fresh mutations must reach that boundary, so an absent-handler no-op
        // cannot make the stale-object assertion pass vacuously.
        let fresh_range = view.new_range(1..3);
        view.replaceRange_withText(&fresh_range, &replacement);
        assert_eq!(handler_queries(), queries_before + 1);
        view.setSelectedTextRange(Some(&fresh_range));
        assert_eq!(handler_queries(), queries_before + 2);
    }

    #[test]
    fn utf16_ranges_and_offsets() {
        assert!(contains_range(&(4..8), &(4..4)));
        assert!(contains_range(&(4..8), &(8..8)));
        assert!(!contains_range(&(4..8), &(3..5)));
        assert!(!contains_range(&(4..8), &(7..9)));
        let reversed_range = Range { start: 6, end: 5 };
        assert!(!contains_range(&(4..8), &reversed_range));
        let length = "a😀e\u{301}".encode_utf16().count();
        assert_eq!(length, 5);
        assert_eq!(checked_range(1, 2, length), Some(1..3));
        assert_eq!(checked_range(length, 0, length), Some(length..length));
        assert_eq!(checked_range(usize::MAX, 1, length), None);
        assert_eq!(checked_range(4, 2, length), None);
        assert_eq!(checked_offset(3, -2, length), Some(1));
        assert_eq!(checked_offset(0, -1, length), None);
        assert_eq!(checked_offset(length, 1, length), None);
        assert_eq!(checked_offset(0, isize::MIN, length), None);
    }
}
