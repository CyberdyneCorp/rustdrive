//! Roles one process can run (decision D4).

use std::collections::BTreeSet;
use std::fmt;
use std::str::FromStr;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Role {
    Api,
    S3,
    Dav,
    Mcp,
    Sites,
    Worker,
    Hooks,
}

impl Role {
    pub const ALL: [Role; 7] = [
        Role::Api,
        Role::S3,
        Role::Dav,
        Role::Mcp,
        Role::Sites,
        Role::Worker,
        Role::Hooks,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Role::Api => "api",
            Role::S3 => "s3",
            Role::Dav => "dav",
            Role::Mcp => "mcp",
            Role::Sites => "sites",
            Role::Worker => "worker",
            Role::Hooks => "hooks",
        }
    }

    /// `None` when this build implements the role; otherwise the roadmap phase that ships it.
    pub fn ships_in(self) -> Option<&'static str> {
        match self {
            Role::Api
            | Role::Worker
            | Role::S3
            | Role::Dav
            | Role::Mcp
            | Role::Hooks
            | Role::Sites => None,
        }
    }
}

impl fmt::Display for Role {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// A non-empty set of roles, parsed from `--role api,worker`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoleSet(BTreeSet<Role>);

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum RoleError {
    #[error("no role given; valid roles: {list}", list = valid_list())]
    Empty,
    #[error("unknown role `{0}`; valid roles: {list}", list = valid_list())]
    Unknown(String),
    #[error("role `{role}` is not available in this build (it ships in {phase})")]
    Unavailable { role: Role, phase: &'static str },
}

fn valid_list() -> String {
    Role::ALL.map(Role::name).join(", ")
}

impl FromStr for RoleSet {
    type Err = RoleError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let mut roles = BTreeSet::new();
        for part in s.split(',').map(str::trim).filter(|p| !p.is_empty()) {
            let role = Role::ALL
                .into_iter()
                .find(|r| r.name() == part)
                .ok_or_else(|| RoleError::Unknown(part.to_owned()))?;
            roles.insert(role);
        }
        if roles.is_empty() {
            return Err(RoleError::Empty);
        }
        Ok(Self(roles))
    }
}

impl RoleSet {
    pub fn contains(&self, role: Role) -> bool {
        self.0.contains(&role)
    }

    pub fn iter(&self) -> impl Iterator<Item = Role> + '_ {
        self.0.iter().copied()
    }

    /// Fails on the first role this build does not implement.
    pub fn ensure_available(&self) -> Result<(), RoleError> {
        match self
            .iter()
            .find_map(|r| r.ships_in().map(|phase| (r, phase)))
        {
            Some((role, phase)) => Err(RoleError::Unavailable { role, phase }),
            None => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_a_subset() {
        let set: RoleSet = "api, worker".parse().unwrap();
        assert!(set.contains(Role::Api) && set.contains(Role::Worker));
        assert!(!set.contains(Role::S3));
        assert!(set.ensure_available().is_ok());
    }

    #[test]
    fn the_mcp_role_is_available() {
        let set: RoleSet = "api,mcp".parse().unwrap();
        assert!(set.ensure_available().is_ok());
    }

    #[test]
    fn unknown_role_is_named_with_the_valid_list() {
        let err = "api,ftp".parse::<RoleSet>().unwrap_err();
        assert_eq!(err, RoleError::Unknown("ftp".into()));
        let text = err.to_string();
        assert!(text.contains("ftp") && text.contains("api, s3, dav, mcp, sites, worker, hooks"));
    }

    #[test]
    fn empty_list_is_rejected() {
        assert_eq!("".parse::<RoleSet>().unwrap_err(), RoleError::Empty);
        assert_eq!(" , ".parse::<RoleSet>().unwrap_err(), RoleError::Empty);
    }

    #[test]
    fn the_protocol_roles_are_available() {
        let set: RoleSet = "s3,dav".parse().unwrap();
        assert!(set.ensure_available().is_ok());
    }

    #[test]
    fn the_hooks_role_is_available() {
        let set: RoleSet = "hooks".parse().unwrap();
        assert!(set.ensure_available().is_ok());
    }

    #[test]
    fn every_role_is_available_in_this_build() {
        let all = Role::ALL.map(Role::name).join(",");
        let set: RoleSet = all.parse().unwrap();
        assert!(set.ensure_available().is_ok());
        assert!(Role::ALL.iter().all(|r| r.ships_in().is_none()));
    }
}
