// Item mapping after react-native-menu/menu ios/Shared/RCTMenuItem.swift (`createUIMenuElement`) @ v2.4.0
// (818dd7bdce68ad1c2c4bb09accd0b190dc26efae): pattern only, no code copied (third_party/react-native-community).
// The binding choice and the `os_action` mapping follow gpui_macos's `create_menu_item` (platform.rs).
//! `Platform::set_menus` as the iPad menu bar: the app delegate's `buildMenuWithBuilder:` adds GPUI's menus to the
//! main menu system, and a chosen item calls `on_app_menu_action`'s callback with its action.
//!
//! `menu_bar` decides on plain values (tested on the host as `ios-pure`): which system menu each GPUI menu goes to
//! (`SYSTEM_MENUS`), separators as inline groups (RCTMenuItem's `displayInline`), checked / disabled items as the
//! element's state and attributes, standard edit items left to UIKit's own Edit menu. `AppMenus::set` picks each
//! action's key command as macOS picks its key equivalent, chords only. `native` builds the UIKit elements: every item
//! is a `UICommand` (a `UIKeyCommand` with a shortcut) whose property list is its tag (`AppMenus::tag`), sent to the
//! app delegate's `gpuiMenuAction:`.

use gpui::{Action, KeyContext, Keymap, Menu, Modifiers, OperatingSystem, OsAction, OwnedMenu, OwnedMenuItem};

/// The system menus GPUI's menus join or replace (`UIMenuApplication`, `UIMenuFile`, …).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SystemMenu {
    Application,
    File,
    Edit,
    View,
    Window,
    Help,
}

/// Where a top-level GPUI menu goes in the iPad menu bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Placement {
    /// Its items go first in the system menu, which keeps UIKit's own commands (and their key commands).
    Join(SystemMenu),
    /// Replaces the system menu, keeping its identifier so menus placed relative to it still find it.
    Replace(SystemMenu),
    /// Its own menu, before the Window menu (where Apple puts an app's menus).
    BeforeWindow,
}

/// GPUI menu title → where it goes; any other title is `BeforeWindow`, and the first menu always joins the application
/// menu (it is the app menu on macOS). Edit joins: UIKit's Edit menu holds cut:, copy:, paste: and selectAll:, which
/// the text input view answers. Add a row for another standard menu.
const SYSTEM_MENUS: [(&str, Placement); 5] = [
    ("File", Placement::Replace(SystemMenu::File)),
    ("Edit", Placement::Join(SystemMenu::Edit)),
    ("View", Placement::Replace(SystemMenu::View)),
    ("Window", Placement::Replace(SystemMenu::Window)),
    ("Help", Placement::Replace(SystemMenu::Help)),
];

/// A key command's input: text, or one of UIKit's named keys (`UIKeyInputEscape`, …).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum KeyInput {
    Text(String),
    Escape,
    Up,
    Down,
    Left,
    Right,
    PageUp,
    PageDown,
    Home,
    End,
}

/// GPUI key name → UIKit's named key input. Add a row for another named key.
const NAMED_KEYS: [(&str, KeyInput); 9] = [
    ("escape", KeyInput::Escape),
    ("up", KeyInput::Up),
    ("down", KeyInput::Down),
    ("left", KeyInput::Left),
    ("right", KeyInput::Right),
    ("pageup", KeyInput::PageUp),
    ("pagedown", KeyInput::PageDown),
    ("home", KeyInput::Home),
    ("end", KeyInput::End),
];

/// GPUI key name → the text UIKit's key command input takes. Add a row for another key typed as text.
const NAMED_TEXT: [(&str, &str); 5] = [
    ("enter", "\r"),
    ("tab", "\t"),
    ("space", " "),
    ("backspace", "\u{8}"),
    ("delete", "\u{7f}"),
];

/// A GPUI key as a key command input: a named key, or a single character. Others (F keys, chords) get no shortcut.
pub(crate) fn key_input(key: &str) -> Option<KeyInput> {
    if let Some((_, text)) = NAMED_TEXT.iter().find(|(name, _)| *name == key) {
        return Some(KeyInput::Text(text.to_string()));
    }
    if let Some((_, input)) = NAMED_KEYS.iter().find(|(name, _)| *name == key) {
        return Some(input.clone());
    }
    let mut chars = key.chars();
    match (chars.next(), chars.next()) {
        (Some(_), None) => Some(KeyInput::Text(key.to_string())),
        _ => None,
    }
}

/// A key command's shortcut.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Shortcut {
    pub input: KeyInput,
    pub modifiers: Modifiers,
}

/// One menu element, RCTMenuAction's shape.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum MenuNode {
    Menu {
        title: String,
        /// `UIMenuOptions.displayInline`: a group between separators.
        inline: bool,
        children: Vec<MenuNode>,
    },
    Command {
        title: String,
        /// The item's index among the menus' actions, in menu order (`AppMenus::action`).
        index: usize,
        shortcut: Option<Shortcut>,
        checked: bool,
        /// Its own `disabled`, or a disabled menu above it (UIMenu has no disabled attribute; macOS disables the
        /// submenu's item, which disables everything in it).
        disabled: bool,
    },
}

/// A top-level menu and where it goes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TopMenu {
    pub placement: Placement,
    pub menu: MenuNode,
}

/// The menu bar `buildMenuWithBuilder:` builds.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct MenuBar {
    pub menus: Vec<TopMenu>,
    /// The app gave its own Undo or Redo item (macOS sends those to GPUI): UIKit's Undo/Redo group is removed, so
    /// there is one of each and one ⌘Z.
    pub own_undo_redo: bool,
}

/// What `menu_node` carries down the tree.
struct Walk<'a, F> {
    shortcut: &'a F,
    next_index: usize,
    own_undo_redo: bool,
}

/// GPUI's menus as the menu bar's. `shortcut` gives an action's key command, if any.
pub(crate) fn menu_bar(menus: &[OwnedMenu], shortcut: impl Fn(&dyn Action) -> Option<Shortcut>) -> MenuBar {
    let mut walk = Walk {
        shortcut: &shortcut,
        next_index: 0,
        own_undo_redo: false,
    };
    let menus = menus
        .iter()
        .enumerate()
        .map(|(position, menu)| TopMenu {
            placement: match SYSTEM_MENUS.iter().find(|(title, _)| *title == menu.name.as_ref()) {
                _ if position == 0 => Placement::Join(SystemMenu::Application),
                Some((_, placement)) => *placement,
                None => Placement::BeforeWindow,
            },
            menu: menu_node(menu, false, false, &mut walk),
        })
        .collect();
    MenuBar {
        menus,
        own_undo_redo: walk.own_undo_redo,
    }
}

fn menu_node<F: Fn(&dyn Action) -> Option<Shortcut>>(
    menu: &OwnedMenu,
    inline: bool,
    disabled_above: bool,
    walk: &mut Walk<'_, F>,
) -> MenuNode {
    let disabled_above = disabled_above || menu.disabled;
    // Separators split the items into groups; with more than one, each group is an inline menu.
    let mut groups: Vec<Vec<MenuNode>> = vec![Vec::new()];
    for item in &menu.items {
        let node = match item {
            OwnedMenuItem::Separator => {
                groups.push(Vec::new());
                continue;
            }
            // System menus (Services) have no iPad equivalent.
            OwnedMenuItem::SystemMenu(_) => continue,
            OwnedMenuItem::Submenu(submenu) => menu_node(submenu, false, disabled_above, walk),
            OwnedMenuItem::Action {
                name,
                action,
                os_action,
                checked,
                disabled,
            } => {
                let index = walk.next_index;
                walk.next_index += 1;
                // gpui_macos sends cut:, copy:, paste: and selectAll: to the first responder, and undo and redo to
                // GPUI. UIKit's Edit menu already has the first four, bound to those selectors with their ⌘ keys,
                // so the item is left to it (two would clash).
                match os_action {
                    Some(OsAction::Cut | OsAction::Copy | OsAction::Paste | OsAction::SelectAll) => continue,
                    Some(OsAction::Undo | OsAction::Redo) => walk.own_undo_redo = true,
                    None => {}
                }
                MenuNode::Command {
                    title: name.clone(),
                    index,
                    shortcut: (walk.shortcut)(action.as_ref()),
                    checked: *checked,
                    disabled: *disabled || disabled_above,
                }
            }
        };
        groups.last_mut().expect("starts with one group").push(node);
    }
    groups.retain(|group| !group.is_empty());
    let children = match groups.len() {
        0 | 1 => groups.into_iter().flatten().collect(),
        _ => groups
            .into_iter()
            .map(|children| MenuNode::Menu {
                title: String::new(),
                inline: true,
                children,
            })
            .collect(),
    };
    MenuNode::Menu {
        title: menu.name.to_string(),
        inline,
        children,
    }
}

/// The menus GPUI set, kept for `get_menus`, the menu bar and dispatch.
#[derive(Default)]
pub(crate) struct AppMenus {
    menus: Vec<OwnedMenu>,
    bar: MenuBar,
    /// Bumped by every `set`: UIKit rebuilds the menu bar after `set_menus` returns, so a command chosen in between
    /// is from the old menus, and its tag must not find whatever action now has its index.
    generation: u32,
}

impl AppMenus {
    pub(crate) fn set(&mut self, menus: Vec<Menu>, keymap: &Keymap) {
        // gpui_macos's DEFAULT_CONTEXT, on iOS.
        let mut workspace_context = KeyContext::new_with_defaults(OperatingSystem::Ios);
        workspace_context.add("Workspace");
        let mut pane_context = KeyContext::new_with_defaults(OperatingSystem::Ios);
        pane_context.add("Pane");
        let mut editor_context = KeyContext::new_with_defaults(OperatingSystem::Ios);
        editor_context.add("Editor");
        pane_context.extend(&editor_context);
        workspace_context.extend(&pane_context);
        let default_context = [workspace_context];

        let menus: Vec<OwnedMenu> = menus.into_iter().map(Menu::owned).collect();
        let bar = menu_bar(&menus, |action| {
            // gpui_macos's rule: the first binding whose context the default context satisfies, else the first; earlier
            // bindings on purpose (zed-industries/zed#23621). Only a one-keystroke binding is a shortcut.
            let bindings: Vec<_> = keymap.bindings_for_action(action).collect();
            let binding = bindings
                .iter()
                .find(|binding| {
                    binding
                        .predicate()
                        .is_none_or(|predicate| predicate.eval(&default_context))
                })
                .or(bindings.first())?;
            let [keystroke] = binding.keystrokes() else {
                return None;
            };
            // A key command is matched before the focused view gets the key, so only a chord (⌘ or ⌃) becomes
            // one: a plain key (space, enter, a letter) would be eaten while typing in a field.
            let modifiers = *keystroke.modifiers();
            if !(modifiers.platform || modifiers.control) {
                return None;
            }
            Some(Shortcut {
                input: key_input(keystroke.key())?,
                modifiers,
            })
        });
        *self = Self {
            menus,
            bar,
            generation: self.generation.wrapping_add(1),
        };
    }

    pub(crate) fn menus(&self) -> &[OwnedMenu] {
        &self.menus
    }

    pub(crate) fn bar(&self) -> &MenuBar {
        &self.bar
    }

    /// The property list of the command for the item at `index`: these menus' generation, then the index.
    pub(crate) fn tag(&self, index: usize) -> u64 {
        (u64::from(self.generation) << 32) | (index as u64 & u64::from(u32::MAX))
    }

    /// The action of the command tagged `tag`; `None` for a tag from older menus.
    pub(crate) fn action(&self, tag: u64) -> Option<Box<dyn Action>> {
        fn actions(items: &[OwnedMenuItem]) -> Box<dyn Iterator<Item = &Box<dyn Action>> + '_> {
            Box::new(items.iter().flat_map(|item| match item {
                OwnedMenuItem::Action { action, .. } => Box::new(std::iter::once(action)),
                OwnedMenuItem::Submenu(menu) => actions(&menu.items),
                OwnedMenuItem::Separator | OwnedMenuItem::SystemMenu(_) => Box::new(std::iter::empty()),
            }))
        }
        if tag >> 32 != u64::from(self.generation) {
            return None;
        }
        let index = usize::try_from(tag & u64::from(u32::MAX)).ok()?;
        self.menus
            .iter()
            .flat_map(|menu| actions(&menu.items))
            .nth(index)
            .map(|action| action.boxed_clone())
    }
}

#[cfg(target_os = "ios")]
pub(crate) use native::build_menus;

#[cfg(target_os = "ios")]
mod native {
    use super::{AppMenus, KeyInput, MenuNode, Placement, SystemMenu};
    use objc2::{MainThreadMarker, Message as _, rc::Retained, runtime::ProtocolObject, sel};
    use objc2_foundation::{NSArray, NSNumber, NSString};
    use objc2_ui_kit::{
        UICommand, UIKeyCommand, UIKeyInputDownArrow, UIKeyInputEnd, UIKeyInputEscape,
        UIKeyInputHome, UIKeyInputLeftArrow, UIKeyInputPageDown, UIKeyInputPageUp,
        UIKeyInputRightArrow, UIKeyInputUpArrow, UIKeyModifierFlags, UIMenu, UIMenuApplication,
        UIMenuBuilder, UIMenuEdit, UIMenuElement, UIMenuElementAttributes, UIMenuElementState,
        UIMenuFile, UIMenuHelp, UIMenuIdentifier, UIMenuOptions, UIMenuUndoRedo, UIMenuView,
        UIMenuWindow,
    };

    fn system_identifier(menu: SystemMenu) -> &'static UIMenuIdentifier {
        // SAFETY: UIKit's constant identifiers, set before any app code runs.
        unsafe {
            match menu {
                SystemMenu::Application => UIMenuApplication,
                SystemMenu::File => UIMenuFile,
                SystemMenu::Edit => UIMenuEdit,
                SystemMenu::View => UIMenuView,
                SystemMenu::Window => UIMenuWindow,
                SystemMenu::Help => UIMenuHelp,
            }
        }
    }

    fn input(input: &KeyInput) -> Retained<NSString> {
        // SAFETY: UIKit's constant key inputs, set before any app code runs.
        let named = unsafe {
            match input {
                KeyInput::Text(text) => return NSString::from_str(text),
                KeyInput::Escape => UIKeyInputEscape,
                KeyInput::Up => UIKeyInputUpArrow,
                KeyInput::Down => UIKeyInputDownArrow,
                KeyInput::Left => UIKeyInputLeftArrow,
                KeyInput::Right => UIKeyInputRightArrow,
                KeyInput::PageUp => UIKeyInputPageUp,
                KeyInput::PageDown => UIKeyInputPageDown,
                KeyInput::Home => UIKeyInputHome,
                KeyInput::End => UIKeyInputEnd,
            }
        };
        named.retain()
    }

    fn menu(
        title: &NSString,
        identifier: Option<&UIMenuIdentifier>,
        options: UIMenuOptions,
        children: &NSArray<UIMenuElement>,
        mtm: MainThreadMarker,
    ) -> Retained<UIMenu> {
        UIMenu::menuWithTitle_image_identifier_options_children(
            title, None, identifier, options, children, mtm,
        )
    }

    fn element(node: &MenuNode, menus: &AppMenus, mtm: MainThreadMarker) -> Retained<UIMenuElement> {
        match node {
            MenuNode::Menu {
                title,
                inline,
                children,
            } => {
                let children: Vec<_> = children
                    .iter()
                    .map(|child| element(child, menus, mtm))
                    .collect();
                let options = if *inline {
                    UIMenuOptions::DisplayInline
                } else {
                    UIMenuOptions::empty()
                };
                Retained::into_super(menu(
                    &NSString::from_str(title),
                    None,
                    options,
                    &NSArray::from_retained_slice(&children),
                    mtm,
                ))
            }
            MenuNode::Command {
                title,
                index,
                shortcut,
                checked,
                disabled,
            } => {
                let title = NSString::from_str(title);
                let property_list = NSNumber::new_u64(menus.tag(*index));
                let action = sel!(gpuiMenuAction:);
                // SAFETY: the property list is an NSNumber, a property-list type; the selector is the app delegate's.
                let command: Retained<UICommand> = unsafe {
                    match shortcut {
                        Some(shortcut) => {
                            let mut flags = UIKeyModifierFlags::empty();
                            for (on, flag) in [
                                (shortcut.modifiers.platform, UIKeyModifierFlags::Command),
                                (shortcut.modifiers.control, UIKeyModifierFlags::Control),
                                (shortcut.modifiers.alt, UIKeyModifierFlags::Alternate),
                                (shortcut.modifiers.shift, UIKeyModifierFlags::Shift),
                            ] {
                                if on {
                                    flags |= flag;
                                }
                            }
                            Retained::into_super(
                                UIKeyCommand::commandWithTitle_image_action_input_modifierFlags_propertyList(
                                    &title,
                                    None,
                                    action,
                                    &input(&shortcut.input),
                                    flags,
                                    Some(&property_list),
                                    mtm,
                                ),
                            )
                        }
                        None => UICommand::commandWithTitle_image_action_propertyList(
                            &title,
                            None,
                            action,
                            Some(&property_list),
                            mtm,
                        ),
                    }
                };
                if *checked {
                    command.setState(UIMenuElementState::On);
                }
                if *disabled {
                    command.setAttributes(UIMenuElementAttributes::Disabled);
                }
                Retained::into_super(command)
            }
        }
    }

    /// The app delegate's `buildMenuWithBuilder:` for the main menu system: adds each menu where `placement` says.
    pub(crate) fn build_menus(
        builder: &ProtocolObject<dyn UIMenuBuilder>,
        menus: &AppMenus,
        mtm: MainThreadMarker,
    ) {
        let bar = menus.bar();
        if bar.own_undo_redo {
            // SAFETY: UIKit's constant identifier.
            builder.removeMenuForIdentifier(unsafe { UIMenuUndoRedo });
        }
        for top in &bar.menus {
            let Ok(built) = Retained::downcast::<UIMenu>(element(&top.menu, menus, mtm)) else {
                continue;
            };
            match top.placement {
                Placement::Join(system) => {
                    let inline = menu(
                        &NSString::new(),
                        None,
                        UIMenuOptions::DisplayInline,
                        &built.children(),
                        mtm,
                    );
                    builder.insertChildMenu_atStartOfMenuForIdentifier(&inline, system_identifier(system));
                }
                Placement::Replace(system) => {
                    let identifier = system_identifier(system);
                    let replacement = menu(
                        &built.title(),
                        Some(identifier),
                        UIMenuOptions::empty(),
                        &built.children(),
                        mtm,
                    );
                    builder.replaceMenuForIdentifier_withMenu(identifier, &replacement)
                }
                Placement::BeforeWindow => builder.insertSiblingMenu_beforeMenuForIdentifier(
                    &built,
                    system_identifier(SystemMenu::Window),
                ),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{KeyBinding, MenuItem, NoAction};

    gpui::actions!(ios_app_menu_test, [Save]);

    fn command(title: &str, index: usize, disabled: bool) -> MenuNode {
        MenuNode::Command {
            title: title.to_string(),
            index,
            shortcut: None,
            checked: false,
            disabled,
        }
    }

    fn menu(title: &str, inline: bool, children: Vec<MenuNode>) -> MenuNode {
        MenuNode::Menu {
            title: title.to_string(),
            inline,
            children,
        }
    }

    fn os_item(name: &'static str, os_action: OsAction) -> MenuItem {
        MenuItem::os_action(name, NoAction, os_action)
    }

    #[test]
    fn menus_become_the_menu_bar() {
        let menus: Vec<OwnedMenu> = vec![
            Menu::new("Demo").items([MenuItem::action("About", NoAction)]),
            Menu::new("File").items([
                MenuItem::action("New", NoAction),
                MenuItem::separator(),
                MenuItem::action("Close", NoAction),
            ]),
            Menu::new("Tools").items([
                MenuItem::separator(),
                MenuItem::submenu(Menu::new("More").items([MenuItem::action("Deep", NoAction)])),
                MenuItem::separator(),
            ]),
            Menu::new("Edit").items([
                MenuItem::Action {
                    name: "Find".into(),
                    action: Box::new(NoAction),
                    os_action: None,
                    checked: true,
                    disabled: true,
                },
                os_item("Copy", OsAction::Copy),
                os_item("Undo", OsAction::Undo),
            ]),
            Menu::new("Window").disabled(true).items([MenuItem::action("Zoom", NoAction)]),
        ]
        .into_iter()
        .map(Menu::owned)
        .collect();
        let bar = menu_bar(&menus, |_| None);
        let rows: [(&str, TopMenu); 5] = [
            (
                "first menu joins the application menu",
                TopMenu {
                    placement: Placement::Join(SystemMenu::Application),
                    menu: menu("Demo", false, vec![command("About", 0, false)]),
                },
            ),
            (
                "File replaces the system File menu; separators make inline groups",
                TopMenu {
                    placement: Placement::Replace(SystemMenu::File),
                    menu: menu(
                        "File",
                        false,
                        vec![
                            menu("", true, vec![command("New", 1, false)]),
                            menu("", true, vec![command("Close", 2, false)]),
                        ],
                    ),
                },
            ),
            (
                "an own menu goes before Window; edge separators make no empty groups",
                TopMenu {
                    placement: Placement::BeforeWindow,
                    menu: menu("Tools", false, vec![menu("More", false, vec![command("Deep", 3, false)])]),
                },
            ),
            (
                "Edit joins UIKit's (its copy: stays); checked and disabled carry over; Copy is left to UIKit, Undo kept",
                TopMenu {
                    placement: Placement::Join(SystemMenu::Edit),
                    menu: menu(
                        "Edit",
                        false,
                        vec![
                            MenuNode::Command {
                                title: "Find".to_string(),
                                index: 4,
                                shortcut: None,
                                checked: true,
                                disabled: true,
                            },
                            command("Undo", 6, false),
                        ],
                    ),
                },
            ),
            (
                "a disabled menu disables its items",
                TopMenu {
                    placement: Placement::Replace(SystemMenu::Window),
                    menu: menu("Window", false, vec![command("Zoom", 7, true)]),
                },
            ),
        ];
        assert_eq!(bar.menus.len(), rows.len());
        for ((name, expected), actual) in rows.into_iter().zip(bar.menus) {
            assert_eq!(actual, expected, "{name}");
        }
        assert!(bar.own_undo_redo, "an own Undo removes UIKit's Undo/Redo group");
        assert!(!menu_bar(&menus[..1], |_| None).own_undo_redo, "no own Undo keeps it");
    }

    #[test]
    fn keys_become_key_inputs() {
        let text = |text: &str| Some(KeyInput::Text(text.to_string()));
        let rows: [(&str, Option<KeyInput>); 7] = [
            ("s", text("s")),
            (",", text(",")),
            ("enter", text("\r")),
            ("space", text(" ")),
            ("escape", Some(KeyInput::Escape)),
            ("up", Some(KeyInput::Up)),
            ("f1", None),
        ];
        for (key, input) in rows {
            assert_eq!(key_input(key), input, "{key}");
        }
    }

    #[test]
    fn bindings_become_shortcuts() {
        let shortcut = |key: &str, modifiers: Modifiers| {
            Some(Shortcut {
                input: KeyInput::Text(key.to_string()),
                modifiers,
            })
        };
        // (name, Save's bindings in keymap order as (keystrokes, context), the menu item's shortcut)
        let rows: [(&str, Vec<(&'static str, Option<&str>)>, Option<Shortcut>); 7] = [
            ("no binding", vec![], None),
            ("a ⌘ chord", vec![("cmd-s", None)], shortcut("s", Modifiers::command())),
            ("a ⌃ chord", vec![("ctrl-s", None)], shortcut("s", Modifiers::control())),
            ("a plain key is never one (typing)", vec![("space", None)], None),
            ("shift alone is no chord", vec![("shift-s", None)], None),
            (
                "the earliest binding the default context matches, as macOS",
                vec![("cmd-k", Some("Terminal")), ("cmd-s", Some("Editor")), ("cmd-d", None)],
                shortcut("s", Modifiers::command()),
            ),
            ("two keystrokes: none", vec![("cmd-k cmd-s", None)], None),
        ];
        for (name, bindings, expected) in rows {
            let keymap = Keymap::new(
                bindings
                    .into_iter()
                    .map(|(keys, context)| KeyBinding::new(keys, Save, context))
                    .collect(),
            );
            let mut menus = AppMenus::default();
            menus.set(vec![Menu::new("Demo").items([MenuItem::action("Save", Save)])], &keymap);
            let found = match &menus.bar().menus[0].menu {
                MenuNode::Menu { children, .. } => match &children[0] {
                    MenuNode::Command { shortcut, .. } => shortcut.clone(),
                    MenuNode::Menu { .. } => None,
                },
                MenuNode::Command { .. } => None,
            };
            assert_eq!(found, expected, "{name}");
        }
    }

    #[test]
    fn menu_tags_find_their_actions() {
        let demo = || {
            vec![
                Menu::new("Demo").items([MenuItem::action("About", NoAction)]),
                Menu::new("Tools").items([
                    MenuItem::separator(),
                    MenuItem::submenu(Menu::new("More").items([MenuItem::action("Deep", NoAction)])),
                ]),
            ]
        };
        let mut menus = AppMenus::default();
        menus.set(demo(), &Keymap::default());
        let old_tag = menus.tag(0);
        let mut newer = AppMenus::default();
        newer.set(demo(), &Keymap::default());
        newer.set(demo(), &Keymap::default());
        // (name, tag, has an action)
        let rows = [
            ("first item", newer.tag(0), true),
            ("in a submenu", newer.tag(1), true),
            ("past the end", newer.tag(2), false),
            ("from menus set_menus replaced (UIKit not yet rebuilt)", old_tag, false),
        ];
        for (name, tag, found) in rows {
            assert_eq!(newer.action(tag).is_some(), found, "{name}");
        }
        assert_eq!(newer.menus().len(), 2);
    }
}
