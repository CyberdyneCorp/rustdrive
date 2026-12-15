//! Every Admin sub-tab on the demo fake at the two sizes K21 asks for: 80×24, the smallest
//! terminal the console supports, and 160×48. Each screen's main view, once loaded.
//! Snapshots: `tests/snapshots/admin_sizes/`.

#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

mod replay_admin;

use rustdrive_tui::keys::Key;
use rustdrive_tui::screens::ScreenId;
use rustdrive_tui::screens::admin::Screen;

use self::replay_admin::{admin, demo, open, snapshot, start, tokio, wait_for_text, wait_until};

/// Each sub-tab, its snapshot name and a text its loaded view shows at both sizes.
const SCREENS: &[(Screen, &str, &str)] = &[
    (Screen::Jobs, "jobs", "webhook.deliver"),
    (Screen::Keys, "keys", "xchacha20poly1305"),
    (Screen::Groups, "groups", "carol"),
    (Screen::Audit, "audit", "Verification"),
    (Screen::Egress, "egress", "hooks.example.com"),
    (Screen::Webhooks, "webhooks", "Deliveries to"),
    (Screen::Hooks, "hooks", "pii-scanner"),
    (Screen::Credits, "credits", "Balance"),
    (Screen::Ipfs, "ipfs", "stored (never shown)"),
    (Screen::Buckets, "buckets", "website-assets"),
    (Screen::AccessKeys, "access_keys", "backup job"),
    (Screen::Sites, "sites", "docs"),
    (Screen::Usage, "usage", "Last sync"),
];

fn shoot(columns: u16, rows: u16) {
    let tokio = tokio();
    for (screen, name, needle) in SCREENS {
        let fake = demo();
        let mut runtime = start(&fake, &tokio, admin(), (columns, rows));
        open(&mut runtime, ScreenId::Admin(*screen));
        wait_for_text(&mut runtime, needle);
        wait_until(&mut runtime, |s| loaded(s, *screen));
        snapshot(&mut runtime, "sizes", &format!("{name}_{columns}x{rows}"));
    }
}

/// No request of `screen` is in flight.
fn loaded(state: &rustdrive_tui::state::State, screen: Screen) -> bool {
    let a = &state.admin;
    match screen {
        Screen::Groups => !a.groups.load.loading && !a.groups.members_load.loading,
        Screen::Audit => !a.audit.load.loading && !a.audit.anchoring_load.loading,
        Screen::Webhooks => !a.webhooks.load.loading && !a.webhooks.deliveries_load.loading,
        Screen::Hooks => {
            !a.hooks.load.loading && !a.hooks.runs_load.loading && !a.hooks.bindings_load.loading
        }
        _ => true,
    }
}

/// The three dialog kinds over their screens: a typed confirmation, a form and a confirmation.
fn dialogs(columns: u16, rows: u16) {
    let tokio = tokio();
    let cases: &[(Screen, &str, &str, char, Screen)] = &[
        (
            Screen::Keys,
            "xchacha20poly1305",
            "shred",
            'S',
            Screen::Form,
        ),
        (
            Screen::Webhooks,
            "Deliveries to",
            "webhook_form",
            'a',
            Screen::Form,
        ),
        (
            Screen::Groups,
            "carol",
            "delete_group",
            'x',
            Screen::Confirm,
        ),
    ];
    for (screen, needle, name, key, modal) in cases {
        let fake = demo();
        let mut runtime = start(&fake, &tokio, admin(), (columns, rows));
        open(&mut runtime, ScreenId::Admin(*screen));
        wait_for_text(&mut runtime, needle);
        wait_until(&mut runtime, |s| loaded(s, *screen));
        runtime.press(Key::Char(*key)).unwrap();
        assert_eq!(runtime.state().modal, Some(ScreenId::Admin(*modal)));
        snapshot(&mut runtime, "sizes", &format!("{name}_{columns}x{rows}"));
    }
}

#[test]
fn every_admin_screen_at_80x24() {
    shoot(80, 24);
    dialogs(80, 24);
}

#[test]
fn every_admin_screen_at_160x48() {
    shoot(160, 48);
    dialogs(160, 48);
}
