//! The root `view`: a header, the active page (or the modal over it), the notice line and the
//! key hints. A pure function of [`State`]: no I/O and no clock (decision D-4c.1).

use termite::Node;

use crate::keys;
use crate::screens::{
    ScreenId, activity, admin, audit, browser, home, login, operator, palette, preview, queue,
    search, share,
};
use crate::state::{Level, State};

/// The root node's key. Workers are owned by it, so it must stay mounted.
pub const ROOT: u64 = 1;
const HEADER: u64 = 2;
const BODY: u64 = 3;
const NOTICE: u64 = 4;
const HINTS: u64 = 5;

/// Most key hints shown at the bottom; the palette lists them all.
const MAX_HINTS: usize = 8;

/// The stylesheet of the root layout. Screens may add rules for their own ids.
pub const STYLESHEET: &str = "
    #header { height: 1; bold: true; }
    #body { height: 1fr; }
    #notice { height: 1; }
    .warning { color: yellow; }
    .error { color: red; bold: true; }
    #hints { height: 1; text-style: dim; }
";

pub fn view(state: &State) -> Node {
    Node::column(
        ROOT,
        vec![
            header(state),
            Node::column(BODY, vec![screen(state, state.active())]).identified("body"),
            notice(state),
            hints(state),
        ],
    )
}

fn header(state: &State) -> Node {
    let page = state.page().title();
    let title = match state.modal {
        Some(modal) => format!("rustdrive | {page} > {}", modal.title()),
        None => format!("rustdrive | {page}"),
    };
    Node::label(HEADER, title).identified("header")
}

fn notice(state: &State) -> Node {
    let Some(notice) = &state.notice else {
        return Node::label(NOTICE, "").identified("notice");
    };
    let node = Node::label(NOTICE, notice.text.clone()).identified("notice");
    match notice.level {
        Level::Info => node,
        Level::Warning => node.class("warning"),
        Level::Error => node.class("error"),
    }
}

fn hints(state: &State) -> Node {
    let screen = state.active();
    let text = keys::offered(screen, &state.caps)
        .iter()
        .filter(|b| !b.live_keys(screen).is_empty())
        .take(MAX_HINTS)
        .map(|b| format!("{} {}", b.keys_label_on(screen), b.label))
        .collect::<Vec<_>>()
        .join(" | ");
    Node::label(HINTS, text).identified("hints")
}

fn screen(state: &State, screen: ScreenId) -> Node {
    match screen {
        ScreenId::Login => login::view(&state.login),
        ScreenId::Home => home::view(),
        ScreenId::Browser => browser::view(&state.browser),
        ScreenId::Queue => queue::view(&state.queue),
        ScreenId::Activity => activity::view(&state.activity),
        ScreenId::Preview => preview::view(&state.preview),
        ScreenId::Share => share::view(&state.share),
        ScreenId::Search => search::view(&state.search),
        ScreenId::Palette => palette::view(&state.palette),
        ScreenId::Audit => audit::view(&state.audit),
        ScreenId::Admin(screen) => admin::view(&state.admin, screen),
        ScreenId::Operator(screen) => operator::view(&state.operator, screen),
    }
}
