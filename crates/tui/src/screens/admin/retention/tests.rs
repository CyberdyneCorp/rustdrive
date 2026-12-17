//! Unit tests of Admin → Retention: which half loads and shows for which permission, and the
//! answers that come late, after a preview expired or for a change of permissions.

use super::*;
use crate::caps::Need;
use crate::remote::RemoteError;
use crate::remote::admin::types::{
    Applied, Due, Effective, Hold, HoldChange, HoldTarget, Page, Policy, PolicyChange,
    PolicyOutcome, PolicyPreview, PolicyScope, Rules, Source, TrashPeriod,
};
use crate::screens::admin::kit::dialog::Dialog;

const ORGANIZATION: PolicyScope = PolicyScope::Organization;

fn caps(needs: &[Need]) -> Capabilities {
    let mut caps = Capabilities::default();
    for need in needs {
        caps.grant(*need);
    }
    caps
}

fn state(needs: &[Need]) -> (State, Shared) {
    let mut state = State::default();
    state.permit(&caps(needs));
    (state, Shared::default())
}

fn press(state: &mut State, shared: &mut Shared, action: Action) -> Vec<RootCmd> {
    state.on_action(shared, RootAction::Admin(action))
}

#[track_caller]
fn nothing<T: std::fmt::Debug>(cmds: &[T]) {
    assert!(cmds.is_empty(), "{cmds:?}");
}

/// The screen's own commands.
fn sent(cmds: Vec<RootCmd>) -> Vec<Cmd> {
    let own = cmds.into_iter().filter_map(|cmd| match cmd {
        RootCmd::Admin(AdminCmd::Retention(cmd)) => Some(cmd),
        _ => None,
    });
    own.collect()
}

fn policy() -> Policy {
    let trash = TrashPeriod::Days(30);
    Policy {
        scope: ORGANIZATION,
        rules: Rules {
            trash: Some(trash),
            keep_last: Some(10),
            keep_days: None,
        },
        waiting: None,
        effective: Effective {
            trash: Applied {
                value: trash,
                source: Source::Policy(ORGANIZATION),
            },
            keep_last: None,
            keep_days: None,
        },
    }
}

fn preview(token: &str) -> PolicyPreview {
    PolicyPreview {
        current: policy(),
        shortens: true,
        effective_at: time::OffsetDateTime::UNIX_EPOCH,
        due: Due::default(),
        token: Some(crate::remote::Secret::new(token)),
        expires_at: None,
    }
}

fn hold(id: u128, name: &str) -> Hold {
    Hold {
        id: uuid::Uuid::from_u128(id),
        name: name.into(),
        reason: "why".into(),
        placed_by: "erin".into(),
        placed_at: time::OffsetDateTime::UNIX_EPOCH,
        lifted: None,
        targets: 1,
        moved: 0,
    }
}

fn holds_loaded(state: &mut State, shared: &mut Shared, holds: Vec<Hold>) -> Vec<RootCmd> {
    let request = state.holds.holds.load.request;
    let msg = holds::Msg::Loaded {
        request,
        more: false,
        result: Ok(Page::last(holds)),
    };
    update(state, shared, Msg::Holds(msg))
}

/// The form of the organization's policy submitted with a trash period of 7 days: the preview
/// asked for.
fn asked(state: &mut State, shared: &mut Shared) -> u64 {
    let intent = Intent::EditPolicy(Box::new(policy()));
    let mut dialog = Dialog::form(Screen::Retention, "Change", intent.clone(), Vec::new());
    dialog.busy = true;
    shared.open(dialog);
    let values = ["7", "10", ""].map(str::to_owned).to_vec();
    let cmds = sent(state.submit(shared, intent, values));
    let [Cmd::Policies(PoliciesCmd::Preview { asked, rules, .. })] = cmds[..] else {
        panic!("{cmds:?}");
    };
    // Every rule goes along: one left out would be removed.
    assert_eq!(rules, seven_days());
    asked
}

fn seven_days() -> Rules {
    Rules {
        trash: Some(TrashPeriod::Days(7)),
        keep_last: Some(10),
        keep_days: None,
    }
}

fn previewed(state: &mut State, shared: &mut Shared, asked: u64, token: &str) -> Vec<RootCmd> {
    let msg = policies::Msg::Previewed {
        asked,
        scope: ORGANIZATION,
        rules: seven_days(),
        again: false,
        result: Ok(Box::new(preview(token))),
    };
    update(state, shared, Msg::Policies(msg))
}

#[test]
fn each_half_loads_only_with_its_own_permission() {
    let (mut none, mut shared) = state(&[]);
    nothing(&sent(none.shown(&mut shared)));
    nothing(&sent(press(&mut none, &mut shared, Action::SwitchPane)));
    nothing(&sent(press(&mut none, &mut shared, Action::PlaceHold)));
    assert_eq!(shared.dialog, None);

    let (mut policies, mut shared) = state(&[needs::RETENTION]);
    let cmds = sent(policies.shown(&mut shared));
    assert!(matches!(
        cmds[..],
        [Cmd::Policies(PoliciesCmd::Load { .. })]
    ));
    nothing(&sent(press(&mut policies, &mut shared, Action::SwitchPane)));
    assert_eq!(policies.half, Half::Policies);

    let (mut holds, mut shared) = state(&[needs::LEGAL_HOLD]);
    let cmds = sent(holds.shown(&mut shared));
    assert!(matches!(cmds[..], [Cmd::Holds(HoldsCmd::Load { .. })]));
    nothing(&sent(press(&mut holds, &mut shared, Action::SwitchPane)));
    assert_eq!(holds.half, Half::Holds);
}

#[test]
fn a_withdrawn_permission_drops_the_holds_and_their_late_answers() {
    let both = [needs::RETENTION, needs::LEGAL_HOLD];
    let (mut state, mut shared) = state(&both);
    press(&mut state, &mut shared, Action::SwitchPane);
    holds_loaded(&mut state, &mut shared, vec![hold(1, "Case 7")]);
    assert_eq!(state.holds.holds.list.rows().len(), 1);
    press(&mut state, &mut shared, Action::Reload);

    assert!(state.permit(&caps(&[needs::RETENTION])));
    assert!(state.holds.holds.list.is_empty());
    assert_eq!(state.half, Half::Policies);
    holds_loaded(&mut state, &mut shared, vec![hold(1, "Case 7")]);
    assert!(state.holds.holds.list.is_empty());
    assert!(!state.permit(&caps(&[needs::RETENTION])), "no change");
}

#[test]
fn a_preview_for_a_closed_form_opens_nothing() {
    let (mut state, mut shared) = state(&[needs::RETENTION]);
    let first = asked(&mut state, &mut shared);
    shared.dialog = None;
    nothing(&previewed(&mut state, &mut shared, first, "t1"));
    assert_eq!(shared.dialog, None);
    // The form was opened and submitted again: only the newer preview counts.
    let second = asked(&mut state, &mut shared);
    previewed(&mut state, &mut shared, first, "t1");
    let intent = |shared: &Shared| shared.dialog.as_ref().map(|d| d.intent.clone());
    assert!(matches!(intent(&shared), Some(Intent::EditPolicy(_))));
    previewed(&mut state, &mut shared, second, "t2");
    let Some(Intent::SetPolicy(change)) = intent(&shared) else {
        panic!("{shared:?}");
    };
    assert_eq!(change.token.unwrap().expose(), "t2");
}

#[test]
fn an_expired_preview_is_asked_again_and_not_confirmed_by_itself() {
    let (mut state, mut shared) = state(&[needs::RETENTION]);
    let first = asked(&mut state, &mut shared);
    previewed(&mut state, &mut shared, first, "t1");
    let intent = shared.dialog.as_ref().unwrap().intent.clone();
    let Intent::SetPolicy(change) = intent.clone() else {
        panic!("{intent:?}");
    };
    shared.dialog.as_mut().unwrap().busy = true;
    let cmds = sent(state.submit(&mut shared, intent, Vec::new()));
    assert_eq!(cmds, [Cmd::Policies(PoliciesCmd::Put((*change).clone()))]);

    let expired = |change: &PolicyChange| {
        Msg::Policies(policies::Msg::Put {
            change: change.clone(),
            result: Ok(PolicyOutcome::PreviewAgain),
        })
    };
    let cmds = sent(update(&mut state, &mut shared, expired(&change)));
    let [Cmd::Policies(PoliciesCmd::Preview { again: true, .. })] = cmds[..] else {
        panic!("{cmds:?}");
    };
    // The dialog was closed meanwhile: nothing more is sent, and it says nothing was saved.
    shared.dialog = None;
    let cmds = update(&mut state, &mut shared, expired(&change));
    assert!(cmds.is_empty(), "{cmds:?}");
    let flash = shared.flash_of(Screen::Retention).unwrap();
    assert!(flash.text.starts_with("Nothing was saved"), "{flash:?}");
}

#[test]
fn unchanged_rules_are_not_sent() {
    let (mut state, mut shared) = state(&[needs::RETENTION]);
    let intent = Intent::EditPolicy(Box::new(policy()));
    let values = ["30", "10", ""].map(str::to_owned).to_vec();
    nothing(&sent(state.submit(&mut shared, intent, values)));
}

#[test]
fn a_hold_that_left_the_list_is_never_mistaken_for_another() {
    let (mut state, mut shared) = state(&[needs::LEGAL_HOLD]);
    state.shown(&mut shared);
    holds_loaded(&mut state, &mut shared, vec![hold(1, "A"), hold(2, "B")]);
    press(&mut state, &mut shared, Action::Reload);
    let cmds = sent(press(&mut state, &mut shared, Action::Open));
    assert!(matches!(cmds[..], [Cmd::Holds(HoldsCmd::Targets { .. })]));
    // The list read before the targets opened no longer has hold A.
    holds_loaded(&mut state, &mut shared, vec![hold(2, "B")]);
    press(&mut state, &mut shared, Action::LiftHold);
    assert_eq!(shared.dialog, None);
}

#[test]
fn partly_deleted_targets_open_a_dialog_even_after_the_form_closed() {
    let (mut state, mut shared) = state(&[needs::LEGAL_HOLD]);
    state.shown(&mut shared);
    let gone = HoldTarget {
        kind: "folder",
        id: "f1".into(),
    };
    let change = HoldChange {
        hold: hold(1, "Case 7"),
        added: 2,
        partly_deleted: vec![gone],
    };
    let msg = Msg::Holds(holds::Msg::Placed(Ok(Box::new(change))));
    update(&mut state, &mut shared, msg);
    let dialog = shared.dialog.expect("a dialog");
    assert!(dialog.body.iter().any(|line| line.text.contains("f1")));
}

#[test]
fn a_refused_lift_keeps_the_hold() {
    let (mut state, mut shared) = state(&[needs::LEGAL_HOLD]);
    state.shown(&mut shared);
    holds_loaded(&mut state, &mut shared, vec![hold(1, "Case 7")]);
    let refused = holds::Msg::Lifted {
        hold: uuid::Uuid::from_u128(1),
        result: Err(RemoteError::Rejected {
            status: 409,
            message: "the legal hold is lifted already".into(),
        }),
    };
    update(&mut state, &mut shared, Msg::Holds(refused));
    assert_eq!(state.holds.holds.list.rows().len(), 1);
}
