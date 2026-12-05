//! The key-binding table: every action with its keys, the screens it applies to and the
//! permission it needs (decision D-4c.7 C6). Key input, the command palette and the bindings
//! table in `docs/tui.md` all read [`BINDINGS`], so they cannot drift apart.
//!
//! [`Key`] is this crate's own key type: the runtime translates Termite's input into it, so the
//! table and `update` stay free of Termite.

use std::fmt;

use crate::screens::ScreenId;

/// One key press, after modifiers are folded in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Key {
    Char(char),
    Ctrl(char),
    Enter,
    Esc,
    Tab,
    BackTab,
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    PageUp,
    PageDown,
    Backspace,
    Delete,
}

impl fmt::Display for Key {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = match self {
            Self::Char(' ') => "Space",
            Self::Char(c) => return write!(f, "{c}"),
            Self::Ctrl(c) => return write!(f, "Ctrl+{c}"),
            Self::Enter => "Enter",
            Self::Esc => "Esc",
            Self::Tab => "Tab",
            Self::BackTab => "Shift+Tab",
            Self::Up => "Up",
            Self::Down => "Down",
            Self::Left => "Left",
            Self::Right => "Right",
            Self::Home => "Home",
            Self::End => "End",
            Self::PageUp => "PageUp",
            Self::PageDown => "PageDown",
            Self::Backspace => "Backspace",
            Self::Delete => "Delete",
        };
        f.write_str(name)
    }
}

/// What a key (or the command palette) asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Action {
    Quit,
    /// Close the open modal, or return to the browser.
    Back,
    ShowBrowser,
    ShowQueue,
    ShowActivity,
    Search,
    Palette,
    AuditVerify,
    Down,
    Up,
    Top,
    Bottom,
    /// Open the selected folder.
    Open,
    Parent,
    SwitchPane,
    Refresh,
    Preview,
    Share,
    /// Mark or unmark the row under the cursor for copying.
    Mark,
    /// Copy the marked files (else the selected one) to the other pane: uploads or downloads.
    Copy,
    PauseResume,
    Cancel,
    Submit,
    NextField,
    PreviousField,
    Erase,
    /// A character typed into a prompt or form. Never in the table.
    Type(char),
}

/// Where a binding applies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    Global,
    Screens(&'static [ScreenId]),
}

impl Scope {
    fn applies(self, screen: ScreenId) -> bool {
        match self {
            Self::Global => true,
            Self::Screens(screens) => screens.contains(&screen),
        }
    }
}

/// One row of the table. `keys` lists alternative sequences; a sequence of two keys (`g g`) is
/// a chord. An empty `keys` means the action is reachable from the command palette only.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Binding {
    pub action: Action,
    pub label: &'static str,
    pub keys: &'static [&'static [Key]],
    pub scope: Scope,
    /// The `GET /v1/me` permission the action needs to be offered at all (C8); the server
    /// still enforces it.
    pub permission: Option<&'static str>,
}

impl Binding {
    /// The keys as shown to people, such as `j, Down` or `g g`.
    pub fn keys_label(&self) -> String {
        label(self.keys)
    }

    /// The sequences that fire on `screen`: where plain characters are text, those starting
    /// with one type it instead.
    pub fn live_keys(&self, screen: ScreenId) -> Vec<&'static [Key]> {
        let keys = self.keys.iter().copied();
        keys.filter(|seq| !typed_as_text(screen, seq)).collect()
    }

    /// [`Binding::keys_label`] limited to [`Binding::live_keys`], for the hints of `screen`.
    pub fn keys_label_on(&self, screen: ScreenId) -> String {
        label(&self.live_keys(screen))
    }
}

fn label(keys: &[&[Key]]) -> String {
    keys.iter()
        .map(|seq| {
            seq.iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(" ")
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// On a screen that takes text, a sequence starting with a plain character is text.
fn typed_as_text(screen: ScreenId, sequence: &[Key]) -> bool {
    screen.takes_text() && matches!(sequence.first(), Some(Key::Char(_)))
}

/// The permission that gates the audit-verify action.
pub const AUDIT_PERMISSION: &str = "drive.admin.audit";

const LISTS: &[ScreenId] = &[
    ScreenId::Browser,
    ScreenId::Queue,
    ScreenId::Activity,
    ScreenId::Search,
    ScreenId::Palette,
];
const BROWSER: &[ScreenId] = &[ScreenId::Browser];
const QUEUE: &[ScreenId] = &[ScreenId::Queue];
const FORMS: &[ScreenId] = &[
    ScreenId::Login,
    ScreenId::Search,
    ScreenId::Palette,
    ScreenId::Share,
];

const fn bind(
    action: Action,
    label: &'static str,
    keys: &'static [&'static [Key]],
    scope: Scope,
) -> Binding {
    Binding {
        action,
        label,
        keys,
        scope,
        permission: None,
    }
}

/// Every action, in the order the palette and `docs/tui.md` list them.
pub const BINDINGS: &[Binding] = &[
    bind(
        Action::Quit,
        "Quit",
        &[&[Key::Char('q')], &[Key::Ctrl('c')]],
        Scope::Global,
    ),
    bind(
        Action::Back,
        "Close or go back",
        &[&[Key::Esc]],
        Scope::Global,
    ),
    bind(
        Action::ShowBrowser,
        "Show the browser",
        &[&[Key::Char('1')]],
        Scope::Global,
    ),
    bind(
        Action::ShowQueue,
        "Show the transfer queue",
        &[&[Key::Char('2')]],
        Scope::Global,
    ),
    bind(
        Action::ShowActivity,
        "Show the activity feed",
        &[&[Key::Char('3')]],
        Scope::Global,
    ),
    bind(
        Action::Search,
        "Search",
        &[&[Key::Char('/')]],
        Scope::Global,
    ),
    bind(
        Action::Palette,
        "Command palette",
        &[&[Key::Char(':')]],
        Scope::Global,
    ),
    Binding {
        action: Action::AuditVerify,
        label: "Verify the audit log",
        keys: &[],
        scope: Scope::Global,
        permission: Some(AUDIT_PERMISSION),
    },
    bind(
        Action::Down,
        "Move down",
        &[&[Key::Char('j')], &[Key::Down]],
        Scope::Screens(LISTS),
    ),
    bind(
        Action::Up,
        "Move up",
        &[&[Key::Char('k')], &[Key::Up]],
        Scope::Screens(LISTS),
    ),
    bind(
        Action::Top,
        "Go to the first row",
        &[&[Key::Char('g'), Key::Char('g')], &[Key::Home]],
        Scope::Screens(LISTS),
    ),
    bind(
        Action::Bottom,
        "Go to the last row",
        &[&[Key::Char('G')], &[Key::End]],
        Scope::Screens(LISTS),
    ),
    bind(
        Action::Open,
        "Open the selected folder",
        &[&[Key::Char('l')], &[Key::Enter], &[Key::Right]],
        Scope::Screens(BROWSER),
    ),
    bind(
        Action::Parent,
        "Go to the parent folder",
        &[&[Key::Char('h')], &[Key::Left], &[Key::Backspace]],
        Scope::Screens(BROWSER),
    ),
    bind(
        Action::SwitchPane,
        "Switch pane",
        &[&[Key::Tab]],
        Scope::Screens(BROWSER),
    ),
    bind(
        Action::Refresh,
        "Refresh",
        &[&[Key::Char('r')]],
        Scope::Screens(BROWSER),
    ),
    bind(
        Action::Preview,
        "Preview",
        &[&[Key::Char('p')]],
        Scope::Screens(BROWSER),
    ),
    bind(
        Action::Share,
        "Share",
        &[&[Key::Char('s')]],
        Scope::Screens(BROWSER),
    ),
    bind(
        Action::Mark,
        "Mark a file for copying",
        &[&[Key::Char(' ')], &[Key::Char('v')]],
        Scope::Screens(BROWSER),
    ),
    bind(
        Action::Copy,
        "Copy to the other pane",
        &[&[Key::Char('c')]],
        Scope::Screens(BROWSER),
    ),
    bind(
        Action::PauseResume,
        "Pause or resume a transfer",
        &[&[Key::Char(' ')]],
        Scope::Screens(QUEUE),
    ),
    bind(
        Action::Cancel,
        "Cancel a transfer",
        &[&[Key::Char('x')]],
        Scope::Screens(QUEUE),
    ),
    bind(
        Action::Submit,
        "Submit",
        &[&[Key::Enter]],
        Scope::Screens(FORMS),
    ),
    bind(
        Action::NextField,
        "Next field",
        &[&[Key::Tab]],
        Scope::Screens(FORMS),
    ),
    bind(
        Action::PreviousField,
        "Previous field",
        &[&[Key::BackTab]],
        Scope::Screens(FORMS),
    ),
    bind(
        Action::Erase,
        "Delete a character",
        &[&[Key::Backspace]],
        Scope::Screens(FORMS),
    ),
];

/// What a key press means on a screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Resolution {
    Action(Action),
    /// The keys so far start a chord; wait for the next key.
    Pending,
    Unbound,
}

/// The bindings offered on `screen` to a caller with these permissions: the screen's own first,
/// so they win over global ones on the same key.
pub fn offered(screen: ScreenId, permits: impl Fn(&str) -> bool) -> Vec<&'static Binding> {
    let allowed = |b: &&Binding| b.permission.is_none_or(&permits);
    let own = BINDINGS
        .iter()
        .filter(|b| b.scope != Scope::Global && b.scope.applies(screen));
    let global = BINDINGS.iter().filter(|b| b.scope == Scope::Global);
    own.chain(global).filter(allowed).collect()
}

/// Resolves `key` typed after the chord prefix `pending` on `screen`.
///
/// On a screen that takes text (a prompt or form), sequences that start with a plain character
/// are text, never actions, so `q` types a `q` there; a character no binding claims becomes
/// [`Action::Type`] on such a screen.
pub fn resolve(
    screen: ScreenId,
    permits: impl Fn(&str) -> bool,
    pending: &[Key],
    key: Key,
) -> Resolution {
    let offered = offered(screen, permits);
    let mut sequence = pending.to_vec();
    sequence.push(key);
    match lookup(screen, &offered, &sequence) {
        Resolution::Unbound if !pending.is_empty() => match lookup(screen, &offered, &[key]) {
            Resolution::Unbound => typed(screen, key),
            found => found,
        },
        Resolution::Unbound => typed(screen, key),
        found => found,
    }
}

fn lookup(screen: ScreenId, offered: &[&Binding], sequence: &[Key]) -> Resolution {
    if typed_as_text(screen, sequence) {
        return Resolution::Unbound;
    }
    let sequences = || {
        offered
            .iter()
            .flat_map(|b| b.keys.iter().map(|k| (b.action, *k)))
    };
    if let Some((action, _)) = sequences().find(|(_, keys)| *keys == sequence) {
        return Resolution::Action(action);
    }
    if sequences().any(|(_, keys)| keys.starts_with(sequence)) {
        return Resolution::Pending;
    }
    Resolution::Unbound
}

fn typed(screen: ScreenId, key: Key) -> Resolution {
    match key {
        Key::Char(c) if screen.takes_text() => Resolution::Action(Action::Type(c)),
        _ => Resolution::Unbound,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    const ALL: [ScreenId; 9] = ScreenId::ALL;

    fn member(_: &str) -> bool {
        false
    }

    fn admin(permission: &str) -> bool {
        permission == AUDIT_PERMISSION
    }

    #[test]
    fn vim_keys_move_and_open_in_the_browser() {
        let on = |key| resolve(ScreenId::Browser, member, &[], key);
        assert_eq!(on(Key::Char('j')), Resolution::Action(Action::Down));
        assert_eq!(on(Key::Char('k')), Resolution::Action(Action::Up));
        assert_eq!(on(Key::Char('l')), Resolution::Action(Action::Open));
        assert_eq!(on(Key::Char('h')), Resolution::Action(Action::Parent));
        assert_eq!(on(Key::Char('G')), Resolution::Action(Action::Bottom));
        assert_eq!(on(Key::Tab), Resolution::Action(Action::SwitchPane));
    }

    #[test]
    fn gg_is_a_chord_and_a_broken_chord_falls_back_to_the_last_key() {
        let browser = |pending: &[Key], key| resolve(ScreenId::Browser, member, pending, key);
        assert_eq!(browser(&[], Key::Char('g')), Resolution::Pending);
        let g = [Key::Char('g')];
        assert_eq!(browser(&g, Key::Char('g')), Resolution::Action(Action::Top));
        assert_eq!(
            browser(&g, Key::Char('j')),
            Resolution::Action(Action::Down)
        );
        assert_eq!(browser(&g, Key::Char('z')), Resolution::Unbound);
    }

    #[test]
    fn text_screens_take_characters_as_text_and_keep_special_keys() {
        for screen in [ScreenId::Search, ScreenId::Palette, ScreenId::Share] {
            let on = |key| resolve(screen, member, &[], key);
            assert_eq!(on(Key::Char('q')), Resolution::Action(Action::Type('q')));
            assert_eq!(on(Key::Char('j')), Resolution::Action(Action::Type('j')));
            assert_eq!(on(Key::Char(':')), Resolution::Action(Action::Type(':')));
            assert_eq!(on(Key::Esc), Resolution::Action(Action::Back));
            assert_eq!(on(Key::Enter), Resolution::Action(Action::Submit));
            assert_eq!(on(Key::Backspace), Resolution::Action(Action::Erase));
            assert_eq!(on(Key::Ctrl('c')), Resolution::Action(Action::Quit));
        }
    }

    #[test]
    fn text_screens_label_only_the_keys_that_fire_there() {
        let label_on = |screen, action| {
            let binding = BINDINGS.iter().find(|b| b.action == action).expect("bound");
            binding.keys_label_on(screen)
        };
        assert_eq!(label_on(ScreenId::Browser, Action::Down), "j, Down");
        assert_eq!(label_on(ScreenId::Palette, Action::Down), "Down");
        assert_eq!(label_on(ScreenId::Search, Action::Quit), "Ctrl+c");
        assert_eq!(label_on(ScreenId::Palette, Action::Top), "Home");
    }

    #[test]
    fn audit_verify_is_offered_only_with_the_permission() {
        let has_audit = |permits: fn(&str) -> bool| {
            offered(ScreenId::Palette, permits)
                .iter()
                .any(|b| b.action == Action::AuditVerify)
        };
        assert!(!has_audit(member));
        assert!(has_audit(admin));
    }

    #[test]
    fn screen_bindings_win_over_global_ones() {
        // Enter opens a folder in the browser and submits a form.
        assert_eq!(
            resolve(ScreenId::Browser, member, &[], Key::Enter),
            Resolution::Action(Action::Open)
        );
        assert_eq!(
            resolve(ScreenId::Share, member, &[], Key::Enter),
            Resolution::Action(Action::Submit)
        );
    }

    #[test]
    fn no_screen_binds_one_sequence_to_two_actions() {
        for screen in ALL {
            let mut seen = HashSet::new();
            for binding in offered(screen, admin) {
                if binding.scope == Scope::Global {
                    continue;
                }
                for keys in binding.keys {
                    assert!(seen.insert(*keys), "{screen:?} binds {keys:?} twice");
                }
            }
        }
    }

    #[test]
    fn every_action_but_typing_is_in_the_table() {
        let labels: Vec<_> = BINDINGS.iter().map(Binding::keys_label).collect();
        assert!(labels.contains(&"g g, Home".to_owned()));
        assert!(labels.contains(&"q, Ctrl+c".to_owned()));
        assert!(
            BINDINGS
                .iter()
                .all(|b| !matches!(b.action, Action::Type(_)))
        );
    }
}
