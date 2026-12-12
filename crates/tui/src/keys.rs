//! The key-binding table: every action with its keys, the screens it applies to and what it
//! needs (decisions D-4c.7 C6 and K8). Key input, the command palette and the bindings table in
//! `docs/tui.md` all read [`bindings`], so they cannot drift apart.
//!
//! The table is the shell's [`SHELL`] followed by each section's own lists: the admin and
//! operator screens export theirs from their modules ([`admin::BINDINGS`],
//! [`operator::BINDINGS`]), so adding a screen never edits this file.
//!
//! [`Key`] is this crate's own key type: the runtime translates Termite's input into it, so the
//! table and `update` stay free of Termite.

use std::fmt;

use crate::caps::{Capabilities, Need};
use crate::nav::Section;
use crate::screens::{ScreenId, admin, operator};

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
    /// Close the open modal, or return to Home.
    Back,
    /// Show a section's first sub-tab the caller can use.
    Section(Section),
    NextTab,
    PreviousTab,
    /// Show the sub-tab of this screen.
    Show(ScreenId),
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
    /// The help overlay: every key of the screen, and why some are missing.
    Help,
    /// Show or hide the sidebar (wide terminals only).
    ToggleSidebar,
    /// The next theme, saved to `tui.toml`.
    CycleTheme,
    /// Refresh the page now, also after a denial stopped its polling (at most once a second).
    RefreshNow,
    /// On the sign-in page: sign in again asking for the `rustdrive:admin` scope.
    AdminSignIn,
    NextField,
    PreviousField,
    Erase,
    /// A character typed into a prompt or form. Never in the table.
    Type(char),
    /// An action only admin screens handle.
    Admin(admin::Action),
    /// An action only operator screens handle.
    Operator(operator::Action),
}

/// Where a binding applies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    Global,
    /// Every screen with a list ([`ScreenId::is_list`]).
    Lists,
    /// Every screen with a form ([`ScreenId::is_form`]).
    Forms,
    Screens(&'static [ScreenId]),
}

impl Scope {
    /// Whether a binding of this scope works on `screen`.
    pub fn applies(self, screen: ScreenId) -> bool {
        match self {
            Self::Global => true,
            Self::Lists => screen.is_list(),
            Self::Forms => screen.is_form(),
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
    /// What the caller needs for the action to be offered at all (C8, K8); the server still
    /// enforces it.
    pub need: Option<Need>,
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

const BROWSER: &[ScreenId] = &[ScreenId::Browser];
const QUEUE: &[ScreenId] = &[ScreenId::Queue];
const LOGIN: &[ScreenId] = &[ScreenId::Login];
/// Where `Enter` (and `l`) opens the selected row: a folder, or a Home alert's screen.
const OPENS: &[ScreenId] = &[ScreenId::Browser, ScreenId::Home];

/// A binding anyone signed in is offered.
pub const fn bind(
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
        need: None,
    }
}

/// A binding offered only to callers holding `need`.
pub const fn bind_needing(
    action: Action,
    label: &'static str,
    keys: &'static [&'static [Key]],
    scope: Scope,
    need: Need,
) -> Binding {
    Binding {
        need: Some(need),
        ..bind(action, label, keys, scope)
    }
}

/// Every action, in the order the palette and `docs/tui.md` list them: the shell's, then each
/// admin screen's, then each operator screen's.
pub fn bindings() -> impl Iterator<Item = &'static Binding> {
    let groups = std::iter::once(SHELL)
        .chain(admin::BINDINGS.iter().copied())
        .chain(operator::BINDINGS.iter().copied());
    groups.flatten()
}

/// The shell's actions: quitting, sections and sub-tabs, modals, and the screens of Files,
/// Activity and the palette.
pub const SHELL: &[Binding] = &[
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
        Action::Section(Section::Home),
        "Show Home",
        &[&[Key::Char('1')]],
        Scope::Global,
    ),
    bind(
        Action::Section(Section::Files),
        "Show Files",
        &[&[Key::Char('2')]],
        Scope::Global,
    ),
    bind(
        Action::Section(Section::Activity),
        "Show Activity",
        &[&[Key::Char('3')]],
        Scope::Global,
    ),
    bind(
        Action::Section(Section::Admin),
        "Show Admin",
        &[&[Key::Char('4')]],
        Scope::Global,
    ),
    bind(
        Action::Section(Section::Operator),
        "Show Operator",
        &[&[Key::Char('5')]],
        Scope::Global,
    ),
    bind(
        Action::NextTab,
        "Next sub-tab",
        &[&[Key::Char(']')]],
        Scope::Global,
    ),
    bind(
        Action::PreviousTab,
        "Previous sub-tab",
        &[&[Key::Char('[')]],
        Scope::Global,
    ),
    bind(
        Action::Show(ScreenId::Queue),
        "Show transfers",
        &[],
        Scope::Global,
    ),
    bind(
        Action::Help,
        "Help: every key",
        &[&[Key::Char('?')]],
        Scope::Global,
    ),
    bind(
        Action::ToggleSidebar,
        "Toggle the sidebar",
        &[&[Key::Ctrl('b')]],
        Scope::Global,
    ),
    bind(
        Action::CycleTheme,
        "Next theme",
        &[&[Key::Ctrl('t')]],
        Scope::Global,
    ),
    bind(
        Action::RefreshNow,
        "Refresh now",
        &[&[Key::Ctrl('r')]],
        Scope::Global,
    ),
    bind(
        Action::AdminSignIn,
        "Sign in as an admin (rustdrive:admin)",
        &[&[Key::Char('L')]],
        Scope::Screens(LOGIN),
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
    bind_needing(
        Action::AuditVerify,
        "Verify the audit log",
        &[],
        Scope::Global,
        Need::Permission(AUDIT_PERMISSION),
    ),
    bind(
        Action::Down,
        "Move down",
        &[&[Key::Char('j')], &[Key::Down]],
        Scope::Lists,
    ),
    bind(
        Action::Up,
        "Move up",
        &[&[Key::Char('k')], &[Key::Up]],
        Scope::Lists,
    ),
    bind(
        Action::Top,
        "Go to the first row",
        &[&[Key::Char('g'), Key::Char('g')], &[Key::Home]],
        Scope::Lists,
    ),
    bind(
        Action::Bottom,
        "Go to the last row",
        &[&[Key::Char('G')], &[Key::End]],
        Scope::Lists,
    ),
    bind(
        Action::Open,
        "Open the selected row",
        &[&[Key::Char('l')], &[Key::Enter], &[Key::Right]],
        Scope::Screens(OPENS),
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
    bind(Action::Submit, "Submit", &[&[Key::Enter]], Scope::Forms),
    bind(
        Action::NextField,
        "Next field",
        &[&[Key::Tab]],
        Scope::Forms,
    ),
    bind(
        Action::PreviousField,
        "Previous field",
        &[&[Key::BackTab]],
        Scope::Forms,
    ),
    bind(
        Action::Erase,
        "Delete a character",
        &[&[Key::Backspace]],
        Scope::Forms,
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

/// The bindings offered on `screen` to a caller with these capabilities: the screen's own
/// first, so they win over global ones on the same key.
pub fn offered(screen: ScreenId, caps: &Capabilities) -> Vec<&'static Binding> {
    let own = bindings().filter(|b| b.scope != Scope::Global && b.scope.applies(screen));
    let global = bindings().filter(|b| b.scope == Scope::Global);
    own.chain(global).filter(|b| caps.allows(b.need)).collect()
}

/// Resolves `key` typed after the chord prefix `pending` on `screen`.
///
/// On a screen that takes text (a prompt or form), sequences that start with a plain character
/// are text, never actions, so `q` types a `q` there; a character no binding claims becomes
/// [`Action::Type`] on such a screen.
pub fn resolve(screen: ScreenId, caps: &Capabilities, pending: &[Key], key: Key) -> Resolution {
    let offered = offered(screen, caps);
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

    fn member() -> Capabilities {
        Capabilities::default()
    }

    use crate::nav::everything;

    #[test]
    fn vim_keys_move_and_open_in_the_browser() {
        let on = |key| resolve(ScreenId::Browser, &member(), &[], key);
        assert_eq!(on(Key::Char('j')), Resolution::Action(Action::Down));
        assert_eq!(on(Key::Char('k')), Resolution::Action(Action::Up));
        assert_eq!(on(Key::Char('l')), Resolution::Action(Action::Open));
        assert_eq!(on(Key::Char('h')), Resolution::Action(Action::Parent));
        assert_eq!(on(Key::Char('G')), Resolution::Action(Action::Bottom));
        assert_eq!(on(Key::Tab), Resolution::Action(Action::SwitchPane));
    }

    #[test]
    fn gg_is_a_chord_and_a_broken_chord_falls_back_to_the_last_key() {
        let browser = |pending: &[Key], key| resolve(ScreenId::Browser, &member(), pending, key);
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
            let on = |key| resolve(screen, &member(), &[], key);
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
            let binding = bindings().find(|b| b.action == action).expect("bound");
            binding.keys_label_on(screen)
        };
        assert_eq!(label_on(ScreenId::Browser, Action::Down), "j, Down");
        assert_eq!(label_on(ScreenId::Palette, Action::Down), "Down");
        assert_eq!(label_on(ScreenId::Search, Action::Quit), "Ctrl+c");
        assert_eq!(label_on(ScreenId::Palette, Action::Top), "Home");
    }

    #[test]
    fn audit_verify_is_offered_only_with_the_permission() {
        let has_audit = |caps: &Capabilities| {
            offered(ScreenId::Palette, caps)
                .iter()
                .any(|b| b.action == Action::AuditVerify)
        };
        assert!(!has_audit(&member()));
        let mut admin = member();
        admin.permissions.insert(AUDIT_PERMISSION.to_owned());
        assert!(has_audit(&admin));
    }

    #[test]
    fn screen_bindings_win_over_global_ones() {
        // Enter opens a folder in the browser and submits a form.
        assert_eq!(
            resolve(ScreenId::Browser, &member(), &[], Key::Enter),
            Resolution::Action(Action::Open)
        );
        assert_eq!(
            resolve(ScreenId::Share, &member(), &[], Key::Enter),
            Resolution::Action(Action::Submit)
        );
    }

    #[test]
    fn no_screen_binds_one_sequence_to_two_actions() {
        for screen in ScreenId::all() {
            let mut seen = HashSet::new();
            for binding in offered(screen, &everything()) {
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
        let labels: Vec<_> = bindings().map(Binding::keys_label).collect();
        assert!(labels.contains(&"g g, Home".to_owned()));
        assert!(labels.contains(&"q, Ctrl+c".to_owned()));
        assert!(bindings().all(|b| !matches!(b.action, Action::Type(_))));
    }

    #[test]
    fn no_two_global_bindings_share_a_sequence() {
        let mut seen = HashSet::new();
        for binding in bindings().filter(|b| b.scope == Scope::Global) {
            for keys in binding.keys {
                assert!(seen.insert(*keys), "{keys:?} is bound twice everywhere");
            }
        }
    }

    #[test]
    fn number_keys_show_sections_and_brackets_step_sub_tabs() {
        let on = |key| resolve(ScreenId::Browser, &member(), &[], key);
        for (section, key) in Section::ALL.into_iter().zip('1'..='5') {
            assert_eq!(
                on(Key::Char(key)),
                Resolution::Action(Action::Section(section))
            );
        }
        assert_eq!(on(Key::Char(']')), Resolution::Action(Action::NextTab));
        assert_eq!(on(Key::Char('[')), Resolution::Action(Action::PreviousTab));
        // In a prompt they are text.
        let typed = resolve(ScreenId::Search, &member(), &[], Key::Char('4'));
        assert_eq!(typed, Resolution::Action(Action::Type('4')));
    }

    #[test]
    fn list_and_form_keys_follow_the_screen_kind() {
        for screen in ScreenId::all() {
            let offers = |action| {
                offered(screen, &everything())
                    .iter()
                    .any(|b| b.action == action)
            };
            assert_eq!(offers(Action::Down), screen.is_list(), "{screen:?}");
            assert_eq!(offers(Action::Submit), screen.is_form(), "{screen:?}");
        }
    }
}
