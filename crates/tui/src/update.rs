//! The root `update`: resolves keys, applies root actions (routing between sections, sub-tabs
//! and modals), shows failures, and hands everything else to the active screen's `update`
//! (decisions D-4c.1, D-4c.7 C6 and K1). Plain Rust: no I/O, no clock, no Termite.

use std::time::Duration;

use crate::caps::{Capabilities, Need, Offer};
use crate::cmd::Cmd;
use crate::keys::{self, Action, Key, Resolution};
use crate::msg::Msg;
use crate::nav::{Route, Section};
use crate::remote::{Caller, Direction, RemoteError, Transfer};
use crate::screens::{
    Delivery, ScreenId, activity, admin, audit, browser, home, login, operator, palette, preview,
    queue, search, share,
};
use crate::state::{Level, Notice, State};

/// Applies `msg` and returns the remote work it needs. [`Cmd::Action`]s and [`Cmd::Fail`]s that
/// screens return are applied here at once, so the result holds only commands for the runner.
pub fn update(state: &mut State, msg: Msg) -> Vec<Cmd> {
    let modal = state.modal;
    let mut out = Vec::new();
    for cmd in step(state, msg) {
        match cmd {
            Cmd::Action(action) => out.extend(update(state, Msg::Action(action))),
            Cmd::Fail { screen, error } => out.extend(update(state, Msg::Failed { screen, error })),
            other => out.push(other),
        }
    }
    admin_modal_closed(state, modal);
    out
}

/// The Admin section keeps its dialog beside the root's modal: when the modal it showed is
/// closed or replaced by something else, the dialog goes too.
fn admin_modal_closed(state: &mut State, before: Option<ScreenId>) {
    let is_admin = |modal: Option<ScreenId>| matches!(modal, Some(ScreenId::Admin(_)));
    if is_admin(before) && !is_admin(state.modal) {
        admin::closed(&mut state.admin);
    }
}

fn step(state: &mut State, msg: Msg) -> Vec<Cmd> {
    match msg {
        Msg::Key(key) => on_key(state, key),
        Msg::Tick(now) => on_tick(state, now),
        Msg::Focus(focused) => {
            state.focused = focused;
            Vec::new()
        }
        Msg::Resized { columns, rows } => {
            state.size = crate::state::Size { columns, rows };
            Vec::new()
        }
        Msg::Home(msg) => home::update(&mut state.home, msg),
        Msg::Action(action) => on_action(state, action),
        Msg::Failed { screen, error } => on_failure(state, screen, error),
        Msg::SignedIn(caller) => signed_in(state, &caller),
        Msg::Login(msg) => login::update(&mut state.login, msg),
        Msg::Browser(msg) => browser::update(&mut state.browser, msg),
        Msg::Queue(msg) => on_queue(state, msg),
        Msg::Activity(msg) => on_activity(state, msg),
        // A thumbnail asked for again after its preview closed: the chain ends here.
        Msg::Preview(preview::Msg::Thumbnail { .. }) if state.modal != Some(ScreenId::Preview) => {
            Vec::new()
        }
        Msg::Preview(msg) => preview::update(&mut state.preview, msg),
        Msg::Share(msg) => share::update(&mut state.share, msg),
        Msg::Search(msg) => search::update(&mut state.search, msg),
        Msg::Palette(msg) => palette::update(&mut state.palette, msg),
        Msg::Audit(msg) => audit::update(&mut state.audit, msg),
        Msg::Admin(msg) => admin::update(&mut state.admin, msg),
        Msg::Operator(msg) => on_operator(state, msg),
    }
}

/// The clock moved: toasts expire, and the visible screens start the refreshes that are due.
/// An idle console asks for nothing here.
fn on_tick(state: &mut State, now: Duration) -> Vec<Cmd> {
    state.now = now;
    state.toasts.expire(now);
    if !state.signed_in() {
        return Vec::new();
    }
    let context = home::Context {
        visible: state.visible(ScreenId::Home),
        caps: &state.caps,
        queue: &state.queue,
    };
    let mut cmds = home::tick(&mut state.home, now, context);
    if state.relist_at.is_some_and(|at| now >= at) {
        state.relist_at = None;
        cmds.extend(browser::relist(&mut state.browser));
    }
    if state.modal == Some(ScreenId::Preview) {
        cmds.extend(preview::tick(&mut state.preview, now));
    }
    let page = state.page();
    let admin_page = match page {
        ScreenId::Admin(screen) if state.visible(page) => Some(screen),
        _ => None,
    };
    cmds.extend(admin::tick(&mut state.admin, admin_page, now));
    let operator_page = match page {
        ScreenId::Operator(screen) if state.visible(page) => Some(screen),
        _ => None,
    };
    cmds.extend(operator::tick(&mut state.operator, operator_page, now));
    cmds
}

/// Hands `msg` to the operator screens. A 404 from an operator list means the server's
/// operator API is off (K18): the Operator section hides, as if `GET /v1/me` had not listed the
/// permission, and says why once; it stays hidden until the session ends. Hiding is the closed
/// side: nothing is offered that was not.
fn on_operator(state: &mut State, msg: operator::Msg) -> Vec<Cmd> {
    let cmds = operator::update(&mut state.operator, msg);
    if state.operator.take_switched_off() {
        state.operator.restrict(&mut state.caps);
        if state.route.section == Section::Operator {
            state.modal = None;
            state.route = Route::new(Section::Home);
        }
        state.notice = Some(Notice {
            level: Level::Info,
            text: "Operator: the server's operator API is off.".to_owned(),
        });
    }
    cmds
}

/// Feed batches also count in Home's activity sparkline.
fn on_activity(state: &mut State, msg: activity::Msg) -> Vec<Cmd> {
    if let activity::Msg::Reply {
        generation,
        result: Ok(batch),
    } = &msg
        && state.activity.polling == Some(*generation)
    {
        state.home.record_events(batch.events.len());
        if let Some(warning) = &batch.warning {
            state.toasts.push(Level::Warning, warning, state.now);
        }
        if !batch.events.is_empty() || batch.missed {
            state.relist_at.get_or_insert(state.now + RELIST_DEBOUNCE);
        }
    }
    activity::update(&mut state.activity, msg)
}

/// How long the feed's changes gather before the open folder is listed again.
pub const RELIST_DEBOUNCE: Duration = Duration::from_millis(500);

/// Shows `text` as a toast: success and info messages, which need no reply.
fn toast(state: &mut State, text: impl Into<String>) {
    state.toasts.push(Level::Info, text, state.now);
}

fn on_key(state: &mut State, key: Key) -> Vec<Cmd> {
    state.notice = None;
    if state.help && key != Key::Ctrl('c') && key != Key::Char('?') {
        // Any key closes the help overlay and does nothing else.
        state.help = false;
        return Vec::new();
    }
    let pending = std::mem::take(&mut state.pending);
    match keys::resolve(state.active(), &state.caps, &pending, key) {
        Resolution::Action(action) => on_action(state, action),
        Resolution::Pending => {
            state.pending = pending;
            state.pending.push(key);
            Vec::new()
        }
        Resolution::Unbound => Vec::new(),
    }
}

fn on_action(state: &mut State, action: Action) -> Vec<Cmd> {
    match action {
        Action::Quit => state.quit = true,
        Action::Back => back(state),
        Action::Help => state.help = !state.help,
        Action::ToggleSidebar => state.sidebar = !state.sidebar,
        Action::CycleTheme => return cycle_theme(state),
        Action::RefreshNow => return refresh_now(state),
        Action::Open if state.active() == ScreenId::Home => return open_alert(state),
        Action::Section(section) => return show_section(state, section),
        Action::NextTab => return step_tab(state, true),
        Action::PreviousTab => return step_tab(state, false),
        Action::Show(screen) => return show_screen(state, screen),
        Action::Search => open_modal(state, ScreenId::Search),
        Action::Palette => {
            open_modal(state, ScreenId::Palette);
            return shown(state, ScreenId::Palette);
        }
        Action::AuditVerify if state.holds(Need::Permission(keys::AUDIT_PERMISSION)) => {
            open_modal(state, ScreenId::Audit);
            return shown(state, ScreenId::Audit);
        }
        Action::AuditVerify => {}
        Action::Preview => return open_on_selection(state, ScreenId::Preview),
        Action::Share => return open_on_selection(state, ScreenId::Share),
        Action::Copy if state.signed_in() => return copy(state),
        Action::Refresh if state.active() == ScreenId::Browser => return refresh(state),
        other => return deliver(state, state.active(), Delivery::Action(other)),
    }
    Vec::new()
}

/// `Ctrl+t`: the next theme, saved for the next start.
fn cycle_theme(state: &mut State) -> Vec<Cmd> {
    let theme = state.display.theme.next();
    state.display.theme = theme;
    toast(state, format!("Theme: {theme}."));
    vec![Cmd::SaveTheme(theme)]
}

/// `Ctrl+r`: refresh the page now, also a screen whose polling a denial stopped, and read the
/// caller's grants again (K8). At most once a second.
fn refresh_now(state: &mut State) -> Vec<Cmd> {
    let too_soon = state
        .last_refresh
        .is_some_and(|last| state.now.saturating_sub(last) < crate::refresh::MANUAL_GAP);
    if !state.signed_in() || too_soon {
        return Vec::new();
    }
    state.last_refresh = Some(state.now);
    let mut cmds = vec![Cmd::Login(login::Cmd::Identify)];
    match state.active() {
        ScreenId::Home => {
            home::retry(&mut state.home);
            // The tiles load at once, not at the next tick.
            cmds.extend(on_tick(state, state.now));
        }
        ScreenId::Browser => cmds.extend(deliver(
            state,
            ScreenId::Browser,
            Delivery::Action(Action::Refresh),
        )),
        screen => cmds.extend(deliver(state, screen, Delivery::Action(Action::RefreshNow))),
    }
    cmds
}

/// `Enter` on Home: open the selected alert's screen.
fn open_alert(state: &mut State) -> Vec<Cmd> {
    let alerts = home::alerts(state);
    let index = state.home.cursor.min(alerts.len().saturating_sub(1));
    let Some(alert) = alerts.get(index) else {
        return Vec::new();
    };
    let mut cmds = on_action(state, alert.opens);
    if let Some(then) = alert.then
        && state.active() != ScreenId::Home
    {
        cmds.extend(deliver(state, state.active(), Delivery::Action(then)));
    }
    cmds
}

/// `GET /v1/me` answered: keep the caller's capabilities (C8, K8). On the login page that is
/// the end of a sign-in, so the start route opens and the drive and the saved queue load; a
/// late answer for a session that has since ended changes nothing.
fn signed_in(state: &mut State, caller: &Caller) -> Vec<Cmd> {
    if !state.signed_in() && !state.login.identifying() {
        return Vec::new();
    }
    state.caps = Capabilities::of(caller);
    state.operator.restrict(&mut state.caps);
    if state.signed_in() {
        // `rustdrive tui --admin` with a stored session: sign in again only when its token
        // lacks the admin scope, and ask once (K22).
        let wants_admin = std::mem::take(&mut state.login.admin);
        if wants_admin && !caller.scopes.contains(crate::caps::ADMIN_SCOPE) {
            state.login.admin = true;
            sign_out(state);
            return login::update(&mut state.login, login::Msg::Start);
        }
        // Admin → Retention loads a half the caller was just given.
        let retention = ScreenId::Admin(admin::Screen::Retention);
        if admin::permit(&mut state.admin, &state.caps) && state.page() == retention {
            return shown(state, retention);
        }
        return Vec::new();
    }
    state.signing_in = false;
    state.route = state.start;
    state.login = login::State::default();
    let mut cmds = browser::update(&mut state.browser, browser::Msg::Start);
    cmds.extend(queue::update(&mut state.queue, queue::Msg::Start));
    cmds.extend(shown(state, state.page()));
    cmds.extend(on_tick(state, state.now));
    cmds
}

/// The browser's refresh key also asks `GET /v1/me` again, so permissions a failed first
/// lookup left out (or that changed since) arrive without a restart.
fn refresh(state: &mut State) -> Vec<Cmd> {
    let mut cmds = deliver(state, ScreenId::Browser, Delivery::Action(Action::Refresh));
    cmds.push(Cmd::Login(login::Cmd::Identify));
    cmds
}

/// The browser's copy key: queue the marked files (else the selected one) for the other pane,
/// or say why not.
fn copy(state: &mut State) -> Vec<Cmd> {
    let transfers = match state.browser.copy_request() {
        Ok(transfers) => transfers,
        Err(reason) => {
            toast(state, reason);
            return Vec::new();
        }
    };
    state.browser.clear_marks();
    let text = queued_text(&transfers);
    let mut cmds = Vec::new();
    for transfer in transfers {
        cmds.extend(on_queue(state, queue::Msg::Add(transfer)));
    }
    toast(state, text);
    cmds
}

/// `Queued the upload of a.txt.` or `Queued 3 uploads.`
fn queued_text(transfers: &[Transfer]) -> String {
    let verb = match transfers.first().map(|t| t.direction) {
        Some(Direction::Download) => "download",
        _ => "upload",
    };
    match transfers {
        [one] => format!("Queued the {verb} of {}.", one.name),
        many => format!("Queued {} {verb}s.", many.len()),
    }
}

/// Hands `msg` to the queue, then lets the browser refresh the pane a finished transfer
/// landed in. The saved queue is dropped when it answers after the session ended.
fn on_queue(state: &mut State, msg: queue::Msg) -> Vec<Cmd> {
    if matches!(msg, queue::Msg::Loaded(_)) && !state.signed_in() {
        return Vec::new();
    }
    let mut cmds = queue::update(&mut state.queue, msg);
    if let Some(transfer) = state.queue.landed.take() {
        cmds.extend(browser::update(
            &mut state.browser,
            browser::Msg::Landed(transfer),
        ));
    }
    cmds
}

/// Esc: close the help overlay or the modal, else return to Home.
fn back(state: &mut State) {
    if std::mem::take(&mut state.help) {
        return;
    }
    if state.modal.take().is_none() && state.signed_in() {
        state.route = Route::new(Section::Home);
    }
}

/// A number key: the section's first sub-tab the caller can use, or a notice saying there is
/// none.
fn show_section(state: &mut State, section: Section) -> Vec<Cmd> {
    if !state.signed_in() {
        return Vec::new();
    }
    let Some(route) = Route::enter(section, &state.caps) else {
        let server = (section == Section::Operator)
            .then(|| state.operator.closed_reason())
            .flatten();
        let reason = server.unwrap_or_else(|| section.closed_reason());
        state.notice = Some(Notice {
            level: Level::Info,
            text: format!("{}: {reason}.", section.title()),
        });
        return Vec::new();
    };
    go(state, route)
}

/// `]` or `[`: the next or previous sub-tab of the section shown.
fn step_tab(state: &mut State, forward: bool) -> Vec<Cmd> {
    if !state.signed_in() {
        return Vec::new();
    }
    let route = state.route.step(forward, &state.caps);
    go(state, route)
}

/// A palette entry naming a sub-tab, such as `:transfers`, or a section's modal its screen
/// opens (an admin dialog, an operator detail).
fn show_screen(state: &mut State, screen: ScreenId) -> Vec<Cmd> {
    if matches!(screen, ScreenId::Admin(_)) && screen.is_modal() {
        open_modal(state, screen);
        return Vec::new();
    }
    if matches!(screen, ScreenId::Operator(s) if s.is_modal()) {
        open_modal(state, screen);
        return shown(state, screen);
    }
    let usable =
        Route::to(screen).filter(|route| route.section.usable(&state.caps).contains(&route.tab));
    match usable {
        Some(route) if state.signed_in() => go(state, route),
        _ => Vec::new(),
    }
}

/// Shows `route`, closing any modal, and tells its screen it is shown.
fn go(state: &mut State, route: Route) -> Vec<Cmd> {
    state.modal = None;
    state.route = route;
    shown(state, state.page())
}

fn open_modal(state: &mut State, modal: ScreenId) {
    if state.signed_in() {
        state.modal = Some(modal);
    }
}

/// Tells a screen that needs it that it is now shown: the palette gets the caller's
/// capabilities, the audit modal starts verifying, the activity feed starts polling (once),
/// and admin and operator screens start loading.
fn shown(state: &mut State, screen: ScreenId) -> Vec<Cmd> {
    // A page shown locked (only the admin scope is missing) loads nothing.
    if state.active() != screen || state.page_offer() != Offer::Shown {
        return Vec::new();
    }
    match screen {
        ScreenId::Palette => {
            let caps = state.caps.clone();
            palette::update(&mut state.palette, palette::Msg::Open { caps })
        }
        ScreenId::Audit => audit::update(&mut state.audit, audit::Msg::Open),
        // Home counts the feed's events from the first time it shows.
        ScreenId::Home | ScreenId::Activity => {
            activity::update(&mut state.activity, activity::Msg::Start)
        }
        ScreenId::Admin(screen) => {
            admin::permit(&mut state.admin, &state.caps);
            admin::shown(&mut state.admin, screen)
        }
        ScreenId::Operator(screen) => operator::shown(&mut state.operator, screen),
        _ => Vec::new(),
    }
}

/// Opens the preview or share modal on the node selected in the browser.
fn open_on_selection(state: &mut State, modal: ScreenId) -> Vec<Cmd> {
    let Some(target) = state.browser.target() else {
        return Vec::new();
    };
    if !state.signed_in() {
        return Vec::new();
    }
    state.modal = Some(modal);
    if modal == ScreenId::Share {
        return share::update(&mut state.share, share::Msg::Open(target));
    }
    state.preview.images = state.display.images;
    preview::update(&mut state.preview, preview::Msg::Open(target))
}

/// Shows a failed command, then lets its screen react (stop a spinner, keep a form open).
///
/// `Unavailable` is a warning to retry, never a denial: nothing is hidden or refused because the
/// server could not decide.
fn on_failure(state: &mut State, screen: ScreenId, error: RemoteError) -> Vec<Cmd> {
    let (level, text) = match &error {
        RemoteError::Unauthenticated => {
            sign_out(state);
            state.notice = Some(Notice {
                level: Level::Warning,
                text: "Your session has ended; sign in again.".to_owned(),
            });
            return Vec::new();
        }
        RemoteError::Unavailable { .. }
        | RemoteError::RateLimited { .. }
        | RemoteError::Unreachable { .. } => {
            (Level::Warning, format!("{}: {error}", screen.title()))
        }
        _ => (Level::Error, format!("{}: {error}", screen.title())),
    };
    state.notice = Some(Notice { level, text });
    // A denial of something the caller seemed to hold: read the grants again (K8).
    let reread = matches!(error, RemoteError::Forbidden { .. })
        && matches!(screen, ScreenId::Admin(_) | ScreenId::Operator(_));
    let mut cmds = deliver(state, screen, Delivery::Failed(error));
    if reread {
        cmds.push(Cmd::Login(login::Cmd::Identify));
    }
    cmds
}

/// Drops everything of the ended session (capabilities, listings, open forms) so the next
/// sign-in, perhaps as someone else, starts clean, and no reply still in flight lands in it:
/// every screen that matches replies to requests keeps its counter moving.
fn sign_out(state: &mut State) {
    let mut fresh = State::signing_in(state.start);
    fresh.now = state.now;
    fresh.focused = state.focused;
    fresh.size = state.size;
    fresh.sidebar = state.sidebar;
    fresh.display = state.display;
    fresh.login.admin = state.login.admin;
    let mut old = std::mem::replace(state, fresh);
    old.browser.forget();
    old.queue.forget();
    old.preview.forget();
    old.share.forget();
    old.activity.forget();
    old.search.forget();
    old.audit.forget();
    old.admin.forget();
    old.operator.forget();
    old.home.forget();
    state.home = old.home;
    state.browser = old.browser;
    state.queue = old.queue;
    state.preview = old.preview;
    state.share = old.share;
    state.activity = old.activity;
    state.search = old.search;
    state.audit = old.audit;
    state.admin = old.admin;
    state.operator = old.operator;
}

/// Hands an action or a failure to one screen.
fn deliver(state: &mut State, screen: ScreenId, delivery: Delivery) -> Vec<Cmd> {
    macro_rules! to {
        ($module:ident, $field:ident) => {
            $module::update(
                &mut state.$field,
                match delivery {
                    Delivery::Action(action) => $module::Msg::Action(action),
                    Delivery::Failed(error) => $module::Msg::Failed(error),
                },
            )
        };
    }
    match screen {
        ScreenId::Home => {
            let cmds = to!(home, home);
            let alerts = home::alerts(state).len();
            state.home.cursor = state.home.cursor.min(alerts.saturating_sub(1));
            cmds
        }
        ScreenId::Login => to!(login, login),
        ScreenId::Browser => to!(browser, browser),
        ScreenId::Queue => to!(queue, queue),
        ScreenId::Activity => to!(activity, activity),
        ScreenId::Preview => to!(preview, preview),
        ScreenId::Share => to!(share, share),
        ScreenId::Search => to!(search, search),
        ScreenId::Palette => to!(palette, palette),
        ScreenId::Audit => to!(audit, audit),
        ScreenId::Admin(screen) => admin::deliver(&mut state.admin, screen, delivery),
        ScreenId::Operator(screen) => operator::deliver(&mut state.operator, screen, delivery),
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use time::OffsetDateTime;
    use uuid::Uuid;

    use super::*;
    use crate::remote::{EntryKind, RemoteEntry, RemoteFolder};

    fn press(state: &mut State, keys: &str) -> Vec<Cmd> {
        keys.chars()
            .flat_map(|c| update(state, Msg::Key(Key::Char(c))))
            .collect()
    }

    fn with_listing() -> State {
        let mut state = State::at(files());
        let entry = |n: u128, name: &str, kind| RemoteEntry {
            id: Uuid::from_u128(n),
            name: name.into(),
            kind,
            size: 10,
            modified: OffsetDateTime::UNIX_EPOCH,
            version: None,
            shared: false,
        };
        update(
            &mut state,
            Msg::Browser(browser::Msg::Reply {
                request: 0,
                reply: browser::Reply::Listed {
                    folder: RemoteFolder {
                        id: Uuid::from_u128(1),
                        name: "My Drive".into(),
                        parent: None,
                    },
                    trail: Vec::new(),
                    entries: vec![
                        entry(2, "docs", EntryKind::Folder),
                        entry(3, "a.md", EntryKind::File),
                        entry(4, "b.md", EntryKind::File),
                    ],
                },
            }),
        );
        state
    }

    fn files() -> Route {
        Route::new(Section::Files)
    }

    fn last_toast(state: &State) -> Option<String> {
        state.toasts.visible().last().map(|t| t.text.clone())
    }

    fn relisted(cmds: &[Cmd]) -> bool {
        cmds.iter()
            .any(|c| matches!(c, Cmd::Browser(browser::Cmd::List { .. })))
    }

    #[test]
    fn feed_changes_relist_the_open_folder_once_after_the_debounce() {
        let mut state = with_listing();
        state.activity.polling = Some(state.activity.generation);
        let event = crate::remote::FeedEvent {
            kind: "file.created".into(),
            at: OffsetDateTime::UNIX_EPOCH,
            actor: None,
            file_id: None,
            name: Some("new.txt".into()),
            upload: None,
        };
        let batch = |warning: Option<&str>| {
            Msg::Activity(activity::Msg::Reply {
                generation: state.activity.generation,
                result: Ok(crate::remote::ActivityBatch {
                    events: vec![event.clone()],
                    warning: warning.map(str::to_owned),
                    ..Default::default()
                }),
            })
        };
        let (first, second) = (batch(Some("Live updates are unavailable")), batch(None));
        update(&mut state, first);
        assert_eq!(
            last_toast(&state).as_deref(),
            Some("Live updates are unavailable")
        );
        update(&mut state, Msg::Tick(Duration::from_millis(300)));
        update(&mut state, second);
        assert!(!relisted(&update(
            &mut state,
            Msg::Tick(Duration::from_millis(450))
        )));
        assert!(relisted(&update(&mut state, Msg::Tick(RELIST_DEBOUNCE))));
        assert!(
            !relisted(&update(&mut state, Msg::Tick(Duration::from_secs(2)))),
            "once"
        );
    }

    #[test]
    fn number_keys_switch_sections_and_esc_returns_home() {
        let mut state = with_listing();
        let cmds = press(&mut state, "3");
        assert_eq!(state.page(), ScreenId::Activity);
        assert!(
            cmds.iter().any(|c| matches!(c, Cmd::Activity(_))),
            "the feed starts when shown: {cmds:?}"
        );
        press(&mut state, "2");
        assert_eq!(state.page(), ScreenId::Browser);
        let cmds = press(&mut state, "1");
        assert_eq!(state.page(), ScreenId::Home);
        assert!(
            !cmds.iter().any(|c| matches!(c, Cmd::Activity(_))),
            "one feed: {cmds:?}"
        );
        update(&mut state, Msg::Key(Key::Esc));
        assert_eq!(state.page(), ScreenId::Home);
        update(&mut state, Msg::Key(Key::Esc));
        assert_eq!(state.page(), ScreenId::Home);
    }

    #[test]
    fn brackets_step_through_the_sections_sub_tabs() {
        let mut state = with_listing();
        press(&mut state, "]");
        assert_eq!(state.page(), ScreenId::Queue);
        press(&mut state, "]");
        assert_eq!(state.page(), ScreenId::Browser, "wraps around");
        press(&mut state, "[");
        assert_eq!(state.page(), ScreenId::Queue);
        // A section key opens the section's first sub-tab.
        press(&mut state, "2");
        assert_eq!(state.page(), ScreenId::Browser);
        press(&mut state, "1]");
        assert_eq!(state.page(), ScreenId::Home, "Home has one sub-tab");
    }

    #[test]
    fn a_sub_tab_opens_from_the_palette_and_closes_the_modal() {
        let mut state = with_listing();
        press(&mut state, ":");
        update(&mut state, Msg::Action(Action::Show(ScreenId::Queue)));
        assert_eq!((state.page(), state.modal), (ScreenId::Queue, None));
        // A screen no sub-tab shows is not a route.
        update(&mut state, Msg::Action(Action::Show(ScreenId::Preview)));
        assert_eq!((state.page(), state.modal), (ScreenId::Queue, None));
    }

    #[test]
    fn a_section_the_caller_cannot_use_stays_closed_and_says_so() {
        let mut state = with_listing();
        for (key, section) in [("4", Section::Admin), ("5", Section::Operator)] {
            let cmds = press(&mut state, key);
            assert_eq!(cmds, [] as [Cmd; 0]);
            assert_eq!(state.page(), ScreenId::Browser);
            let notice = state.notice.clone().expect("a notice");
            assert_eq!(notice.level, Level::Info);
            let title = section.title();
            assert_eq!(
                notice.text,
                format!("{title}: {}.", section.closed_reason())
            );
            // A section with screens says the account lacks the rights; one without any (in a
            // build where none exist yet) never blames the account.
            let blames_account = section.closed_reason().starts_with("this account has no");
            assert_eq!(blames_account, !section.tabs().is_empty());
        }
    }

    #[test]
    fn a_sign_in_lands_on_the_start_route() {
        let mut state = State::signing_in(Route::new(Section::Home));
        update(&mut state, Msg::Login(login::Msg::Start));
        update(
            &mut state,
            Msg::Login(login::Msg::Reply {
                attempt: 1,
                reply: login::Reply::Approved,
            }),
        );
        let cmds = update(&mut state, Msg::SignedIn(caller(&[])));
        assert_eq!(state.page(), ScreenId::Home);
        // The drive loads anyway, so Files is ready when shown.
        assert!(cmds.contains(&Cmd::Browser(browser::Cmd::LoadRoot { request: 1 })));
    }

    #[test]
    fn modals_take_input_and_esc_closes_them_over_the_same_page() {
        let mut state = with_listing();
        press(&mut state, "/");
        assert_eq!(state.active(), ScreenId::Search);
        // `q` and `2` are text in the search prompt, not quit or a page switch.
        press(&mut state, "q2");
        assert!(!state.quit);
        assert_eq!(
            (state.page(), state.modal),
            (ScreenId::Browser, Some(ScreenId::Search))
        );
        update(&mut state, Msg::Key(Key::Esc));
        assert_eq!((state.page(), state.modal), (ScreenId::Browser, None));
        press(&mut state, ":");
        assert_eq!(state.modal, Some(ScreenId::Palette));
        press(&mut state, "2");
        assert_eq!(state.page(), ScreenId::Browser, "typed into the palette");
    }

    #[test]
    fn vim_keys_reach_the_browser_and_gg_needs_both_keys() {
        let mut state = with_listing();
        press(&mut state, "jj");
        assert_eq!(state.browser.cursor, 2);
        press(&mut state, "g");
        assert_eq!((state.browser.cursor, state.pending.len()), (2, 1));
        press(&mut state, "g");
        assert_eq!((state.browser.cursor, state.pending.len()), (0, 0));
        let cmds = press(&mut state, "l");
        assert!(matches!(
            cmds.as_slice(),
            [Cmd::Browser(browser::Cmd::List { folder, .. })] if folder.name == "docs"
        ));
    }

    #[test]
    fn preview_and_share_open_on_the_selected_node() {
        let mut state = with_listing();
        press(&mut state, "jp");
        assert_eq!(state.modal, Some(ScreenId::Preview));
        assert_eq!(
            state.preview.target.as_ref().map(|t| t.name.as_str()),
            Some("a.md")
        );
        update(&mut state, Msg::Key(Key::Esc));
        // A palette entry reaches the root as an action, as if its key had been pressed.
        press(&mut state, ":");
        update(&mut state, Msg::Action(Action::Share));
        assert_eq!(state.modal, Some(ScreenId::Share));
        assert_eq!(
            state.share.target.as_ref().map(|t| t.name.as_str()),
            Some("a.md")
        );
    }

    #[test]
    fn a_thumbnail_is_asked_for_again_only_while_its_preview_is_open() {
        use std::time::Duration;

        use crate::remote::{EntryKind, FileDetails};
        let mut state = with_listing();
        press(&mut state, "jp");
        let request = state.preview.request;
        let pending = || preview::Body::ThumbnailPending {
            retries: 1,
            retry_after: Duration::from_secs(1),
        };
        let loaded = preview::Reply::Loaded(Box::new(preview::Preview {
            details: FileDetails {
                id: uuid::Uuid::nil(),
                name: "a.gif".into(),
                kind: EntryKind::File,
                mime_type: Some("image/gif".into()),
                size: 6,
                metadata: Vec::new(),
                has_thumbnail: true,
            },
            body: preview::Body::Binary,
            annotations: Ok(Vec::new()),
        }));
        update(
            &mut state,
            Msg::Preview(preview::Msg::Reply {
                request,
                reply: loaded,
            }),
        );
        let again = || {
            Msg::Preview(preview::Msg::Thumbnail {
                request,
                body: pending(),
            })
        };
        assert!(matches!(
            update(&mut state, again()).as_slice(),
            [Cmd::Preview(preview::Cmd::Thumbnail { .. })]
        ));
        update(&mut state, Msg::Key(Key::Esc));
        assert_eq!(state.modal, None);
        assert_eq!(update(&mut state, again()), []);
    }

    #[test]
    fn nothing_opens_without_a_selection() {
        let mut state = State::at(files());
        press(&mut state, "ps");
        assert_eq!(state.modal, None);
    }

    #[test]
    fn audit_verify_needs_the_permission() {
        let mut state = with_listing();
        update(&mut state, Msg::Action(Action::AuditVerify));
        assert_eq!(state.modal, None);
        state.caps.permissions.insert(keys::AUDIT_PERMISSION.into());
        update(&mut state, Msg::Action(Action::AuditVerify));
        assert_eq!(state.modal, Some(ScreenId::Audit));
    }

    #[test]
    fn the_login_page_only_lets_you_quit() {
        let mut state = State::signing_in(files());
        press(&mut state, "23/:");
        update(&mut state, Msg::Action(Action::AuditVerify));
        assert_eq!((state.page(), state.modal), (ScreenId::Login, None));
        update(&mut state, Msg::Key(Key::Esc));
        assert_eq!(state.page(), ScreenId::Login);
        press(&mut state, "q");
        assert!(state.quit);
    }

    #[test]
    fn ctrl_c_quits_from_a_modal_too() {
        let mut state = with_listing();
        press(&mut state, "/");
        update(&mut state, Msg::Key(Key::Ctrl('c')));
        assert!(state.quit);
    }

    #[test]
    fn an_unavailable_service_is_a_warning_that_keeps_the_screen() {
        let mut state = with_listing();
        press(&mut state, "r");
        assert!(state.browser.loading);
        update(
            &mut state,
            Msg::Failed {
                screen: ScreenId::Browser,
                error: RemoteError::Unavailable {
                    retry_after: Some(Duration::from_secs(5)),
                },
            },
        );
        let notice = state.notice.clone().expect("a notice");
        assert_eq!(notice.level, Level::Warning);
        assert_eq!(notice.text, "Browser: service unavailable; try again in 5s");
        assert!(!state.browser.loading);
        assert_eq!(state.browser.entries.len(), 3, "nothing is hidden");
        assert_eq!(state.page(), ScreenId::Browser);
    }

    #[test]
    fn a_denial_is_an_error_and_the_next_key_clears_it() {
        let mut state = with_listing();
        update(
            &mut state,
            Msg::Failed {
                screen: ScreenId::Browser,
                error: RemoteError::Forbidden {
                    message: "you cannot write here".into(),
                },
            },
        );
        let notice = state.notice.clone().expect("a notice");
        assert_eq!(notice.level, Level::Error);
        assert_eq!(
            notice.text,
            "Browser: permission denied: you cannot write here"
        );
        press(&mut state, "j");
        assert_eq!(state.notice, None);
    }

    #[test]
    fn an_ended_session_returns_to_the_login_page() {
        let mut state = with_listing();
        press(&mut state, "/");
        update(
            &mut state,
            Msg::Failed {
                screen: ScreenId::Search,
                error: RemoteError::Unauthenticated,
            },
        );
        assert_eq!((state.page(), state.modal), (ScreenId::Login, None));
        assert_eq!(state.notice.map(|n| n.level), Some(Level::Warning));
    }

    #[test]
    fn an_ended_session_forgets_the_previous_user() {
        let mut state = with_listing();
        state.caps.permissions.insert(keys::AUDIT_PERMISSION.into());
        let cmds = press(&mut state, "l");
        press(&mut state, "jp");
        assert_eq!(state.modal, Some(ScreenId::Preview));
        let request = state.browser.request;
        let preview = state.preview.request;
        update(
            &mut state,
            Msg::Failed {
                screen: ScreenId::Browser,
                error: RemoteError::Unauthenticated,
            },
        );
        let notice = state.notice.take();
        let mut fresh = State::signing_in(files());
        fresh.browser.request = request + 1;
        fresh.browser.local.request = 1;
        fresh.preview.request = preview + 1;
        fresh.share.request = 1;
        fresh.search.request = 1;
        fresh.audit.request = 1;
        fresh.home.generation = 1;
        // The admin screens move their request counters on, as the browser does.
        fresh.admin.forget();
        assert_eq!(state, fresh, "nothing of the old session is kept");
        assert!(notice.is_some());
        // The listing asked for before the session ended is stale for the next one.
        let [
            Cmd::Browser(browser::Cmd::List {
                request,
                folder,
                trail,
            }),
        ] = cmds.as_slice()
        else {
            panic!("expected a listing, got {cmds:?}");
        };
        update(
            &mut state,
            Msg::Browser(browser::Msg::Reply {
                request: *request,
                reply: browser::Reply::Listed {
                    folder: folder.clone(),
                    trail: trail.clone(),
                    entries: Vec::new(),
                },
            }),
        );
        assert_eq!(state.browser.folder, None);
    }

    /// Signs in again after `state`'s session ended: the browser on a fresh listing.
    fn signed_in_again(state: &mut State) {
        state.signing_in = false;
        let request = state.browser.request;
        let listed = with_listing().browser;
        state.browser = browser::State { request, ..listed };
    }

    /// Opens search, types `query`, presses Enter and returns the request sent.
    fn search_for(state: &mut State, query: &str) -> u64 {
        press(state, "/");
        press(state, query);
        let cmds = update(state, Msg::Key(Key::Enter));
        let [Cmd::Search(search::Cmd::Search { request, .. })] = cmds.as_slice() else {
            panic!("expected a search, got {cmds:?}");
        };
        *request
    }

    fn search_reply(request: u64, name: &str) -> Msg {
        Msg::Search(search::Msg::Reply {
            request,
            query: "q".into(),
            result: Ok(crate::remote::SearchPage {
                hits: vec![crate::remote::SearchHit {
                    id: Uuid::from_u128(9),
                    name: name.into(),
                    kind: EntryKind::File,
                    size: 1,
                    modified: OffsetDateTime::UNIX_EPOCH,
                }],
                more: false,
            }),
        })
    }

    #[test]
    fn a_search_of_the_ended_session_never_lands_in_the_next_one() {
        let mut state = with_listing();
        let old = search_for(&mut state, "x");
        let ended = Msg::Failed {
            screen: ScreenId::Browser,
            error: RemoteError::Unauthenticated,
        };
        update(&mut state, ended);
        signed_in_again(&mut state);
        let new = search_for(&mut state, "y");
        assert_ne!(old, new);
        // The old user's reply, as results or as an ended session, changes nothing.
        update(&mut state, search_reply(old, "old-user.pdf"));
        assert!(state.search.results.hits.is_empty() && state.search.loading);
        let signed_out = update(
            &mut state,
            Msg::Search(search::Msg::Reply {
                request: old,
                query: "x".into(),
                result: Err(RemoteError::Unauthenticated),
            }),
        );
        assert_eq!(signed_out, [] as [Cmd; 0]);
        assert_eq!(state.page(), ScreenId::Browser, "still signed in");
        update(&mut state, search_reply(new, "mine.pdf"));
        assert_eq!(state.search.results.hits[0].name, "mine.pdf");
    }

    #[test]
    fn an_audit_run_of_the_ended_session_never_lands_in_the_next_one() {
        let mut state = with_listing();
        state.caps.permissions.insert(keys::AUDIT_PERMISSION.into());
        update(&mut state, Msg::Action(Action::AuditVerify));
        let old = state.audit.request;
        let ended = Msg::Failed {
            screen: ScreenId::Audit,
            error: RemoteError::Unauthenticated,
        };
        update(&mut state, ended);
        signed_in_again(&mut state);
        state.caps.permissions.insert(keys::AUDIT_PERMISSION.into());
        update(&mut state, Msg::Action(Action::AuditVerify));
        assert_ne!(state.audit.request, old);
        let report = crate::remote::AuditReport {
            ok: false,
            first_failed_seq: Some(1),
            ..crate::remote::AuditReport::default()
        };
        update(
            &mut state,
            Msg::Audit(audit::Msg::Reply {
                request: old,
                result: Ok(report),
            }),
        );
        assert!(state.audit.running && state.audit.report.is_none());
    }

    #[test]
    fn starting_the_browser_asks_for_the_drive_root() {
        let mut state = State::at(files());
        let cmds = update(&mut state, Msg::Browser(browser::Msg::Start));
        assert_eq!(cmds[0], Cmd::Browser(browser::Cmd::LoadRoot { request: 1 }));
        assert!(state.browser.loading);
    }

    fn caller(permissions: &[&str]) -> Caller {
        Caller {
            subject: "u".into(),
            permissions: permissions.iter().map(|p| (*p).to_owned()).collect(),
            ..Caller::default()
        }
    }

    #[test]
    fn an_approved_sign_in_opens_the_browser_and_loads_the_queue() {
        let mut state = State::signing_in(files());
        update(&mut state, Msg::Login(login::Msg::Start));
        update(
            &mut state,
            Msg::Login(login::Msg::Reply {
                attempt: 1,
                reply: login::Reply::Approved,
            }),
        );
        let cmds = update(&mut state, Msg::SignedIn(caller(&[keys::AUDIT_PERMISSION])));
        assert_eq!(state.page(), ScreenId::Browser);
        assert!(state.holds(Need::Permission(keys::AUDIT_PERMISSION)));
        assert_eq!(state.login, login::State::default());
        assert!(cmds.contains(&Cmd::Browser(browser::Cmd::LoadRoot { request: 1 })));
        assert!(cmds.contains(&Cmd::Queue(queue::Cmd::Load)));
    }

    #[test]
    fn a_stored_session_only_gains_its_permissions_and_a_stale_answer_is_ignored() {
        let mut state = with_listing();
        assert_eq!(update(&mut state, Msg::SignedIn(caller(&["x"]))), []);
        assert!(state.holds(Need::Permission("x")));
        // After the session ended, a late `me` answer does not sign anyone in.
        let mut signed_out = State::signing_in(files());
        assert_eq!(update(&mut signed_out, Msg::SignedIn(caller(&["x"]))), []);
        assert_eq!(signed_out.page(), ScreenId::Login);
        assert!(!signed_out.holds(Need::Permission("x")));
    }

    #[test]
    fn admin_with_a_stored_session_signs_in_again_only_without_the_scope() {
        let mut scoped = with_listing();
        scoped.login.admin = true;
        let mut admin = caller(&[]);
        admin.scopes.insert(crate::caps::ADMIN_SCOPE.into());
        assert_eq!(update(&mut scoped, Msg::SignedIn(admin)), []);
        assert!(scoped.signed_in(), "the session already has the scope");

        let mut unscoped = with_listing();
        unscoped.login.admin = true;
        let cmds = update(&mut unscoped, Msg::SignedIn(caller(&[])));
        assert!(!unscoped.signed_in());
        assert!(
            cmds.contains(&Cmd::Login(login::Cmd::Begin {
                attempt: 1,
                admin: true
            })),
            "{cmds:?}"
        );
        // Without `--admin`, a session without the scope stays.
        let mut plain = with_listing();
        assert_eq!(update(&mut plain, Msg::SignedIn(caller(&[]))), []);
        assert!(plain.signed_in());
    }

    #[test]
    fn an_unavailable_reread_of_the_grants_hides_nothing() {
        let mut state = with_listing();
        let mut grants = caller(&["drive.admin.jobs", keys::AUDIT_PERMISSION]);
        grants.roles.insert("admin".into());
        grants.scopes.insert(crate::caps::ADMIN_SCOPE.into());
        grants.install.insert("drive.operator.read".into());
        update(&mut state, Msg::SignedIn(grants));
        let caps = state.caps.clone();
        let sections = Section::ALL.map(|s| Route::enter(s, &state.caps));
        // `Ctrl+r` (or a 403) reads the grants again and the server cannot decide (503).
        let cmds = update(&mut state, Msg::Action(Action::RefreshNow));
        assert!(cmds.contains(&Cmd::Login(login::Cmd::Identify)), "{cmds:?}");
        update(
            &mut state,
            Msg::Failed {
                screen: ScreenId::Login,
                error: RemoteError::Unavailable { retry_after: None },
            },
        );
        assert_eq!(state.caps, caps, "an undecided answer keeps every grant");
        assert_eq!(Section::ALL.map(|s| Route::enter(s, &state.caps)), sections);
        assert!(state.holds(Need::Permission("drive.admin.jobs")));
        assert!(state.holds(Need::Install("drive.operator.read")));
        assert!(state.signed_in());
        let notice = state.notice.clone().expect("a notice");
        assert_eq!(notice.level, Level::Warning);
    }

    #[test]
    fn copy_queues_the_selected_file_or_says_why_not() {
        let mut state = with_listing();
        press(&mut state, "c");
        assert_eq!(
            last_toast(&state).as_deref(),
            Some("Wait for both panes to load before copying.")
        );
        update(
            &mut state,
            Msg::Browser(browser::Msg::LocalReply {
                request: 0,
                reply: browser::LocalReply::Listed(crate::remote::LocalFolder {
                    path: "/home/me".into(),
                    entries: Vec::new(),
                }),
            }),
        );
        let cmds = press(&mut state, "jc");
        assert_eq!(
            last_toast(&state).as_deref(),
            Some("Queued the download of a.md.")
        );
        assert_eq!(state.queue.items.len(), 1);
        assert!(
            cmds.iter()
                .any(|c| matches!(c, Cmd::Queue(queue::Cmd::Start { .. })))
        );
    }

    #[test]
    fn refresh_asks_for_the_callers_permissions_again() {
        let mut state = with_listing();
        let cmds = press(&mut state, "r");
        assert!(cmds.contains(&Cmd::Login(login::Cmd::Identify)), "{cmds:?}");
        assert!(
            cmds.iter()
                .any(|c| matches!(c, Cmd::Browser(browser::Cmd::List { .. })))
        );
    }

    #[test]
    fn a_saved_queue_arriving_after_sign_out_is_dropped() {
        let mut state = State::signing_in(files());
        let transfer = crate::remote::Transfer {
            direction: Direction::Upload,
            name: "a".into(),
            size: 1,
            local: "/home/me/a".into(),
            remote: Uuid::from_u128(1),
            version: None,
        };
        update(&mut state, Msg::Queue(queue::Msg::Loaded(vec![transfer])));
        assert_eq!(state.queue.items, []);
    }

    #[test]
    fn copying_marked_files_queues_them_all_and_clears_the_marks() {
        let mut state = with_listing();
        update(
            &mut state,
            Msg::Browser(browser::Msg::LocalReply {
                request: 0,
                reply: browser::LocalReply::Listed(crate::remote::LocalFolder {
                    path: "/home/me".into(),
                    entries: Vec::new(),
                }),
            }),
        );
        // Space on docs/ (skipped: a folder), a.md and b.md.
        press(&mut state, "   c");
        assert_eq!(last_toast(&state).as_deref(), Some("Queued 2 downloads."));
        assert_eq!(state.queue.items.len(), 2);
        assert_eq!(state.browser.marked, std::collections::BTreeSet::new());
    }

    #[test]
    fn a_finished_upload_refreshes_the_open_remote_folder() {
        let mut state = with_listing();
        let transfer = crate::remote::Transfer {
            direction: Direction::Upload,
            name: "new.txt".into(),
            size: 1,
            local: "/home/me/new.txt".into(),
            remote: Uuid::from_u128(1),
            version: None,
        };
        update(&mut state, Msg::Queue(queue::Msg::Add(transfer)));
        let done = queue::Reply::Step(crate::remote::Step {
            offset: 1,
            complete: true,
        });
        let cmds = update(
            &mut state,
            Msg::Queue(queue::Msg::Reply {
                item: 1,
                reply: done,
            }),
        );
        assert!(cmds.iter().any(|c| matches!(
            c,
            Cmd::Browser(browser::Cmd::List { folder, .. }) if folder.name == "My Drive"
        )));
        assert_eq!(state.queue.landed, None);
    }
}
