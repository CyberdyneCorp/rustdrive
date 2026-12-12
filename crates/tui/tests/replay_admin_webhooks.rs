//! Replay tests of Admin → Webhooks and Admin → Egress on the demo fake (K9, C.5): the
//! subscriptions with the selected one's deliveries (paged), create and edit forms with inline
//! errors, the signing secret shown once and gone from the state once its dialog closes, a
//! replay, and the egress allowlist edited as a diff. Snapshots: `tests/snapshots/admin_webhooks/`.

#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

mod replay_admin;

use rustdrive_tui::keys::Key;
use rustdrive_tui::remote::admin::fake::AdminCall;
use rustdrive_tui::remote::fake::Call;
use rustdrive_tui::screens::ScreenId;
use rustdrive_tui::screens::admin::Screen;
use rustdrive_tui::screens::admin::kit::dialog::Kind;

use self::replay_admin::{
    admin, clear, demo, field_error, open, snapshot, start, tokio, type_text, wait_for_text,
    wait_until,
};

const WEBHOOKS: ScreenId = ScreenId::Admin(Screen::Webhooks);
const EGRESS: ScreenId = ScreenId::Admin(Screen::Egress);

#[test]
fn subscriptions_and_their_deliveries() {
    let tokio = tokio();
    let fake = demo();
    let mut runtime = start(&fake, &tokio, admin(), (120, 30));
    open(&mut runtime, WEBHOOKS);
    let text = wait_for_text(&mut runtime, "bad gateway");
    assert!(text.contains("disabled: failures"), "{text}");
    snapshot(&mut runtime, "webhooks", "list");
    let alerts = runtime.state().admin.alerts();
    assert!(
        alerts
            .iter()
            .any(|a| a.text.contains("hooks.example.com/services")),
        "{alerts:?}"
    );
}

#[test]
fn deliveries_page_at_the_end_of_the_table() {
    let tokio = tokio();
    let fake = demo();
    let ci = fake.webhooks()[0].id;
    fake.add_deliveries(ci, 60);
    let mut runtime = start(&fake, &tokio, admin(), (120, 30));
    open(&mut runtime, WEBHOOKS);
    wait_for_text(&mut runtime, "bad gateway");
    wait_until(&mut runtime, |s| {
        s.admin.webhooks.deliveries.rows().len() == 50
    });
    assert!(runtime.state().admin.webhooks.deliveries.next.is_some());
    runtime.press(Key::Tab).unwrap();
    runtime.press(Key::End).unwrap();
    wait_until(&mut runtime, |s| {
        s.admin.webhooks.deliveries.rows().len() == 63
    });
    assert_eq!(runtime.state().admin.webhooks.deliveries.next, None);
    // A refresh would drop the older page: it waits for `r`.
    assert!(runtime.state().admin.webhooks.poll.paused);
    wait_for_text(&mut runtime, "deliveries paused");
    snapshot(&mut runtime, "webhooks", "deliveries_paged");
}

#[test]
fn create_with_an_inline_error_then_the_secret_shown_once() {
    let tokio = tokio();
    let fake = demo();
    let mut runtime = start(&fake, &tokio, admin(), (120, 30));
    open(&mut runtime, WEBHOOKS);
    wait_for_text(&mut runtime, "bad gateway");
    runtime.press(Key::Char('a')).unwrap();
    type_text(&mut runtime, "http://plain.example.com/in");
    runtime.press(Key::Enter).unwrap();
    let error = field_error(&runtime, 0).expect("an error");
    assert_eq!(error, "Webhooks are delivered over https only.");
    snapshot(&mut runtime, "webhooks", "create_error");
    assert!(
        !fake
            .calls()
            .iter()
            .any(|c| matches!(c, Call::Admin(AdminCall::CreateWebhook(_))))
    );
    clear(&mut runtime);
    type_text(&mut runtime, "https://new.example.com/in");
    runtime.press(Key::Tab).unwrap();
    type_text(&mut runtime, "file.created, file.deleted");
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
    let text = runtime.screen_text().unwrap();
    assert!(text.contains(&secret), "{text}");
    snapshot(&mut runtime, "webhooks", "secret_once");
    runtime.press(Key::Char('c')).unwrap();
    runtime.press(Key::Esc).unwrap();
    wait_until(&mut runtime, |s| s.modal.is_none());
    let text = wait_for_text(&mut runtime, "new.example.com");
    assert!(!text.contains(&secret), "{text}");
    let state = format!("{:?}", runtime.state());
    assert!(
        !state.contains(&secret),
        "the secret is gone from the state"
    );
    let created = fake
        .webhooks()
        .into_iter()
        .find(|w| w.target_url.contains("new.example"));
    assert_eq!(created.unwrap().kinds, ["file.created", "file.deleted"]);
}

#[test]
fn edit_and_replay() {
    let tokio = tokio();
    let fake = demo();
    let mut runtime = start(&fake, &tokio, admin(), (120, 30));
    open(&mut runtime, WEBHOOKS);
    wait_for_text(&mut runtime, "bad gateway");
    let ci = runtime
        .state()
        .admin
        .webhooks
        .webhooks
        .selected()
        .unwrap()
        .id;
    runtime.press(Key::Char('e')).unwrap();
    runtime.press(Key::Tab).unwrap();
    type_text(&mut runtime, ", file.renamed");
    runtime.press(Key::Tab).unwrap();
    runtime.press(Key::Char(' ')).unwrap();
    snapshot(&mut runtime, "webhooks", "edit_form");
    runtime.press(Key::Enter).unwrap();
    wait_for_text(&mut runtime, "Saved the webhook.");
    let stored = fake.webhooks().into_iter().find(|w| w.id == ci).unwrap();
    assert_eq!(stored.kinds, ["file.created", "file.renamed"]);
    assert!(!stored.active);
    // Replay from the selected delivery.
    runtime.press(Key::Tab).unwrap();
    runtime.press(Key::Char('p')).unwrap();
    let text = runtime.screen_text().unwrap();
    assert!(
        text.contains("Deliver again every matching event"),
        "{text}"
    );
    runtime.press(Key::Char('y')).unwrap();
    wait_for_text(&mut runtime, "Replay queued");
    assert_eq!(fake.replays(), [(ci, "c000900".to_owned())]);
}

#[test]
fn the_egress_allowlist_is_edited_as_a_diff() {
    let tokio = tokio();
    let fake = demo();
    let mut runtime = start(&fake, &tokio, admin(), (100, 26));
    open(&mut runtime, EGRESS);
    wait_for_text(&mut runtime, "hooks.example.com");
    runtime.press(Key::Char('a')).unwrap();
    type_text(&mut runtime, "Bad.Example.com");
    runtime.press(Key::Enter).unwrap();
    assert_eq!(
        field_error(&runtime, 0).as_deref(),
        Some("Hosts are lowercase.")
    );
    clear(&mut runtime);
    type_text(&mut runtime, "*.cdn.example.org");
    runtime.press(Key::Enter).unwrap();
    // Remove the selected stored host (the new one is first; the next is stored).
    runtime.press(Key::Char('j')).unwrap();
    let removed = runtime
        .state()
        .admin
        .egress
        .list
        .selected()
        .unwrap()
        .name
        .clone();
    runtime.press(Key::Char('x')).unwrap();
    let text = wait_for_text(&mut runtime, "2 unsaved changes");
    assert!(
        text.contains("+ to add") && text.contains("- to remove"),
        "{text}"
    );
    snapshot(&mut runtime, "webhooks", "egress_staged");
    assert!(
        !fake
            .calls()
            .iter()
            .any(|c| matches!(c, Call::Admin(AdminCall::SetEgress(_))))
    );
    runtime.press(Key::Char('w')).unwrap();
    let text = runtime.screen_text().unwrap();
    assert!(text.contains("+ *.cdn.example.org"), "{text}");
    assert!(text.contains(&format!("- {removed}")), "{text}");
    snapshot(&mut runtime, "webhooks", "egress_review");
    runtime.press(Key::Char('y')).unwrap();
    wait_for_text(&mut runtime, "The allowlist was saved.");
    let stored = fake.stored_egress().unwrap();
    assert!(stored.contains(&"*.cdn.example.org".to_owned()));
    assert!(!stored.contains(&removed));
}
