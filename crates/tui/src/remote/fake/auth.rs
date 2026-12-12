//! The fake's sign-in: a device flow the "user" approves at once (unless a failure is
//! injected), a session holding [`FAKE_TOKEN`], and the caller `GET /v1/me` would describe.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::Notify;

use super::{Call, FakeRemote};
use crate::remote::{Caller, DeviceCode, RemoteError, RemoteResult};

/// The access token of the fake's session. The UI must never show it: the replay tests look
/// for it in every frame.
pub const FAKE_TOKEN: &str = "fake-access-token-3f9c2e";
/// The code the fake's device flow asks the user to enter.
pub const FAKE_USER_CODE: &str = "WDJB-MJHT";
const VERIFICATION_URI: &str = "https://id.example.test/device";
const SUBJECT: &str = "demo-user";

#[derive(Debug, Default)]
pub(super) struct Auth {
    /// The session's access token; `None` once signed out.
    token: Option<String>,
    signed_out: bool,
    permissions: BTreeSet<String>,
    roles: BTreeSet<String>,
    scopes: BTreeSet<String>,
    install: BTreeSet<String>,
    /// Whether the last device flow asked for the admin scope (`Shift+L`).
    admin_sign_in: Option<bool>,
    /// While set, approval waits until [`FakeRemote::approve_login`].
    gate: Option<Arc<Notify>>,
}

impl FakeRemote {
    /// Makes the device flow wait for [`FakeRemote::approve_login`], as a person reading the
    /// code would, so a test can look at the code screen.
    pub fn hold_login(&self) {
        self.lock().auth.gate = Some(Arc::new(Notify::new()));
    }

    /// The user approves the code shown (after [`FakeRemote::hold_login`]).
    pub fn approve_login(&self) {
        if let Some(gate) = self.lock().auth.gate.take() {
            gate.notify_one();
        }
    }

    /// Forgets the session: `me` answers 401 until a device flow is approved.
    pub fn sign_out(&self) {
        let mut inner = self.lock();
        inner.auth.signed_out = true;
        inner.auth.token = None;
    }

    /// Whether a session exists (the default, or after an approved device flow).
    pub fn is_signed_in(&self) -> bool {
        !self.lock().auth.signed_out
    }

    /// Grants the caller `permission` in `GET /v1/me`.
    pub fn grant_permission(&self, permission: &str) {
        self.lock().auth.permissions.insert(permission.into());
    }

    /// Grants the caller the tenant `role` in `GET /v1/me`.
    pub fn grant_role(&self, role: &str) {
        self.lock().auth.roles.insert(role.into());
    }

    /// Issues the session's token with `scope`, as `GET /v1/me` reports it.
    pub fn grant_scope(&self, scope: &str) {
        self.lock().auth.scopes.insert(scope.into());
    }

    /// Grants the caller the installation permission `permission` (`installPermissions`).
    pub fn grant_install(&self, permission: &str) {
        self.lock().auth.install.insert(permission.into());
    }

    /// Grants every permission, role, scope and installation permission the console can ask
    /// for (`rustdrive tui --demo`, decision K6).
    pub fn grant_everything(&self) {
        let everything = crate::nav::everything();
        let mut inner = self.lock();
        inner.auth.permissions.extend(everything.permissions);
        inner.auth.roles.extend(everything.roles);
        inner.auth.scopes.extend(everything.scopes);
        inner.auth.install.extend(everything.install);
    }

    /// Whether the last device flow asked for the admin scope; `None` before any.
    pub fn admin_sign_in(&self) -> Option<bool> {
        self.lock().auth.admin_sign_in
    }

    pub(super) fn device_code(&self, admin: bool) -> RemoteResult<DeviceCode> {
        self.begin(Call::StartLogin)?.auth.admin_sign_in = Some(admin);
        Ok(DeviceCode {
            verification_uri: VERIFICATION_URI.into(),
            verification_uri_complete: Some(format!(
                "{VERIFICATION_URI}?user_code={FAKE_USER_CODE}"
            )),
            user_code: FAKE_USER_CODE.into(),
            expires_in: Duration::from_secs(600),
        })
    }

    pub(super) async fn approve(&self) -> RemoteResult<()> {
        let gate = self.begin(Call::FinishLogin)?.auth.gate.clone();
        if let Some(gate) = gate {
            gate.notified().await;
        }
        let mut inner = self.lock();
        inner.auth.signed_out = false;
        inner.auth.token = Some(FAKE_TOKEN.into());
        Ok(())
    }

    pub(super) fn caller(&self) -> RemoteResult<Caller> {
        let inner = self.begin(Call::Me)?;
        if inner.auth.signed_out {
            return Err(RemoteError::Unauthenticated);
        }
        Ok(Caller {
            subject: SUBJECT.into(),
            permissions: inner.auth.permissions.clone(),
            roles: inner.auth.roles.clone(),
            scopes: inner.auth.scopes.clone(),
            install: inner.auth.install.clone(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_held_approval_waits_for_the_user() {
        let fake = Arc::new(FakeRemote::demo());
        fake.sign_out();
        fake.hold_login();
        let waiting = tokio::spawn({
            let fake = Arc::clone(&fake);
            async move { fake.approve().await }
        });
        tokio::task::yield_now().await;
        assert!(!fake.is_signed_in());
        fake.approve_login();
        waiting.await.unwrap().unwrap();
        assert!(fake.is_signed_in());
    }

    #[tokio::test]
    async fn a_signed_out_caller_is_unauthenticated_until_the_flow_is_approved() {
        let fake = FakeRemote::demo();
        fake.grant_permission("drive.admin.audit");
        assert_eq!(fake.caller().unwrap().subject, SUBJECT);
        fake.sign_out();
        assert_eq!(fake.caller(), Err(RemoteError::Unauthenticated));
        assert_eq!(fake.device_code(false).unwrap().user_code, FAKE_USER_CODE);
        fake.approve().await.unwrap();
        let caller = fake.caller().unwrap();
        assert!(caller.permissions.contains("drive.admin.audit"));
        assert_eq!(fake.lock().auth.token.as_deref(), Some(FAKE_TOKEN));
    }
}
