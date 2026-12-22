//! The root `view`: the console's shell (decisions K1, K15 to K17) around the page.
//!
//! - a top bar: the brand, and on the right the theme and the admin badge;
//! - the sections as tabs, with an animated track under the active one; Admin and Operator are
//!   left out for callers who can use nothing there (K8);
//! - the sidebar on terminals from 100 columns (`Ctrl+b`): every section with its sub-tabs;
//! - the sub-tabs of a section with more than one, then the page (or the modal over it), which
//!   slides in on a switch;
//! - the notice line and the key hints;
//! - over everything: toasts in the bottom-right corner, and the help overlay (`?`).
//!
//! A pure function of [`State`]: no I/O and no clock (decision D-4c.1). Colors come from the
//! theme's [`Palette`]; [`crate::theme::stylesheet`] styles the classes used here.

use termite::{Layer, Node, Pane, PaneMode, RichText, Size, TabTrack};

use crate::caps::{ADMIN_SIGN_IN_HINT, Offer};
use crate::keys::{self, Action, Binding, Scope};
use crate::nav::{Route, Section};
use crate::screens::{
    ScreenId, activity, admin, audit, browser, home, login, operator, palette, preview, queue,
    search, share,
};
use crate::state::{Level, State};
use crate::theme::{Palette, palette as palette_of};
use crate::ui::{line, on, panel, para, span, strong};

/// The root node's key. Workers are owned by it, so it must stay mounted.
pub const ROOT: u64 = 1;
const SHELL: u64 = 2;
const TOPBAR: u64 = 3;
const NOTICE: u64 = 4;
const HINTS: u64 = 5;
const BRAND: u64 = 6;
const WHO: u64 = 7;
/// The sections' tab strip; its panes are [`SECTION_PANES`] + the section's index.
pub const SECTIONS: u64 = 8;
pub const SECTION_PANES: u64 = 20;
const BODY: u64 = 30;
const SIDEBAR: u64 = 31;
const SIDE_TITLE: u64 = 32;
/// Sidebar entries: + section × [`SIDE_STRIDE`] (the section's row) + 1 + sub-tab. After the
/// help overlay's keys, so Admin's twelve sub-tabs fit.
const SIDE_ENTRIES: u64 = 700;
/// Keys per section in the sidebar: its row and up to [`MAX_TABS`] sub-tabs.
const SIDE_STRIDE: u64 = 20;
/// The most sub-tabs a section may have; `tests::every_section_fits_its_key_ranges` checks it.
const MAX_TABS: usize = 19;
const PAGE_COLUMN: u64 = 100;
const SUBTABS: u64 = 101;
/// Sub-tab labels: + sub-tab index (below [`PAGE_SLIDE`]).
const SUBTAB_ENTRIES: u64 = 110;
/// The page, inside the node that slides it in.
pub const PAGE_SLIDE: u64 = 130;
const PAGE: u64 = 131;
const LOCKED: u64 = 140;
const LOGIN_CARD: u64 = 150;
const TOASTS: u64 = 200;
const HELP: u64 = 300;

/// The transition that slides the page in on a section or sub-tab switch.
pub const SLIDE_TRANSITION: u64 = 1;

/// Most key hints shown at the bottom; the palette and `?` list them all.
const MAX_HINTS: usize = 7;
const TOAST_WIDTH: u16 = 44;

pub fn view(state: &State) -> Node {
    let p = palette_of(state.display.theme);
    let shell = Node::column(
        SHELL,
        vec![
            topbar(state, &p),
            middle(state, &p),
            notice(state, &p),
            hints(state, &p),
        ],
    )
    .identified("root");
    let mut overlays = toasts(state, &p);
    if state.help {
        overlays.push(help(state, &p));
    }
    Node::layers(ROOT, shell, overlays)
}

fn topbar(state: &State, p: &Palette) -> Node {
    let mut right = Vec::new();
    if state.signed_in() && state.caps.scopes.contains(crate::caps::ADMIN_SCOPE) {
        right.push(on(" admin ", p.on_accent, p.accent));
        right.push(span("  ", p.muted));
    }
    right.push(span(format!("◐ {}", state.display.theme), p.muted));
    right.push(span("   ? help", p.muted));
    let brand = line(
        BRAND,
        vec![strong("◆ rustdrive", p.accent), span("  console", p.muted)],
    )
    .identified("brand");
    let who = Node::rich_text(
        WHO,
        RichText {
            spans: right,
            align: termite::TextAlign::End,
            rows: Some(1),
            ..RichText::default()
        },
    )
    .identified("who");
    Node::row(TOPBAR, vec![brand, who]).identified("topbar")
}

/// The section tabs around the body, or the sign-in page alone.
fn middle(state: &State, p: &Palette) -> Node {
    if !state.signed_in() {
        return login_page(state, p);
    }
    let shown = shown_sections(state);
    let panes = shown
        .iter()
        .map(|section| {
            let key = section_pane(*section);
            let node = if *section == state.route.section {
                Node::column(key, vec![body(state, p)]).class("fill")
            } else {
                Node::label(key, "")
            };
            Pane {
                label: format!("{} {}", number(*section), section.title()),
                node,
            }
        })
        .collect();
    let track = if state.display.reduced_motion {
        TabTrack::default().with_duration_ms(0)
    } else {
        TabTrack::default().with_duration_ms(220)
    };
    Node::panes(
        SECTIONS,
        PaneMode::Tabs,
        panes,
        Some(section_pane(state.route.section)),
    )
    .with_tab_track(track)
    .identified("sections")
}

/// The sections shown as tabs: those the caller can enter (K8).
pub fn shown_sections(state: &State) -> Vec<Section> {
    Section::ALL
        .into_iter()
        .filter(|s| *s == state.route.section || Route::enter(*s, &state.caps).is_some())
        .collect()
}

pub fn section_pane(section: Section) -> u64 {
    let index = Section::ALL.iter().position(|s| *s == section).unwrap_or(0);
    SECTION_PANES + index as u64
}

/// The section of a pane key of the tab strip.
pub fn section_of_pane(key: u64) -> Option<Section> {
    let index = usize::try_from(key.checked_sub(SECTION_PANES)?).ok()?;
    Section::ALL.get(index).copied()
}

fn number(section: Section) -> usize {
    Section::ALL.iter().position(|s| *s == section).unwrap_or(0) + 1
}

fn body(state: &State, p: &Palette) -> Node {
    let mut columns = Vec::new();
    if state.sidebar_shown() {
        columns.push(sidebar(state, p));
    }
    let mut page = Vec::new();
    if let Some(tabs) = subtabs(state, p) {
        page.push(tabs);
    }
    let content = Node::column(PAGE, vec![screen(state, state.active(), p)]).identified("page");
    page.push(
        Node::animated(
            PAGE_SLIDE,
            SLIDE_TRANSITION,
            termite::MotionProperty::X,
            content,
        )
        .class("fill"),
    );
    columns.push(Node::column(PAGE_COLUMN, page).identified("page-column"));
    Node::row(BODY, columns).identified("body")
}

fn sidebar(state: &State, p: &Palette) -> Node {
    let mut rows = vec![line(SIDE_TITLE, vec![strong("SECTIONS", p.muted)]).class("side-title")];
    for section in shown_sections(state) {
        let base = SIDE_ENTRIES + (number(section) as u64 - 1) * SIDE_STRIDE;
        let active_section = section == state.route.section;
        let entry = Node::label(base, format!("{} {}", number(section), section.title()));
        rows.push(entry.class(if active_section {
            "side-active"
        } else {
            "side-entry"
        }));
        let usable = section.usable(&state.caps);
        if usable.len() < 2 {
            continue;
        }
        for index in usable {
            let tab = &section.tabs()[index];
            let key = base + 1 + index as u64;
            let active = active_section && state.route.tab == index;
            let locked = state.caps.offer(tab.need) == Offer::Disabled;
            let label = if locked {
                format!("{} ⊘", tab.title)
            } else {
                tab.title.to_owned()
            };
            let (mark, color) = match (active, locked) {
                (true, _) => ("› ", p.accent),
                (false, true) => ("  ", p.muted),
                (false, false) => ("  ", p.text),
            };
            rows.push(line(
                key,
                vec![strong(format!("  {mark}"), p.accent), span(label, color)],
            ));
        }
    }
    Node::column(SIDEBAR, rows).identified("sidebar")
}

/// The sub-tab row of a section with more than one sub-tab offered.
fn subtabs(state: &State, p: &Palette) -> Option<Node> {
    let section = state.route.section;
    let usable = section.usable(&state.caps);
    if usable.len() < 2 {
        return None;
    }
    let mut labels = Vec::new();
    for index in usable {
        let tab = &section.tabs()[index];
        let key = SUBTAB_ENTRIES + index as u64;
        let locked = state.caps.offer(tab.need) == Offer::Disabled;
        let text = if locked {
            format!("{} ⊘", tab.title)
        } else {
            tab.title.to_owned()
        };
        let class = if index == state.route.tab {
            "subtab-active"
        } else {
            "subtab"
        };
        labels.push(Node::label(key, text).class(class));
    }
    labels.push(line(SUBTABS + 1, vec![span("  [ ] switch", p.muted)]).class("subtab"));
    Some(Node::row(SUBTABS, labels).identified("subtabs"))
}

/// What a click on node `key` asks for: a sidebar entry, a sub-tab or a Home alert.
pub fn clicked(state: &State, key: u64) -> Option<Action> {
    if let Some(offset) = key.checked_sub(SIDE_ENTRIES)
        && offset < SIDE_STRIDE * Section::ALL.len() as u64
    {
        let section = *Section::ALL.get(usize::try_from(offset / SIDE_STRIDE).ok()?)?;
        return Some(match offset % SIDE_STRIDE {
            0 => Action::Section(section),
            tab => Action::Show(section.tabs().get(usize::try_from(tab - 1).ok()?)?.screen),
        });
    }
    if let Some(index) = key.checked_sub(SUBTAB_ENTRIES)
        && index < MAX_TABS as u64
    {
        let tab = state
            .route
            .section
            .tabs()
            .get(usize::try_from(index).ok()?)?;
        return Some(Action::Show(tab.screen));
    }
    home::clicked(state, key)
}

fn notice(state: &State, p: &Palette) -> Node {
    let Some(notice) = &state.notice else {
        return Node::label(NOTICE, "").identified("notice");
    };
    let (mark, color) = match notice.level {
        Level::Info => ("● ", p.info),
        Level::Warning => ("▲ ", p.warning),
        Level::Error => ("✖ ", p.danger),
    };
    line(
        NOTICE,
        vec![strong(mark, color), span(notice.text.clone(), color)],
    )
    .identified("notice")
}

fn hints(state: &State, p: &Palette) -> Node {
    let screen = state.active();
    let mut spans = Vec::new();
    let offered = keys::offered(screen, &state.caps);
    let shown = offered
        .iter()
        .filter(|b| !b.live_keys(screen).is_empty() && !is_chrome(b))
        .take(MAX_HINTS);
    for binding in shown {
        let keys = first_keys(binding, screen);
        spans.push(strong(keys, p.accent));
        spans.push(span(format!(" {}   ", short_label(binding)), p.muted));
    }
    line(HINTS, spans).identified("hints")
}

/// Shell keys every screen has, left out of the hints line (the help overlay lists them).
fn is_chrome(binding: &Binding) -> bool {
    matches!(
        binding.action,
        Action::Section(_)
            | Action::Help
            | Action::ToggleSidebar
            | Action::CycleTheme
            | Action::RefreshNow
            | Action::NextTab
            | Action::PreviousTab
            | Action::Erase
            | Action::PreviousField
    )
}

fn first_keys(binding: &Binding, screen: ScreenId) -> String {
    binding
        .live_keys(screen)
        .first()
        .map(|seq| {
            seq.iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(" ")
        })
        .unwrap_or_default()
}

fn short_label(binding: &Binding) -> &'static str {
    match binding.action {
        Action::Quit => "quit",
        Action::Back => "back",
        Action::Search => "search",
        Action::Palette => "commands",
        Action::Down => "down",
        Action::Up => "up",
        Action::Top => "top",
        Action::Bottom => "bottom",
        Action::Open => "open",
        Action::Parent => "parent",
        Action::SwitchPane => "pane",
        Action::Refresh => "refresh",
        Action::Preview => "preview",
        Action::Share => "share",
        Action::Mark => "mark",
        Action::Copy => "copy",
        Action::Submit => "submit",
        _ => binding.label,
    }
}

fn screen(state: &State, screen: ScreenId, p: &Palette) -> Node {
    if state.modal.is_none() && state.page_offer() == Offer::Disabled {
        return locked(state, p);
    }
    match screen {
        ScreenId::Login => login::view(&state.login),
        ScreenId::Home => home::view(state, p, page_width(state)),
        ScreenId::Browser => browser::view(&state.browser),
        ScreenId::Queue => queue::view(&state.queue),
        ScreenId::Activity => activity::view(&state.activity),
        ScreenId::Preview => preview::view(&state.preview, page_width(state)),
        ScreenId::Share => share::view(&state.share),
        ScreenId::Search => search::view(&state.search),
        ScreenId::Palette => palette::view(&state.palette),
        ScreenId::Audit => audit::view(&state.audit),
        ScreenId::Admin(screen) => admin::kit::style::with_palette(p, || {
            admin::kit::style::with_width(page_width(state), || admin::view(&state.admin, screen))
        }),
        ScreenId::Operator(screen) => {
            let frame = operator::Frame {
                p,
                width: page_width(state),
                height: page_height(state),
            };
            operator::view(&state.operator, screen, &frame)
        }
    }
}

/// The columns the page gets: the window less the sidebar and the page's padding.
fn page_width(state: &State) -> u16 {
    let sidebar = if state.sidebar_shown() { 20 } else { 0 };
    state.size.columns.saturating_sub(sidebar + 2)
}

/// The rows the page gets: the window less the top bar, the section tabs, the sub-tabs, the
/// notice and the hints.
fn page_height(state: &State) -> u16 {
    state.size.rows.saturating_sub(6)
}

/// A page the caller would see with the admin scope: why it is locked, and how to unlock it.
fn locked(state: &State, p: &Palette) -> Node {
    let title = state.page().title();
    panel(
        LOCKED,
        &format!("{title} ⊘"),
        vec![
            line(
                LOCKED + 1,
                vec![strong(
                    format!("{title} needs the rustdrive:admin scope."),
                    p.warning,
                )],
            ),
            para(
                LOCKED + 2,
                vec![span(
                    format!("This sign-in did not ask for it: {ADMIN_SIGN_IN_HINT}."),
                    p.text,
                )],
            ),
        ],
        p,
    )
    .class("locked")
}

fn login_page(state: &State, p: &Palette) -> Node {
    let card = Node::column(LOGIN_CARD, vec![login::view(&state.login)])
        .identified("login-card")
        .with_border_title(RichText {
            spans: vec![strong(" ◆ Sign in ", p.accent)],
            ..RichText::default()
        });
    Node::column(BODY, vec![card]).identified("login")
}

fn toasts(state: &State, p: &Palette) -> Vec<Layer> {
    let columns = state.size.columns;
    if columns < TOAST_WIDTH + 2 {
        return Vec::new();
    }
    let shown = state.toasts.visible().len();
    state
        .toasts
        .visible()
        .iter()
        .enumerate()
        .map(|(index, toast)| {
            let (mark, color, class) = match toast.level {
                Level::Info => ("✓ ", p.success, "toast-success"),
                Level::Warning => ("▲ ", p.warning, "toast-warning"),
                Level::Error => ("✖ ", p.danger, "toast-error"),
            };
            let key = TOASTS + toast.id % 50 * 2;
            let text = line(
                key + 1,
                vec![strong(mark, color), span(toast.text.clone(), p.text)],
            );
            Layer {
                x: i16::try_from(columns - TOAST_WIDTH - 1).unwrap_or(0),
                // Stacked up from above the notice line, the newest lowest.
                y: i16::try_from(state.size.rows).unwrap_or(0)
                    - 2
                    - 3 * i16::try_from(shown - index).unwrap_or(0),
                size: Size::new(TOAST_WIDTH, 3),
                node: Node::column(key, vec![text]).class("toast").class(class),
            }
        })
        .collect()
}

/// `?`: every key of the active screen, then the actions the caller is not offered and why.
fn help(state: &State, p: &Palette) -> Layer {
    let screen = state.active();
    let width = state.size.columns.saturating_sub(4).min(100);
    let height = state.size.rows.saturating_sub(2).min(34);
    let mut available = vec![line(
        HELP + 1,
        vec![strong(format!("On {}", screen.title()), p.accent)],
    )];
    let mut key = HELP + 2;
    let rows: Vec<_> = keys::offered(screen, &state.caps)
        .into_iter()
        .map(|binding| (binding.keys_label_on(screen), binding))
        .filter(|(keys, _)| !keys.is_empty())
        .collect();
    // The keys column fits its longest entry, so a label never runs into its keys.
    let column = rows
        .iter()
        .map(|(keys, _)| keys.chars().count() + 2)
        .max()
        .unwrap_or(0);
    for (keys, binding) in rows {
        available.push(line(
            key,
            vec![
                strong(format!("{keys:<column$}"), p.accent),
                span(binding.label, p.text),
            ],
        ));
        key += 1;
    }
    let mut missing = vec![line(
        HELP + 150,
        vec![strong("Not available to you", p.accent)],
    )];
    key = HELP + 151;
    for (binding, why) in unavailable(state) {
        missing.push(para(
            key,
            vec![
                span(format!("{} ", binding.label), p.muted),
                span(why, p.warning),
            ],
        ));
        key += 1;
    }
    if missing.len() == 1 {
        missing.push(line(key, vec![span("Nothing on this screen.", p.muted)]));
    }
    let columns = vec![
        Node::column(HELP + 100, available).class("help-column"),
        Node::column(HELP + 200, missing).class("help-column"),
    ];
    let node = Node::row(HELP, columns)
        .identified("help")
        .with_border_title(RichText {
            spans: vec![strong(" Keys · any key closes ", p.accent)],
            ..RichText::default()
        });
    Layer {
        x: i16::try_from((state.size.columns - width) / 2).unwrap_or(0),
        y: 1,
        size: Size::new(width, height),
        node,
    }
}

/// The bindings with a need the caller misses, with why: `(needs drive.admin.jobs)`, or the
/// admin sign-in hint when only the scope is missing (K8). A missing grant is listed only for
/// the active screen's own bindings, so a member's help names no admin action (K17); the
/// sign-in hint is listed for global ones too, since the caller already holds the grant.
pub fn unavailable(state: &State) -> Vec<(&'static Binding, String)> {
    let screen = state.active();
    keys::bindings()
        .filter_map(|binding| {
            let need = binding.need.filter(|_| binding.scope.applies(screen))?;
            let own = binding.scope != Scope::Global;
            match state.caps.offer(Some(need)) {
                Offer::Disabled => Some((binding, format!("({ADMIN_SIGN_IN_HINT})"))),
                Offer::Hidden if own => {
                    let missing = state.caps.missing(need);
                    let names: Vec<String> = missing.iter().map(ToString::to_string).collect();
                    Some((binding, format!("(needs {})", names.join(" and "))))
                }
                Offer::Shown | Offer::Hidden => None,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_section_fits_its_key_ranges() {
        for section in Section::ALL {
            assert!(
                section.tabs().len() <= MAX_TABS,
                "{section:?} has too many sub-tabs"
            );
        }
        assert!(SUBTAB_ENTRIES + MAX_TABS as u64 <= PAGE_SLIDE);
        assert!((MAX_TABS as u64) < SIDE_STRIDE);
        // The first page's keys start at 1 000 (`ScreenId::key_base`).
        assert!(SIDE_ENTRIES + SIDE_STRIDE * Section::ALL.len() as u64 <= 1_000);
    }

    #[test]
    fn a_click_on_the_last_admin_sub_tab_in_the_sidebar_opens_it() {
        let admin = Section::ALL.iter().position(|s| *s == Section::Admin);
        let tabs = Section::Admin.tabs();
        let key = SIDE_ENTRIES + admin.unwrap_or_default() as u64 * SIDE_STRIDE + tabs.len() as u64;
        let last = tabs.last().map(|tab| Action::Show(tab.screen));
        assert!(last.is_some());
        let state = State::at(Route::to(ScreenId::Home).expect("Home has a route"));
        assert_eq!(clicked(&state, key), last);
    }
}
