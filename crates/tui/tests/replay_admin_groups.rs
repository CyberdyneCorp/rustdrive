//! Replay tests of Admin → Groups on the demo fake (K9, C.3): the groups beside the selected
//! group's members, creating and deleting a group, adding and removing a member, and inline
//! validation errors that keep the input. Snapshots: `tests/snapshots/admin_groups/`.

#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

mod replay_admin;

use rustdrive_tui::keys::Key;
use rustdrive_tui::remote::RemoteError;
use rustdrive_tui::remote::admin::fake::AdminCall;
use rustdrive_tui::remote::fake::Call;
use rustdrive_tui::screens::ScreenId;
use rustdrive_tui::screens::admin::Screen;

use self::replay_admin::{
    admin, demo, field, field_error, open, snapshot, start, tokio, type_text, wait_for_text,
    wait_until,
};

const GROUPS: ScreenId = ScreenId::Admin(Screen::Groups);
const FORM: ScreenId = ScreenId::Admin(Screen::Form);

#[test]
fn groups_and_the_selected_groups_members() {
    let tokio = tokio();
    let fake = demo();
    let mut runtime = start(&fake, &tokio, admin(), (100, 26));
    open(&mut runtime, GROUPS);
    wait_for_text(&mut runtime, "carol");
    snapshot(&mut runtime, "groups", "finance");
    runtime.press(Key::Char('j')).unwrap();
    let text = wait_for_text(&mut runtime, "heidi");
    assert!(text.contains("Members of engineering"), "{text}");
    assert!(!text.contains("carol"), "{text}");
    snapshot(&mut runtime, "groups", "engineering");
}

#[test]
fn create_a_group_with_inline_errors_then_delete_it() {
    let tokio = tokio();
    let fake = demo();
    let mut runtime = start(&fake, &tokio, admin(), (100, 26));
    open(&mut runtime, GROUPS);
    wait_for_text(&mut runtime, "carol");
    runtime.press(Key::Char('a')).unwrap();
    assert_eq!(runtime.state().modal, Some(FORM));
    // Empty: refused here, nothing sent.
    runtime.press(Key::Enter).unwrap();
    assert_eq!(field_error(&runtime, 0).as_deref(), Some("Enter a name."));
    // A duplicate: the server refuses, the input stays.
    type_text(&mut runtime, "finance");
    runtime.press(Key::Enter).unwrap();
    wait_until(&mut runtime, |s| {
        s.admin
            .shared
            .dialog
            .as_ref()
            .is_some_and(|d| d.error.is_some())
    });
    assert_eq!(field(&runtime, 0), "finance");
    assert_eq!(runtime.state().modal, Some(FORM));
    snapshot(&mut runtime, "groups", "duplicate");
    for _ in 0.."finance".len() {
        runtime.press(Key::Backspace).unwrap();
    }
    type_text(&mut runtime, "design");
    runtime.press(Key::Enter).unwrap();
    wait_for_text(&mut runtime, "Created the group design.");
    assert!(fake.groups().iter().any(|g| g.name == "design"));
    assert_eq!(
        runtime.state().admin.groups.groups.selected().unwrap().name,
        "design"
    );
    // Delete it.
    runtime.press(Key::Char('x')).unwrap();
    let text = runtime.screen_text().unwrap();
    assert!(text.contains("Delete the group design?"), "{text}");
    runtime.press(Key::Char('y')).unwrap();
    wait_for_text(&mut runtime, "Deleted the group.");
    assert!(!fake.groups().iter().any(|g| g.name == "design"));
}

#[test]
fn add_and_remove_a_member() {
    let tokio = tokio();
    let fake = demo();
    let mut runtime = start(&fake, &tokio, admin(), (100, 26));
    open(&mut runtime, GROUPS);
    wait_for_text(&mut runtime, "carol");
    let finance = runtime.state().admin.groups.groups.selected().unwrap().id;
    runtime.press(Key::Tab).unwrap();
    runtime.press(Key::Char('a')).unwrap();
    type_text(&mut runtime, "bad name");
    runtime.press(Key::Enter).unwrap();
    assert_eq!(
        field_error(&runtime, 0).as_deref(),
        Some("A subject has no spaces.")
    );
    for _ in 0.."bad name".len() {
        runtime.press(Key::Backspace).unwrap();
    }
    type_text(&mut runtime, "zoe");
    runtime.press(Key::Enter).unwrap();
    wait_for_text(&mut runtime, "Added zoe to finance.");
    assert!(fake.members_of(finance).contains(&"zoe".to_owned()));
    let count = runtime
        .state()
        .admin
        .groups
        .groups
        .selected()
        .unwrap()
        .members;
    assert_eq!(count, 4, "the count follows");
    snapshot(&mut runtime, "groups", "added");
    // Remove the selected member (alice, the first).
    runtime.press(Key::Char('x')).unwrap();
    let subject = runtime
        .state()
        .admin
        .groups
        .members
        .selected()
        .unwrap()
        .subject
        .clone();
    runtime.press(Key::Char('y')).unwrap();
    wait_for_text(&mut runtime, &format!("Removed {subject} from finance."));
    assert!(!fake.members_of(finance).contains(&subject));
    let calls = fake.calls();
    assert!(calls.contains(&Call::Admin(AdminCall::RemoveMember(finance, subject))));
}

#[test]
fn a_failed_member_load_keeps_the_groups() {
    let tokio = tokio();
    let fake = demo();
    let groups = fake.groups();
    let engineering = groups.iter().find(|g| g.name == "engineering").unwrap().id;
    fake.fail(
        Call::Admin(AdminCall::ListMembers(engineering)),
        RemoteError::Unavailable { retry_after: None },
    );
    let mut runtime = start(&fake, &tokio, admin(), (100, 26));
    open(&mut runtime, GROUPS);
    wait_for_text(&mut runtime, "carol");
    runtime.press(Key::Char('j')).unwrap();
    wait_until(&mut runtime, |s| {
        s.admin.groups.members_load.error.is_some()
    });
    let text = runtime.screen_text().unwrap();
    assert!(text.contains("engineering"), "{text}");
}
