//! The operator area of [`FakeRemote`]: its data lives in [`FakeOperator`] (the fake's
//! `operator` field), and each call is recorded as `Call::Operator(OperatorCall::..)` through
//! `FakeRemote::begin`, so tests can inject failures and check that no operator request was
//! sent.

use super::OperatorRemote;
use crate::remote::fake::FakeRemote;

/// The operator data the fake serves.
#[derive(Debug, Default)]
pub struct FakeOperator {}

/// One operator call the screens made.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum OperatorCall {}

/// Fills `fake` with the demo install (`rustdrive tui --demo`).
pub(crate) fn demo(_fake: &FakeRemote) {}

impl OperatorRemote for FakeRemote {}
