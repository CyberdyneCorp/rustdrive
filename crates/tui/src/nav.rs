//! Where the console is (decision K1): five [`Section`]s on the number keys, each with its
//! sub-tabs, and the [`Route`] to the one shown. Modals open over a route; the sign-in page is
//! outside the sections.
//!
//! Sections own their sub-tab lists: Home, Files and Activity here, Admin and Operator in
//! `screens/admin` and `screens/operator` ([`crate::screens::admin::TABS`]), so a screen module
//! adds its sub-tab without touching this file. A sub-tab whose [`Need`] the caller does not
//! hold is skipped; a section without a sub-tab the caller can use cannot be entered.

use crate::caps::{Capabilities, Need};
use crate::screens::{ScreenId, admin, operator};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Section {
    Home,
    Files,
    Activity,
    Admin,
    Operator,
}

/// One sub-tab of a section: the screen it shows and what the caller needs to see it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SubTab {
    pub title: &'static str,
    pub screen: ScreenId,
    pub need: Option<Need>,
}

impl SubTab {
    /// A sub-tab anyone signed in can see.
    pub const fn open(title: &'static str, screen: ScreenId) -> Self {
        Self {
            title,
            screen,
            need: None,
        }
    }

    /// A sub-tab shown only to callers holding `need`.
    pub const fn needing(title: &'static str, screen: ScreenId, need: Need) -> Self {
        Self {
            title,
            screen,
            need: Some(need),
        }
    }
}

const HOME: &[SubTab] = &[SubTab::open("Home", ScreenId::Home)];
const FILES: &[SubTab] = &[
    SubTab::open("Browser", ScreenId::Browser),
    SubTab::open("Transfers", ScreenId::Queue),
];
const ACTIVITY: &[SubTab] = &[SubTab::open("Feed", ScreenId::Activity)];

impl Section {
    /// In the order of their number keys, `1` to `5`.
    pub const ALL: [Self; 5] = [
        Self::Home,
        Self::Files,
        Self::Activity,
        Self::Admin,
        Self::Operator,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Self::Home => "Home",
            Self::Files => "Files",
            Self::Activity => "Activity",
            Self::Admin => "Admin",
            Self::Operator => "Operator",
        }
    }

    /// Every sub-tab, including those the caller cannot use.
    pub fn tabs(self) -> &'static [SubTab] {
        match self {
            Self::Home => HOME,
            Self::Files => FILES,
            Self::Activity => ACTIVITY,
            Self::Admin => admin::TABS,
            Self::Operator => operator::TABS,
        }
    }

    /// The indexes into [`Section::tabs`] of the sub-tabs the caller is offered: those they
    /// can use, and those shown disabled because only the admin scope is missing (K8).
    pub fn usable(self, caps: &Capabilities) -> Vec<usize> {
        let tabs = self.tabs().iter().enumerate();
        tabs.filter(|(_, tab)| caps.lists(tab.need))
            .map(|(index, _)| index)
            .collect()
    }

    /// Why a caller with nothing to use here cannot enter, for the notice of its number key.
    pub fn closed_reason(self) -> &'static str {
        if self.tabs().is_empty() {
            return "no screens here in this build yet";
        }
        match self {
            Self::Admin => "this account has no admin rights here",
            Self::Operator => "this account has no operator permission (drive.operator.read)",
            _ => "nothing here is available to you",
        }
    }
}

/// Every grant a need of the console names: each permission, role, scope and installation
/// permission of every binding and sub-tab. `rustdrive tui --demo` grants them all (K6), and
/// tests use them for a caller who may do everything.
pub fn everything() -> Capabilities {
    let tabs = Section::ALL.into_iter().flat_map(|s| s.tabs().iter());
    let tiles = crate::screens::home::TileId::ALL.into_iter();
    let needs = crate::keys::bindings()
        .filter_map(|b| b.need)
        .chain(tabs.filter_map(|t| t.need))
        .chain(tiles.filter_map(crate::screens::home::TileId::need));
    let mut caps = Capabilities::default();
    for need in needs {
        caps.grant(need);
    }
    caps
}

/// The section and sub-tab shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Route {
    pub section: Section,
    /// An index into the section's [`Section::tabs`].
    pub tab: usize,
}

impl Route {
    /// The first sub-tab of `section`.
    pub const fn new(section: Section) -> Self {
        Self { section, tab: 0 }
    }

    /// The route to `screen`, if a sub-tab shows it.
    pub fn to(screen: ScreenId) -> Option<Self> {
        Section::ALL.into_iter().find_map(|section| {
            let tab = section.tabs().iter().position(|t| t.screen == screen)?;
            Some(Self { section, tab })
        })
    }

    /// The first sub-tab of `section` the caller can use; `None` when there is none.
    pub fn enter(section: Section, caps: &Capabilities) -> Option<Self> {
        let tab = *section.usable(caps).first()?;
        Some(Self { section, tab })
    }

    /// The screen this route shows.
    pub fn screen(self) -> Option<ScreenId> {
        self.section.tabs().get(self.tab).map(|t| t.screen)
    }

    /// The next (`forward`) or previous usable sub-tab of the same section, wrapping around;
    /// the route itself when it is the only one.
    #[must_use]
    pub fn step(self, forward: bool, caps: &Capabilities) -> Self {
        let usable = self.section.usable(caps);
        let Some(here) = usable.iter().position(|tab| *tab == self.tab) else {
            return Self::enter(self.section, caps).unwrap_or(self);
        };
        let count = usable.len();
        let next = if forward {
            (here + 1) % count
        } else {
            (here + count - 1) % count
        };
        Self {
            tab: usable[next],
            ..self
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn member() -> Capabilities {
        Capabilities::default()
    }

    #[test]
    fn every_section_screen_has_one_route() {
        for section in Section::ALL {
            for (tab, sub) in section.tabs().iter().enumerate() {
                assert_eq!(Route::to(sub.screen), Some(Route { section, tab }));
                assert!(!sub.screen.is_modal(), "{:?} is a modal", sub.screen);
            }
        }
        assert_eq!(Route::to(ScreenId::Preview), None);
        assert_eq!(Route::to(ScreenId::Login), None);
    }

    #[test]
    fn sub_tabs_wrap_both_ways() {
        let files = Route::new(Section::Files);
        let transfers = files.step(true, &member());
        assert_eq!(transfers.screen(), Some(ScreenId::Queue));
        assert_eq!(transfers.step(true, &member()), files);
        assert_eq!(files.step(false, &member()), transfers);
        let home = Route::new(Section::Home);
        assert_eq!(home.step(true, &member()), home);
    }

    #[test]
    fn a_signed_in_member_sees_admin_only_for_their_access_keys() {
        // K8: a section shows when one of its screens is usable, and access keys need only the
        // read scope every session carries.
        let mut caps = member();
        caps.grant(crate::caps::Need::Scope("rustdrive:read"));
        caps.grant(crate::caps::Need::Scope("rustdrive:write"));
        let usable: Vec<&str> = Section::Admin
            .usable(&caps)
            .into_iter()
            .map(|tab| Section::Admin.tabs()[tab].title)
            .collect();
        assert_eq!(usable, ["Access keys"]);
        let entered = Route::enter(Section::Admin, &caps).and_then(Route::screen);
        assert_eq!(entered.map(ScreenId::title), Some("Access keys"));
        assert_eq!(Route::enter(Section::Operator, &caps), None);
    }

    #[test]
    fn a_caller_without_grants_enters_no_admin_or_operator_section() {
        assert_eq!(Section::Files.usable(&member()), [0, 1]);
        for section in [Section::Admin, Section::Operator] {
            assert_eq!(Route::enter(section, &member()), None, "{section:?}");
            for tab in section.tabs() {
                assert!(tab.need.is_some(), "{} needs nothing", tab.title);
            }
        }
    }
}
