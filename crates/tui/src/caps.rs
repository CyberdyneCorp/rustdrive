//! What the caller may do, as far as the UI is concerned (decision K8): the [`Need`] a binding or
//! sub-tab declares, and the [`Capabilities`] `GET /v1/me` grants. They only decide what is
//! offered; the server still decides every request.
//!
//! A need that is not held hides its binding or sub-tab ([`Offer::Hidden`]), except when the
//! only thing missing is the `rustdrive:admin` scope: that one the user can fix by signing in
//! again, so the action is shown disabled with the way to do it ([`Offer::Disabled`]). Nothing
//! here ever grants on its own: an empty [`Capabilities`] (before `GET /v1/me` answers) holds
//! nothing, and a failed lookup keeps what was known, so a 503 never hides anything.

use std::collections::BTreeSet;
use std::fmt;

use crate::remote::Caller;

/// The token scope every `/v1/admin/*` and `/v1/operator/*` route requires.
pub const ADMIN_SCOPE: &str = "rustdrive:admin";

/// How a caller missing only [`ADMIN_SCOPE`] gets it.
pub const ADMIN_SIGN_IN_HINT: &str =
    "sign in with `rustdrive login --admin`, or Shift+L on the sign-in page";

/// One thing an action or screen needs from the caller.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Need {
    /// A product permission in the selected organization, such as `drive.admin.jobs`.
    Permission(&'static str),
    /// A tenant role, such as `admin` (egress, credits and the other role-checked admin routes).
    Role(&'static str),
    /// A token scope, such as `rustdrive:admin`.
    Scope(&'static str),
    /// An installation permission, such as `drive.operator.read` (`installPermissions`).
    Install(&'static str),
    /// Every one of these, such as a permission and the admin scope.
    All(&'static [Need]),
    /// At least one of these, such as either permission of a screen in two halves.
    Any(&'static [Need]),
}

impl Need {
    /// The single needs this one is made of.
    fn leaves(self) -> Vec<Self> {
        match self {
            Self::All(needs) | Self::Any(needs) => {
                needs.iter().flat_map(|need| need.leaves()).collect()
            }
            leaf => vec![leaf],
        }
    }
}

impl fmt::Display for Need {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Permission(name) => f.write_str(name),
            Self::Role(name) => write!(f, "role {name}"),
            Self::Scope(name) => write!(f, "scope {name}"),
            Self::Install(name) => write!(f, "install {name}"),
            Self::All(needs) => f.write_str(&joined(needs, " and ")),
            Self::Any(needs) => write!(f, "({})", joined(needs, " or ")),
        }
    }
}

fn joined(needs: &[Need], separator: &str) -> String {
    let names: Vec<String> = needs.iter().map(ToString::to_string).collect();
    names.join(separator)
}

/// Whether an action or screen is offered to the caller.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Offer {
    /// Everything needed is held.
    Shown,
    /// Only the [`ADMIN_SCOPE`] is missing: shown, but it does nothing, with
    /// [`ADMIN_SIGN_IN_HINT`] as the way out.
    Disabled,
    /// A permission, role or install permission is missing: not offered at all.
    Hidden,
}

/// The caller's grants from `GET /v1/me`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Capabilities {
    pub permissions: BTreeSet<String>,
    pub roles: BTreeSet<String>,
    pub scopes: BTreeSet<String>,
    pub install: BTreeSet<String>,
}

impl Capabilities {
    /// The capabilities `GET /v1/me` describes.
    pub fn of(caller: &Caller) -> Self {
        Self {
            permissions: caller.permissions.clone(),
            roles: caller.roles.clone(),
            scopes: caller.scopes.clone(),
            install: caller.install.clone(),
        }
    }

    /// Adds `need` (every part of a [`Need::All`] or [`Need::Any`]) to what is held: for the demo caller and
    /// tests, never from anything but `GET /v1/me` otherwise.
    pub fn grant(&mut self, need: Need) {
        for leaf in need.leaves() {
            let (set, name) = match leaf {
                Need::Permission(name) => (&mut self.permissions, name),
                Need::Role(name) => (&mut self.roles, name),
                Need::Scope(name) => (&mut self.scopes, name),
                Need::Install(name) => (&mut self.install, name),
                Need::All(_) | Need::Any(_) => continue,
            };
            set.insert(name.to_owned());
        }
    }

    /// Whether the caller holds `need`.
    pub fn holds(&self, need: Need) -> bool {
        let (granted, name) = match need {
            Need::Permission(name) => (&self.permissions, name),
            Need::Role(name) => (&self.roles, name),
            Need::Scope(name) => (&self.scopes, name),
            Need::Install(name) => (&self.install, name),
            Need::All(needs) => return needs.iter().all(|need| self.holds(*need)),
            Need::Any(needs) => return needs.iter().any(|need| self.holds(*need)),
        };
        granted.contains(name)
    }

    /// The parts of `need` the caller does not hold; a [`Need::Any`] without one held is one
    /// part.
    pub fn missing(&self, need: Need) -> Vec<Need> {
        match need {
            Need::All(needs) => needs.iter().flat_map(|need| self.missing(*need)).collect(),
            held if self.holds(held) => Vec::new(),
            part => vec![part],
        }
    }

    /// Whether `need` is offered, offered disabled, or hidden.
    pub fn offer(&self, need: Option<Need>) -> Offer {
        let Some(need) = need else {
            return Offer::Shown;
        };
        let missing = self.missing(need);
        if missing.is_empty() {
            Offer::Shown
        } else if missing.iter().all(|m| *m == Need::Scope(ADMIN_SCOPE)) {
            Offer::Disabled
        } else {
            Offer::Hidden
        }
    }

    /// Whether the caller holds `need`, or nothing is needed: the action fires.
    pub fn allows(&self, need: Option<Need>) -> bool {
        self.offer(need) == Offer::Shown
    }

    /// Whether the action or screen is listed at all, possibly disabled.
    pub fn lists(&self, need: Option<Need>) -> bool {
        self.offer(need) != Offer::Hidden
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const JOBS: Need = Need::All(&[
        Need::Permission("drive.admin.jobs"),
        Need::Scope(ADMIN_SCOPE),
    ]);

    fn caps(permissions: &[&str], scopes: &[&str]) -> Capabilities {
        Capabilities {
            permissions: permissions.iter().map(|p| (*p).to_owned()).collect(),
            scopes: scopes.iter().map(|s| (*s).to_owned()).collect(),
            ..Capabilities::default()
        }
    }

    #[test]
    fn nothing_is_held_until_granted() {
        let none = Capabilities::default();
        for need in [
            Need::Permission("drive.admin.jobs"),
            Need::Role("admin"),
            Need::Scope(ADMIN_SCOPE),
            Need::Install("drive.operator.read"),
            JOBS,
        ] {
            assert!(!none.holds(need), "{need}");
            assert!(!none.allows(Some(need)), "{need}");
        }
        assert!(none.allows(None));
    }

    #[test]
    fn each_need_reads_its_own_set() {
        let caps = Capabilities {
            permissions: BTreeSet::from(["drive.operator.read".to_owned()]),
            roles: BTreeSet::from(["admin".to_owned()]),
            ..Capabilities::default()
        };
        assert!(caps.holds(Need::Role("admin")));
        assert!(caps.holds(Need::Permission("drive.operator.read")));
        // A product permission of the same name is not an installation permission.
        assert!(!caps.holds(Need::Install("drive.operator.read")));
        assert!(!caps.holds(Need::Permission("admin")));
    }

    #[test]
    fn the_caller_brings_every_grant() {
        let caller = Caller {
            subject: "u".into(),
            permissions: BTreeSet::from(["drive.admin.audit".to_owned()]),
            roles: BTreeSet::from(["admin".to_owned()]),
            scopes: BTreeSet::from([ADMIN_SCOPE.to_owned()]),
            install: BTreeSet::from(["drive.operator.read".to_owned()]),
        };
        let caps = Capabilities::of(&caller);
        assert!(caps.holds(Need::Permission("drive.admin.audit")));
        assert!(caps.holds(Need::Role("admin")));
        assert!(caps.holds(Need::Scope(ADMIN_SCOPE)));
        assert!(caps.holds(Need::Install("drive.operator.read")));
    }

    #[test]
    fn a_missing_permission_hides_and_a_missing_admin_scope_disables() {
        assert_eq!(caps(&[], &[]).offer(Some(JOBS)), Offer::Hidden);
        assert_eq!(caps(&[], &[ADMIN_SCOPE]).offer(Some(JOBS)), Offer::Hidden);
        let admin = caps(&["drive.admin.jobs"], &[]);
        assert_eq!(admin.offer(Some(JOBS)), Offer::Disabled);
        assert!(admin.lists(Some(JOBS)) && !admin.allows(Some(JOBS)));
        assert_eq!(admin.missing(JOBS), [Need::Scope(ADMIN_SCOPE)]);
        let scoped = caps(&["drive.admin.jobs"], &[ADMIN_SCOPE]);
        assert_eq!(scoped.offer(Some(JOBS)), Offer::Shown);
        // Another missing scope is not something a sign-in with --admin fixes.
        let other = Need::All(&[Need::Scope("rustdrive:write")]);
        assert_eq!(caps(&[], &[]).offer(Some(other)), Offer::Hidden);
    }

    #[test]
    fn either_alternative_is_enough_and_the_scope_is_still_asked_for() {
        const EITHER: Need = Need::All(&[
            Need::Any(&[Need::Permission("a"), Need::Permission("b")]),
            Need::Scope(ADMIN_SCOPE),
        ]);
        assert_eq!(caps(&[], &[ADMIN_SCOPE]).offer(Some(EITHER)), Offer::Hidden);
        assert_eq!(caps(&["b"], &[]).offer(Some(EITHER)), Offer::Disabled);
        for held in ["a", "b"] {
            let caps = caps(&[held], &[ADMIN_SCOPE]);
            assert_eq!(caps.offer(Some(EITHER)), Offer::Shown, "{held}");
        }
        assert_eq!(EITHER.to_string(), "(a or b) and scope rustdrive:admin");
    }

    #[test]
    fn needs_print_what_is_missing() {
        assert_eq!(
            Need::Permission("drive.admin.jobs").to_string(),
            "drive.admin.jobs"
        );
        assert_eq!(
            Need::Scope(ADMIN_SCOPE).to_string(),
            "scope rustdrive:admin"
        );
        assert_eq!(
            JOBS.to_string(),
            "drive.admin.jobs and scope rustdrive:admin"
        );
    }
}
