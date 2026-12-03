// Ported from facebook/react-native packages/react-native/React/CoreModules/RCTAlertManager.mm
// (`alertWithArgs:callback:`) and RCTAlertController.mm @ v0.88.1 (c30b7f86850d47422637a64c70508e7411dbd8ea).
// Copyright (c) Meta Platforms, Inc. and affiliates. MIT, see LICENSE-REACT-NATIVE.
//! `PlatformWindow::prompt` as a `UIAlertController`: GPUI's answers become alert actions, the tapped one's index is
//! the answer. `alert_actions` decides on plain values (no UIKit), so the host tests it (`ios-pure`); `present`
//! shows it as RCTAlertController does, from its own window above the app's.
//!
//! React Native's rules: a button whose key is the cancel key gets the cancel style, buttons keep their order, no
//! buttons is one "OK" (cancel) button, the preferred button is set as `preferredAction`. GPUI has no destructive
//! button and names no preferred one, so the first non-cancel answer is preferred (NSAlert's default button), and
//! only the first cancel answer gets the cancel style: UIKit throws on a second one.

use gpui::PromptButton;

/// `UIAlertActionStyle` as a plain value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AlertStyle {
    Default,
    Cancel,
}

/// One alert action: its title, style and whether it is the alert's `preferredAction`. Its index is the answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AlertAction {
    pub title: String,
    pub style: AlertStyle,
    pub preferred: bool,
}

/// GPUI's answers as alert actions, in order.
pub(crate) fn alert_actions(answers: &[PromptButton]) -> Vec<AlertAction> {
    if answers.is_empty() {
        // RCTAlertManager: no buttons on a default alert is one "OK", the cancel button.
        return vec![AlertAction {
            title: "OK".to_string(),
            style: AlertStyle::Cancel,
            preferred: false,
        }];
    }
    let cancel = answers.iter().position(PromptButton::is_cancel);
    let preferred = answers.iter().position(|answer| !answer.is_cancel());
    answers
        .iter()
        .enumerate()
        .map(|(index, answer)| AlertAction {
            title: answer.label().to_string(),
            style: if Some(index) == cancel {
                AlertStyle::Cancel
            } else {
                AlertStyle::Default
            },
            preferred: Some(index) == preferred,
        })
        .collect()
}

/// RCTAlertController's `show:` and `hide`: the alert is presented from the root of its own window, one level above
/// alerts in the GPUI window's scene, in that window's interface style; a tap answers, then hides that window.
#[cfg(target_os = "ios")]
pub(crate) fn present(
    key_window: &objc2_ui_kit::UIWindow,
    msg: &str,
    detail: Option<&str>,
    answers: &[PromptButton],
) -> futures::channel::oneshot::Receiver<usize> {
    use block2::RcBlock;
    use objc2::{
        MainThreadOnly as _,
        rc::Retained,
        runtime::{AnyObject, ProtocolObject},
    };
    use objc2_foundation::{NSNotification, NSNotificationCenter, NSObjectProtocol, NSString};
    use objc2_ui_kit::{
        UIAlertAction, UIAlertActionStyle, UIAlertController, UIAlertControllerStyle,
        UISceneDidDisconnectNotification, UIUserInterfaceStyle, UIViewController, UIWindow,
        UIWindowLevelAlert,
    };
    use std::{cell::Cell, ptr::NonNull, rc::Rc};

    /// The alert window while the alert is up, and the observer that hides it if its scene disconnects first.
    struct Shown {
        window: Retained<UIWindow>,
        disconnect: Option<Retained<ProtocolObject<dyn NSObjectProtocol>>>,
    }

    let mtm = key_window.mtm();
    let alert = UIAlertController::alertControllerWithTitle_message_preferredStyle(
        Some(&NSString::from_str(msg)),
        detail.map(NSString::from_str).as_deref(),
        UIAlertControllerStyle::Alert,
        mtm,
    );

    // RCTAlertController's `alertWindow`.
    let scene = key_window.windowScene();
    let alert_window = match &scene {
        Some(scene) => UIWindow::initWithWindowScene(UIWindow::alloc(mtm), scene),
        None => UIWindow::new(mtm),
    };
    alert_window.setRootViewController(Some(&UIViewController::new(mtm)));
    // SAFETY: UIKit's constant window level, set before any app code runs.
    alert_window.setWindowLevel(unsafe { UIWindowLevelAlert } + 1.);

    // The window holds the alert, whose action handlers hold `hide`, which holds `shown`: the window's one strong
    // reference. `hide` (`hide` in RCTAlertController) takes it on a tap or when the scene disconnects under the alert,
    // which frees the window, the alert and the handlers together instead of leaking the cycle.
    let shown: Rc<Cell<Option<Shown>>> = Rc::new(Cell::new(None));
    let hide: Rc<dyn Fn()> = Rc::new({
        let shown = shown.clone();
        move || {
            if let Some(Shown { window, disconnect }) = shown.take() {
                window.setHidden(true);
                window.setWindowScene(None);
                if let Some(observer) = disconnect {
                    // SAFETY: the token addObserverForName returned, removed once.
                    unsafe {
                        NSNotificationCenter::defaultCenter().removeObserver((&*observer).as_ref())
                    };
                }
            }
        }
    });

    let (done_tx, done_rx) = futures::channel::oneshot::channel();
    let done_tx = Rc::new(Cell::new(Some(done_tx)));
    for (index, action) in alert_actions(answers).into_iter().enumerate() {
        let done_tx = done_tx.clone();
        let hide = hide.clone();
        let handler = RcBlock::new(move |_action| {
            if let Some(done_tx) = done_tx.take() {
                done_tx.send(index).ok();
            }
            hide();
        });
        let style = match action.style {
            AlertStyle::Default => UIAlertActionStyle::Default,
            AlertStyle::Cancel => UIAlertActionStyle::Cancel,
        };
        let alert_action = UIAlertAction::actionWithTitle_style_handler(
            Some(&NSString::from_str(&action.title)),
            style,
            Some(&handler),
            mtm,
        );
        alert.addAction(&alert_action);
        if action.preferred {
            alert.setPreferredAction(Some(&alert_action));
        }
    }

    // `show:completion:`.
    let mut style = alert.overrideUserInterfaceStyle();
    if style == UIUserInterfaceStyle::Unspecified {
        style = key_window.overrideUserInterfaceStyle();
    }
    alert.setOverrideUserInterfaceStyle(style);
    alert_window.makeKeyAndVisible();
    if let Some(root) = alert_window.rootViewController() {
        root.presentViewController_animated_completion(&alert, true, None);
    }
    let disconnect = scene.map(|scene| {
        let block = RcBlock::new(move |_: NonNull<NSNotification>| hide());
        let scene: &AnyObject = &scene;
        // SAFETY: UIKit's notification name; the block holds only `hide`, and `hide` removes the observer.
        unsafe {
            NSNotificationCenter::defaultCenter().addObserverForName_object_queue_usingBlock(
                Some(UISceneDidDisconnectNotification),
                Some(scene),
                None,
                &block,
            )
        }
    });
    shown.set(Some(Shown {
        window: alert_window,
        disconnect,
    }));
    done_rx
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answers_become_alert_actions() {
        let action = |title: &str, style, preferred| AlertAction {
            title: title.to_string(),
            style,
            preferred,
        };
        use AlertStyle::{Cancel, Default};
        let rows: [(&str, Vec<PromptButton>, Vec<AlertAction>); 6] = [
            (
                "no answers: one OK cancel button (RCTAlertManager)",
                vec![],
                vec![action("OK", Cancel, false)],
            ),
            (
                "one OK is preferred",
                vec![PromptButton::ok("OK")],
                vec![action("OK", Default, true)],
            ),
            (
                "save / don't save / cancel keep their order",
                vec![
                    PromptButton::ok("Save"),
                    PromptButton::new("Don't Save"),
                    PromptButton::cancel("Cancel"),
                ],
                vec![
                    action("Save", Default, true),
                    action("Don't Save", Default, false),
                    action("Cancel", Cancel, false),
                ],
            ),
            (
                "cancel first: the first other answer is preferred",
                vec![PromptButton::cancel("Cancel"), PromptButton::ok("Delete")],
                vec![action("Cancel", Cancel, false), action("Delete", Default, true)],
            ),
            (
                "a second cancel is a default action (UIKit allows one)",
                vec![PromptButton::cancel("No"), PromptButton::cancel("Never")],
                vec![action("No", Cancel, false), action("Never", Default, false)],
            ),
            (
                "only other answers: the first is preferred",
                vec![PromptButton::new("A"), PromptButton::new("B")],
                vec![action("A", Default, true), action("B", Default, false)],
            ),
        ];
        for (name, answers, actions) in rows {
            assert_eq!(alert_actions(&answers), actions, "{name}");
        }
    }
}
