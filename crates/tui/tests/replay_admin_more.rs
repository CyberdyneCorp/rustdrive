//! Replay tests of the remaining Admin screens on the demo fake (K9, C.7): credits (read-only),
//! IPFS remote pinning with its masked token, bucket aliases, access keys with the secret shown
//! once, sites with links, and the role gating of the "Not a tenant admin" scenario.
//! Snapshots: `tests/snapshots/admin_more/`.

#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

mod replay_admin;

use std::collections::BTreeSet;

use rustdrive_tui::keys::Key;
use rustdrive_tui::remote::admin::fake::AdminCall;
use rustdrive_tui::remote::fake::Call;
use rustdrive_tui::screens::ScreenId;
use rustdrive_tui::screens::admin::Screen;
use rustdrive_tui::screens::admin::kit::dialog::Kind;

use self::replay_admin::{
    admin, clear, demo, field, field_error, open, snapshot, start, tokio, type_text, wait_for_text,
    wait_until, webhook_member,
};

#[test]
fn credits_are_read_only() {
    let tokio = tokio();
    let fake = demo();
    let mut runtime = start(&fake, &tokio, admin(), (100, 26));
    open(&mut runtime, ScreenId::Admin(Screen::Credits));
    let text = wait_for_text(&mut runtime, "Balance");
    assert!(text.contains("arweave_archive"), "{text}");
    snapshot(&mut runtime, "more", "credits");
    // No key of this screen changes anything.
    for key in ['a', 'x', 'e', 'w'] {
        runtime.press(Key::Char(key)).unwrap();
    }
    assert_eq!(runtime.state().modal, None);
}

#[test]
fn ipfs_pinning_keeps_its_token_masked() {
    let tokio = tokio();
    let fake = demo();
    let mut runtime = start(&fake, &tokio, admin(), (100, 26));
    open(&mut runtime, ScreenId::Admin(Screen::Ipfs));
    wait_for_text(&mut runtime, "stored (never shown)");
    snapshot(&mut runtime, "more", "ipfs");
    runtime.press(Key::Char('e')).unwrap();
    assert_eq!(
        field(&runtime, 1),
        "",
        "the stored token is never filled in"
    );
    runtime.press(Key::Tab).unwrap();
    type_text(&mut runtime, "s3cr3t-token");
    let text = runtime.screen_text().unwrap();
    assert!(!text.contains("s3cr3t-token"), "{text}");
    snapshot(&mut runtime, "more", "ipfs_form");
    runtime.press(Key::Enter).unwrap();
    wait_for_text(&mut runtime, "Pinning settings saved.");
    let text = runtime.screen_text().unwrap();
    assert!(!text.contains("s3cr3t-token"), "{text}");
    let state = format!("{:?}", runtime.state());
    assert!(!state.contains("s3cr3t-token"), "the token is not kept");
    assert!(fake.calls().contains(&Call::Admin(AdminCall::SetPinning)));
}

#[test]
fn bucket_aliases_add_and_delete() {
    let tokio = tokio();
    let fake = demo();
    let mut runtime = start(&fake, &tokio, admin(), (100, 26));
    open(&mut runtime, ScreenId::Admin(Screen::Buckets));
    wait_for_text(&mut runtime, "website-assets");
    snapshot(&mut runtime, "more", "buckets");
    runtime.press(Key::Char('a')).unwrap();
    type_text(&mut runtime, "Photos");
    runtime.press(Key::Enter).unwrap();
    let error = field_error(&runtime, 0).expect("an error");
    assert_eq!(error, "Lowercase letters, digits and inner hyphens only.");
    clear(&mut runtime);
    type_text(&mut runtime, "team-photos");
    runtime.press(Key::Tab).unwrap();
    type_text(&mut runtime, "7e0a0000-0000-4000-8000-00000000f01d");
    runtime.press(Key::Enter).unwrap();
    wait_for_text(&mut runtime, "Added the bucket team-photos.");
    runtime.press(Key::Char('x')).unwrap();
    runtime.press(Key::Char('y')).unwrap();
    wait_for_text(&mut runtime, "Deleted the bucket team-photos.");
    let calls = fake.calls();
    assert!(calls.contains(&Call::Admin(AdminCall::DeleteAlias("team-photos".into()))));
}

#[test]
fn an_access_key_secret_is_shown_once() {
    let tokio = tokio();
    let fake = demo();
    let mut runtime = start(&fake, &tokio, admin(), (110, 26));
    open(&mut runtime, ScreenId::Admin(Screen::AccessKeys));
    wait_for_text(&mut runtime, "backup job");
    snapshot(&mut runtime, "more", "access_keys");
    runtime.press(Key::Char('a')).unwrap();
    runtime.press(Key::Char(' ')).unwrap();
    runtime.press(Key::Tab).unwrap();
    type_text(&mut runtime, "phone");
    runtime.press(Key::Tab).unwrap();
    runtime.press(Key::Char(' ')).unwrap();
    runtime.press(Key::Enter).unwrap();
    wait_until(&mut runtime, |s| {
        let dialog = s.admin.shared.dialog.as_ref();
        dialog.is_some_and(|d| matches!(d.kind, Kind::Detail { secret: Some(_) }))
    });
    let dialog = runtime.state().admin.shared.dialog.clone().unwrap();
    let Kind::Detail {
        secret: Some(secret),
    } = dialog.kind
    else {
        panic!("the secret")
    };
    let secret = secret.expose().to_owned();
    snapshot(&mut runtime, "more", "access_key_secret");
    runtime.press(Key::Char('c')).unwrap();
    runtime.press(Key::Esc).unwrap();
    wait_until(&mut runtime, |s| s.modal.is_none());
    let text = wait_for_text(&mut runtime, "phone");
    assert!(
        text.contains("webdav") && text.contains("read-only"),
        "{text}"
    );
    assert!(!text.contains(&secret), "{text}");
    assert!(!format!("{:?}", runtime.state()).contains(&secret));
    // Revoke it.
    runtime.press(Key::Char('x')).unwrap();
    runtime.press(Key::Char('y')).unwrap();
    wait_for_text(&mut runtime, "Revoked the key");
}

#[test]
fn leaving_by_a_section_key_drops_the_secret_dialog() {
    let tokio = tokio();
    let fake = demo();
    let mut runtime = start(&fake, &tokio, admin(), (110, 26));
    open(&mut runtime, ScreenId::Admin(Screen::AccessKeys));
    wait_for_text(&mut runtime, "backup job");
    runtime.press(Key::Char('a')).unwrap();
    runtime.press(Key::Tab).unwrap();
    type_text(&mut runtime, "ci");
    runtime.press(Key::Enter).unwrap();
    wait_until(&mut runtime, |s| {
        let dialog = s.admin.shared.dialog.as_ref();
        dialog.is_some_and(|d| matches!(d.kind, Kind::Detail { secret: Some(_) }))
    });
    runtime.press(Key::Char('1')).unwrap();
    assert_eq!(runtime.state().page(), ScreenId::Home);
    assert_eq!(runtime.state().modal, None);
    assert!(
        runtime.state().admin.shared.dialog.is_none(),
        "the secret went with it"
    );
}

#[test]
fn sites_link_their_urls() {
    let tokio = tokio();
    let fake = demo();
    let mut runtime = start(&fake, &tokio, admin(), (110, 26));
    open(&mut runtime, ScreenId::Admin(Screen::Sites));
    wait_for_text(&mut runtime, "docs");
    snapshot(&mut runtime, "more", "sites");
    runtime.press(Key::Enter).unwrap();
    let text = runtime.screen_text().unwrap();
    assert!(text.contains("Published"), "{text}");
}

/// The Admin sub-tabs `]` reaches from the first, for these capabilities.
fn reachable(caps: rustdrive_tui::caps::Capabilities) -> BTreeSet<String> {
    let tokio = tokio();
    let fake = demo();
    let mut runtime = start(&fake, &tokio, caps, (100, 24));
    runtime.press(Key::Char('4')).unwrap();
    let mut seen = BTreeSet::new();
    while let ScreenId::Admin(screen) = runtime.state().page() {
        if !seen.insert(screen.title().to_owned()) {
            break;
        }
        runtime.press(Key::Char(']')).unwrap();
    }
    seen
}

#[test]
fn a_member_who_manages_webhooks_is_not_offered_the_admin_role_screens() {
    let member = reachable(webhook_member());
    assert!(member.contains("Webhooks"), "{member:?}");
    for screen in [
        "Egress", "Credits", "IPFS", "Buckets", "Jobs", "Keys", "Usage",
    ] {
        assert!(!member.contains(screen), "{screen} offered: {member:?}");
    }
    let everything = reachable(admin());
    assert_eq!(everything.len(), 13, "{everything:?}");
}
