//! What the caller may do, as far as the UI is concerned (decision K8): the [`Need`] a binding or
//! sub-tab declares, and the [`Capabilities`] `GET /v1/me` grants. They only decide what is
//! offered; the server still decides every request.
//!
//! A need that is not held hides its binding or sub-tab. Nothing here ever grants on its own:
//! an empty [`Capabilities`] (before `GET /v1/me` answers, or after it failed) holds nothing.

use std::collections::BTreeSet;
use std::fmt;

use crate::remote::Caller;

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
}

impl fmt::Display for Need {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Permission(name) => f.write_str(name),
            Self::Role(name) => write!(f, "role {name}"),
            Self::Scope(name) => write!(f, "scope {name}"),
            Self::Install(name) => write!(f, "install {name}"),
        }
    }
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
            ..Self::default()
        }
    }

    /// Whether the caller holds `need`.
    pub fn holds(&self, need: Need) -> bool {
        let (granted, name) = match need {
            Need::Permission(name) => (&self.permissions, name),
            Need::Role(name) => (&self.roles, name),
            Need::Scope(name) => (&self.scopes, name),
            Need::Install(name) => (&self.install, name),
        };
        granted.contains(name)
    }

    /// Whether the caller holds `need`, or nothing is needed.
    pub fn allows(&self, need: Option<Need>) -> bool {
        need.is_none_or(|need| self.holds(need))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_is_held_until_granted() {
        let none = Capabilities::default();
        for need in [
            Need::Permission("drive.admin.jobs"),
            Need::Role("admin"),
            Need::Scope("rustdrive:admin"),
            Need::Install("drive.operator.read"),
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
    fn the_caller_brings_its_permissions() {
        let caller = Caller {
            subject: "u".into(),
            permissions: BTreeSet::from(["drive.admin.audit".to_owned()]),
        };
        let caps = Capabilities::of(&caller);
        assert!(caps.holds(Need::Permission("drive.admin.audit")));
    }

    #[test]
    fn needs_print_what_is_missing() {
        assert_eq!(
            Need::Permission("drive.admin.jobs").to_string(),
            "drive.admin.jobs"
        );
        assert_eq!(
            Need::Scope("rustdrive:admin").to_string(),
            "scope rustdrive:admin"
        );
    }
}
