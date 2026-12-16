//! Admin → Retention on the demo fake: the policies with a previewed and confirmed shortening,
//! its cancellation and an expired preview; the legal holds with placing, adding targets and the
//! typed confirmation to lift one; and each half hidden, and never asked for, without its
//! permission. Snapshots: `tests/snapshots/admin_retention/`.

#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

mod replay_admin;

use std::sync::Arc;
use std::time::Duration;

use rustdrive_tui::caps::Capabilities;
use rustdrive_tui::keys::Key;
use rustdrive_tui::nav::{Route, Section};
use rustdrive_tui::remote::RemoteError;
use rustdrive_tui::remote::admin::fake::AdminCall;
use rustdrive_tui::remote::admin::fake::retention::{CONTRACTS, HALF_GONE, REPORTS};
use rustdrive_tui::remote::admin::types::{HoldOn, NewHold, PolicyScope, Rules, TrashPeriod};
use rustdrive_tui::remote::fake::{Call, FakeRemote};
use rustdrive_tui::runtime::Runtime;
use rustdrive_tui::screens::ScreenId;
use rustdrive_tui::screens::admin::Screen;

use self::replay_admin::{
    admin, clear, demo, field, field_error, open, paste, snapshot, start, tokio, type_text,
    wait_for_text, wait_until,
};

const RETENTION: &str = "drive.admin.retention";
const LEGAL_HOLD: &str = "drive.admin.legal_hold";
const WIDE: (u16, u16) = (160, 48);
const SMALL: (u16, u16) = (80, 24);

/// A tenant admin who also holds `permissions`.
fn with(permissions: &[&str]) -> Capabilities {
    let mut caps = admin();
    let names = permissions.iter().map(|name| (*name).to_owned());
    caps.permissions.extend(names);
    caps
}

fn retention(
    fake: &Arc<FakeRemote>,
    tokio: &tokio::runtime::Runtime,
    permissions: &[&str],
    size: (u16, u16),
) -> Runtime {
    let mut runtime = start(fake, tokio, with(permissions), size);
    open(&mut runtime, ScreenId::Admin(Screen::Retention));
    runtime
}

/// The screen on its legal holds, loaded.
fn holds(fake: &Arc<FakeRemote>, tokio: &tokio::runtime::Runtime, size: (u16, u16)) -> Runtime {
    let mut runtime = retention(fake, tokio, &[LEGAL_HOLD], size);
    wait_for_text(&mut runtime, "Dispute with a supplier");
    runtime
}

fn press(runtime: &mut Runtime, keys: &[Key]) {
    for key in keys {
        runtime.press(*key).unwrap();
    }
}

/// Gives any request already started the time to reach the fake. The other tabs' timers keep
/// the console from ever settling.
fn let_requests_run(runtime: &mut Runtime) {
    for _ in 0..40 {
        runtime.step(Duration::from_millis(5)).unwrap();
    }
}

/// The retention and legal-hold requests made, oldest first.
fn asked(fake: &FakeRemote) -> Vec<AdminCall> {
    let calls = fake.calls().into_iter().filter_map(|call| match call {
        Call::Admin(call) => Some(call),
        _ => None,
    });
    calls.filter(|c| is_policy(c) || is_hold(c)).collect()
}

fn is_policy(call: &AdminCall) -> bool {
    matches!(
        call,
        AdminCall::ListPolicies
            | AdminCall::Policy(_)
            | AdminCall::PreviewPolicy(..)
            | AdminCall::PutPolicy(..)
            | AdminCall::CancelPolicyChange(_)
    )
}

fn is_hold(call: &AdminCall) -> bool {
    matches!(
        call,
        AdminCall::ListHolds(_)
            | AdminCall::PlaceHold(_)
            | AdminCall::HoldTargets(_)
            | AdminCall::AddHoldTargets(..)
            | AdminCall::LiftHold { .. }
    )
}

#[test]
fn both_halves_at_both_sizes() {
    let tokio = tokio();
    for size in [SMALL, WIDE] {
        let name = |view: &str| format!("{view}_{}x{}", size.0, size.1);
        let fake = demo();
        let mut runtime = retention(&fake, &tokio, &[RETENTION, LEGAL_HOLD], size);
        wait_for_text(&mut runtime, "The whole organization");
        assert_eq!(
            asked(&fake),
            [AdminCall::ListPolicies],
            "one half at a time"
        );
        press(&mut runtime, &[Key::Char('j')]);
        let text = wait_for_text(&mut runtime, "A change by dana waits until");
        for shown in ["Legal holds", "2026-01-04 00:00 UTC", "50", "this policy"] {
            assert!(text.contains(shown), "{shown}: {text}");
        }
        snapshot(&mut runtime, "retention", &name("policies"));

        press(&mut runtime, &[Key::Char('p')]);
        wait_for_text(&mut runtime, "Press Tab first.");
        assert_eq!(runtime.state().modal, None);
        press(&mut runtime, &[Key::Tab]);
        let text = wait_for_text(&mut runtime, "Dispute with a supplier");
        assert!(!text.contains("Audit 2025"), "lifted: {text}");
        snapshot(&mut runtime, "retention", &name("holds"));

        press(&mut runtime, &[Key::Enter]);
        let text = wait_for_text(&mut runtime, "added by a move");
        assert!(text.contains(&CONTRACTS.to_string()), "{text}");
        snapshot(&mut runtime, "retention", &name("targets"));
    }
}

#[test]
fn a_shorter_period_is_previewed_confirmed_and_cancelled() {
    let tokio = tokio();
    let fake = demo();
    let organization = PolicyScope::Organization;
    let mut runtime = retention(&fake, &tokio, &[RETENTION], WIDE);
    wait_for_text(&mut runtime, "The whole organization");
    press(&mut runtime, &[Key::Char('e')]);
    assert_eq!(field(&runtime, 0), "90");
    assert_eq!(field(&runtime, 2), "365");
    clear(&mut runtime);
    type_text(&mut runtime, "0");
    press(&mut runtime, &[Key::Enter]);
    assert_eq!(
        field_error(&runtime, 0).as_deref(),
        Some("1 to 3650 days, or forever.")
    );
    press(&mut runtime, &[Key::Backspace]);
    type_text(&mut runtime, "7");
    snapshot(&mut runtime, "retention", "policy_form");
    press(&mut runtime, &[Key::Enter]);
    let text = wait_for_text(&mut runtime, "This change can delete content sooner.");
    for shown in ["90 days → 7 days", "12 (3.0 GiB)", "2026-01-04 10:00 UTC"] {
        assert!(text.contains(shown), "{shown}: {text}");
    }
    snapshot(&mut runtime, "retention", "preview");
    let before = fake.policy_of(organization);
    assert_eq!(before.waiting, None, "a preview changes nothing");

    press(&mut runtime, &[Key::Char('y')]);
    wait_for_text(
        &mut runtime,
        "Saved. It takes effect on 2026-01-04 10:00 UTC.",
    );
    // The rule that was not changed goes along, so it is kept.
    let rules = Rules {
        trash: Some(TrashPeriod::Days(7)),
        keep_last: None,
        keep_days: Some(365),
    };
    let sent = AdminCall::PutPolicy(organization, rules, true);
    assert!(asked(&fake).contains(&sent), "{:?}", asked(&fake));
    let after = fake.policy_of(organization);
    assert_eq!(after.rules, before.rules, "the old rules still apply");
    assert_eq!(after.waiting.unwrap().rules, rules);

    wait_for_text(&mut runtime, "A change by you waits until");
    press(&mut runtime, &[Key::Char('x')]);
    snapshot(&mut runtime, "retention", "cancel");
    press(&mut runtime, &[Key::Char('y')]);
    wait_for_text(&mut runtime, "Cancelled the waiting change.");
    assert_eq!(fake.policy_of(organization).waiting, None);
}

#[test]
fn an_expired_preview_shows_a_new_one_before_anything_is_saved() {
    let tokio = tokio();
    let fake = demo();
    let mut runtime = retention(&fake, &tokio, &[RETENTION], SMALL);
    wait_for_text(&mut runtime, "The whole organization");
    press(&mut runtime, &[Key::Char('e')]);
    clear(&mut runtime);
    type_text(&mut runtime, "7");
    press(&mut runtime, &[Key::Enter]);
    wait_for_text(&mut runtime, "This change can delete content sooner.");
    fake.expire_previews();
    press(&mut runtime, &[Key::Char('y')]);
    wait_for_text(&mut runtime, "The last preview was no longer valid.");
    snapshot(&mut runtime, "retention", "preview_again");
    let organization = PolicyScope::Organization;
    assert_eq!(fake.policy_of(organization).waiting, None);
    press(&mut runtime, &[Key::Char('y')]);
    wait_for_text(&mut runtime, "Saved. It takes effect on");
    assert!(fake.policy_of(organization).waiting.is_some());
}

#[test]
fn a_folders_policy_is_set_by_its_id_and_a_longer_one_applies_at_once() {
    let tokio = tokio();
    let fake = demo();
    let mut runtime = retention(&fake, &tokio, &[RETENTION], WIDE);
    wait_for_text(&mut runtime, "The whole organization");
    press(&mut runtime, &[Key::Char('a')]);
    type_text(&mut runtime, "reports");
    press(&mut runtime, &[Key::Enter]);
    assert_eq!(
        field_error(&runtime, 0).as_deref(),
        Some("This is not an ID.")
    );
    clear(&mut runtime);
    type_text(&mut runtime, "00000000-0000-0000-0000-000000000001");
    press(&mut runtime, &[Key::Enter]);
    wait_for_text(&mut runtime, "no folder with this ID");
    clear(&mut runtime);
    type_text(&mut runtime, &REPORTS.to_string());
    press(&mut runtime, &[Key::Enter]);
    wait_for_text(&mut runtime, "Change a policy");
    type_text(&mut runtime, "forever");
    press(&mut runtime, &[Key::Enter]);
    wait_for_text(&mut runtime, "Nothing is deleted sooner.");
    snapshot(&mut runtime, "retention", "preview_longer");
    press(&mut runtime, &[Key::Char('y')]);
    wait_for_text(&mut runtime, "Saved. It applies now.");
    let policy = fake.policy_of(PolicyScope::Folder(REPORTS));
    assert_eq!(policy.rules.trash, Some(TrashPeriod::Forever));
    assert_eq!(policy.waiting, None);
    let text = wait_for_text(&mut runtime, &REPORTS.to_string());
    assert!(text.contains("forever"), "{text}");
}

#[test]
fn a_placed_hold_names_what_was_already_partly_deleted() {
    let tokio = tokio();
    let fake = demo();
    let mut runtime = holds(&fake, &tokio, WIDE);
    press(&mut runtime, &[Key::Char('p'), Key::Enter]);
    assert_eq!(field_error(&runtime, 0).as_deref(), Some("Enter a name."));
    type_text(&mut runtime, "Case 7");
    press(&mut runtime, &[Key::Tab]);
    type_text(&mut runtime, "Dispute");
    press(&mut runtime, &[Key::Enter]);
    assert_eq!(
        field_error(&runtime, 2).as_deref(),
        Some("Enter at least one file, folder, drive or user.")
    );
    press(&mut runtime, &[Key::Tab]);
    type_text(&mut runtime, &format!("{REPORTS} {HALF_GONE}"));
    press(&mut runtime, &[Key::Tab, Key::Tab]);
    type_text(&mut runtime, "bob");
    snapshot(&mut runtime, "retention", "place_form");
    press(&mut runtime, &[Key::Enter]);
    let text = wait_for_text(&mut runtime, "Part of the content is already deleted");
    assert!(text.contains(&HALF_GONE.to_string()), "{text}");
    assert!(!text.contains(&REPORTS.to_string()), "{text}");
    snapshot(&mut runtime, "retention", "partly_deleted");
    let placed = AdminCall::PlaceHold(NewHold {
        name: "Case 7".into(),
        reason: "Dispute".into(),
        targets: vec![
            HoldOn::Node(REPORTS),
            HoldOn::Node(HALF_GONE),
            HoldOn::User("bob".into()),
        ],
    });
    assert!(asked(&fake).contains(&placed), "{:?}", asked(&fake));

    press(&mut runtime, &[Key::Esc]);
    let text = wait_for_text(&mut runtime, "Placed the hold Case 7 on 3 targets.");
    assert!(text.contains("1 already partly deleted."), "{text}");
    press(&mut runtime, &[Key::Enter]);
    let text = wait_for_text(&mut runtime, "Targets of Case 7");
    assert_eq!(
        text.matches("partly deleted").count(),
        2,
        "flash and row: {text}"
    );

    press(&mut runtime, &[Key::Char('t'), Key::Tab, Key::Tab]);
    type_text(&mut runtime, "carol");
    press(&mut runtime, &[Key::Enter]);
    wait_for_text(&mut runtime, "Added 1 target to Case 7.");
    wait_for_text(&mut runtime, "carol");
    press(&mut runtime, &[Key::Char('h')]);
    wait_for_text(&mut runtime, "Case 2026-114");
    assert_eq!(fake.holds()[0].targets, 4);
}

#[test]
fn lifting_needs_the_name_typed_and_a_reason() {
    let tokio = tokio();
    let fake = demo();
    let mut runtime = holds(&fake, &tokio, SMALL);
    press(&mut runtime, &[Key::Char('u')]);
    paste(&mut runtime, "Case 2026-114");
    assert_eq!(field(&runtime, 0), "", "pasting fills nothing");
    type_text(&mut runtime, "Case 2026");
    press(&mut runtime, &[Key::Tab]);
    type_text(&mut runtime, "settled");
    press(&mut runtime, &[Key::Enter]);
    assert!(field_error(&runtime, 0).unwrap().contains("does not match"));
    snapshot(&mut runtime, "retention", "lift_mistyped");
    assert!(
        !asked(&fake)
            .iter()
            .any(|c| matches!(c, AdminCall::LiftHold { .. }))
    );
    assert!(
        fake.holds()
            .iter()
            .any(|h| h.name == "Case 2026-114" && h.lifted.is_none())
    );

    press(&mut runtime, &[Key::Tab]);
    type_text(&mut runtime, "-114");
    press(&mut runtime, &[Key::Tab]);
    clear(&mut runtime);
    press(&mut runtime, &[Key::Enter]);
    assert_eq!(field_error(&runtime, 1).as_deref(), Some("Enter a reason."));
    type_text(&mut runtime, "settled");
    press(&mut runtime, &[Key::Enter]);
    wait_for_text(&mut runtime, "Lifted the hold Case 2026-114.");
    let stored = fake.holds();
    let hold = stored.iter().find(|h| h.name == "Case 2026-114").unwrap();
    assert_eq!(hold.lifted.as_ref().unwrap().reason, "settled");
    let sent = AdminCall::LiftHold {
        hold: hold.id,
        name: "Case 2026-114".into(),
        reason: "settled".into(),
    };
    assert!(asked(&fake).contains(&sent));
    wait_for_text(&mut runtime, "No active legal holds.");

    press(&mut runtime, &[Key::Char('v')]);
    wait_for_text(&mut runtime, "Audit 2025");
    snapshot(&mut runtime, "retention", "lifted");
    press(&mut runtime, &[Key::Char('u')]);
    wait_for_text(&mut runtime, "This hold is lifted.");
    assert_eq!(runtime.state().modal, None);
}

#[test]
fn an_admin_with_one_permission_sees_and_asks_for_that_half_only() {
    let tokio = tokio();
    let fake = demo();
    let mut runtime = retention(&fake, &tokio, &[RETENTION], WIDE);
    wait_for_text(&mut runtime, "The whole organization");
    for key in ['p', 't', 'u', 'v', 'h'] {
        press(&mut runtime, &[Key::Char(key)]);
    }
    press(&mut runtime, &[Key::Tab, Key::Enter]);
    let_requests_run(&mut runtime);
    let text = runtime.screen_text().unwrap();
    assert!(!text.to_lowercase().contains("legal hold"), "{text}");
    assert!(asked(&fake).iter().all(is_policy), "{:?}", asked(&fake));
    snapshot(&mut runtime, "retention", "policies_only");

    let fake = demo();
    let mut runtime = holds(&fake, &tokio, WIDE);
    for key in ['e', 'a', 'x'] {
        press(&mut runtime, &[Key::Char(key)]);
    }
    press(&mut runtime, &[Key::Tab]);
    let_requests_run(&mut runtime);
    let text = runtime.screen_text().unwrap();
    assert!(!text.contains("Policies"), "{text}");
    assert!(asked(&fake).iter().all(is_hold), "{:?}", asked(&fake));
    snapshot(&mut runtime, "retention", "holds_only");
}

#[test]
fn an_admin_with_neither_permission_does_not_see_the_screen_and_asks_nothing() {
    let tokio = tokio();
    let fake = demo();
    let mut runtime = start(&fake, &tokio, admin(), WIDE);
    press(&mut runtime, &[Key::Char('4')]);
    let retention = Route::to(ScreenId::Admin(Screen::Retention)).unwrap();
    let first = runtime.state().page();
    loop {
        assert_ne!(runtime.state().route, retention);
        press(&mut runtime, &[Key::Char(']')]);
        if runtime.state().page() == first {
            break;
        }
    }
    assert_eq!(runtime.state().route.section, Section::Admin);
    let_requests_run(&mut runtime);
    let text = runtime.screen_text().unwrap();
    assert!(!text.contains("Retention"), "{text}");
    assert_eq!(asked(&fake), []);
}

#[test]
fn without_the_admin_scope_the_screen_is_locked_and_asks_nothing() {
    let tokio = tokio();
    let fake = demo();
    let mut caps = with(&[RETENTION, LEGAL_HOLD]);
    caps.scopes.remove("rustdrive:admin");
    let mut runtime = start(&fake, &tokio, caps, WIDE);
    open(&mut runtime, ScreenId::Admin(Screen::Retention));
    wait_for_text(&mut runtime, "Retention needs the rustdrive:admin scope.");
    assert_eq!(asked(&fake), []);
}

#[test]
fn a_refused_list_shows_why_and_reads_the_permissions_again() {
    let tokio = tokio();
    let fake = demo();
    fake.fail(
        Call::Admin(AdminCall::ListHolds(false)),
        RemoteError::Forbidden {
            message: "drive.admin.legal_hold is required".into(),
        },
    );
    let mut runtime = retention(&fake, &tokio, &[LEGAL_HOLD], WIDE);
    // `GET /v1/me` no longer lists the permission: the holds' half is gone.
    wait_until(&mut runtime, |_| fake.calls().contains(&Call::Me));
    wait_for_text(&mut runtime, "Nothing here is available to you.");
    let lists = asked(&fake).len();
    assert_eq!(lists, 1, "no second request");
}
