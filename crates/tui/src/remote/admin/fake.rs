//! The tenant-admin area of [`FakeRemote`]: its data lives in [`FakeAdmin`] (the fake's
//! `admin` field), and each call is recorded as `Call::Admin(AdminCall::..)` through
//! `FakeRemote::begin`, so tests can inject failures and read the request log.

use super::AdminRemote;
use crate::remote::fake::FakeRemote;

/// The admin data the fake serves.
#[derive(Debug, Default)]
pub struct FakeAdmin {}

/// One admin call the screens made.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum AdminCall {}

/// Fills `fake` with the demo install's admin data (`rustdrive tui --demo`).
pub(crate) fn demo(_fake: &FakeRemote) {}

impl AdminRemote for FakeRemote {}
