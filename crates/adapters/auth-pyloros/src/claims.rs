//! Pyloros access-token claims and their mapping to an [`Identity`].
//!
//! Pyloros (`src/access_tokens.rs` at 7b0b5ff) puts the primary organization in `org`
//! (`{"id": ...}`), the active memberships in `orgs` (`[{"id": ...}]`), per-organization roles
//! and permissions in `org_roles` / `org_permissions` (`{"<org id>": [...]}`), and the global
//! fallbacks in `roles` / `permissions`. It omits every role claim when its role lookup failed.
//!
//! Role names arrive as `<roles client id>:<name>`. Only the configured roles client's roles
//! are accepted; anything else, and every unknown role, permission or scope, is dropped.
//! Install permissions (`drive.operator.read`, tui-console K11) are read from the same
//! permission claims; whether one counts is the authenticator's call (operator org only).

use std::collections::{BTreeMap, BTreeSet};
use std::str::FromStr;

use rustdrive_application::ports::auth::{Grants, Identity};
use rustdrive_domain::{InstallPermission, OrgId, Permission, Role, Scope, SubjectId};
use serde::Deserialize;

/// The claims Rustdrive reads. Registered claims (`exp`, `aud`, ...) are checked by the
/// verifier, not here.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct Claims {
    pub sub: String,
    #[serde(default)]
    pub org: Option<OrgRef>,
    #[serde(default)]
    pub orgs: Option<Vec<OrgRef>>,
    #[serde(default)]
    pub roles: Option<Vec<String>>,
    #[serde(default)]
    pub permissions: Option<Vec<String>>,
    #[serde(default)]
    pub org_roles: Option<BTreeMap<String, Vec<String>>>,
    #[serde(default)]
    pub org_permissions: Option<BTreeMap<String, Vec<String>>>,
    /// Space-separated scopes (RFC 8693 / RFC 9068).
    #[serde(default)]
    pub scope: Option<String>,
}

/// An organization reference: `{"id": "..."}` (other members are ignored).
#[derive(Debug, Clone, Deserialize)]
pub struct OrgRef {
    pub id: String,
}

impl Claims {
    /// Whether the token carries any role claim. `null` counts as absent, like Pyloros'
    /// userinfo does when its role lookup failed.
    pub fn has_role_claims(&self) -> bool {
        self.roles.is_some()
            || self.permissions.is_some()
            || self.org_roles.is_some()
            || self.org_permissions.is_some()
    }
}

/// Maps claims to product types for one roles client.
#[derive(Debug, Clone)]
pub struct ClaimMapper {
    /// `<roles client id>:`, the prefix every accepted role carries.
    prefix: String,
}

impl ClaimMapper {
    pub fn new(roles_client_id: &str) -> Self {
        Self {
            prefix: format!("{roles_client_id}:"),
        }
    }

    pub fn identity(&self, claims: Claims) -> Identity {
        let role_claims_present = claims.has_role_claims();
        let global_grants = (claims.roles.is_some() || claims.permissions.is_some()).then(|| {
            self.grants(
                claims.roles.as_deref().unwrap_or_default(),
                claims.permissions.as_deref().unwrap_or_default(),
            )
        });
        Identity {
            subject: SubjectId::new(claims.sub),
            primary_org: claims.org.map(|o| OrgId::new(o.id)),
            orgs: claims
                .orgs
                .unwrap_or_default()
                .into_iter()
                .map(|o| OrgId::new(o.id))
                .collect(),
            org_grants: self.org_grants(
                &claims.org_roles.unwrap_or_default(),
                &claims.org_permissions.unwrap_or_default(),
            ),
            global_grants,
            scopes: parse_scopes(claims.scope.as_deref().unwrap_or_default()),
            role_claims_present,
        }
    }

    /// `org_roles` and `org_permissions` merged per organization.
    fn org_grants(
        &self,
        roles: &BTreeMap<String, Vec<String>>,
        permissions: &BTreeMap<String, Vec<String>>,
    ) -> BTreeMap<OrgId, Grants> {
        let orgs: BTreeSet<&String> = roles.keys().chain(permissions.keys()).collect();
        orgs.into_iter()
            .map(|org| {
                let grants = self.grants(
                    roles.get(org).map_or(&[], Vec::as_slice),
                    permissions.get(org).map_or(&[], Vec::as_slice),
                );
                (OrgId::new(org.as_str()), grants)
            })
            .collect()
    }

    fn grants(&self, roles: &[String], permissions: &[String]) -> Grants {
        Grants {
            roles: roles.iter().filter_map(|r| self.role(r)).collect(),
            permissions: permissions
                .iter()
                .filter_map(|p| self.permission(p))
                .collect(),
            install: permissions
                .iter()
                .filter_map(|p| self.install_permission(p))
                .collect(),
        }
    }

    /// `<roles client id>:<name>` → the product role `<name>`; anything else is dropped.
    pub fn role(&self, wire: &str) -> Option<Role> {
        wire.strip_prefix(&self.prefix)
            .and_then(|name| Role::from_str(name).ok())
    }

    /// A permission name, bare (`drive.admin.audit`) or with the roles-client prefix. Names
    /// another client defines (any other `<client>:` prefix) are dropped.
    pub fn permission(&self, wire: &str) -> Option<Permission> {
        let name = wire.strip_prefix(&self.prefix).unwrap_or(wire);
        Permission::from_str(name).ok()
    }

    /// An install permission name, read like [`Self::permission`]. No role implies one.
    pub fn install_permission(&self, wire: &str) -> Option<InstallPermission> {
        let name = wire.strip_prefix(&self.prefix).unwrap_or(wire);
        InstallPermission::from_str(name).ok()
    }
}

fn parse_scopes(scope: &str) -> BTreeSet<Scope> {
    scope
        .split_ascii_whitespace()
        .filter_map(|s| Scope::from_str(s).ok())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn mapper() -> ClaimMapper {
        ClaimMapper::new("cyb_roles")
    }

    fn claims(value: serde_json::Value) -> Claims {
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn roles_from_the_roles_client_map_to_product_roles() {
        let m = mapper();
        assert_eq!(m.role("cyb_roles:member"), Some(Role::Member));
        assert_eq!(m.role("cyb_roles:admin"), Some(Role::Admin));
        assert_eq!(m.role("cyb_roles:guest"), Some(Role::Guest));
    }

    #[test]
    fn roles_from_other_clients_or_unknown_names_are_dropped() {
        let m = mapper();
        assert_eq!(m.role("cyb_other:admin"), None);
        assert_eq!(m.role("admin"), None, "no prefix");
        assert_eq!(m.role("rustdrive:admin"), None, "not the roles client");
        assert_eq!(m.role("cyb_roles:owner"), None, "unknown role");
        assert_eq!(
            m.role("cyb_roles_x:admin"),
            None,
            "prefix must end at the colon"
        );
    }

    #[test]
    fn permissions_are_read_bare_or_with_the_roles_client_prefix() {
        let m = mapper();
        assert_eq!(
            m.permission("drive.admin.audit"),
            Some(Permission::AdminAudit)
        );
        assert_eq!(
            m.permission("cyb_roles:drive.create_shared"),
            Some(Permission::CreateSharedDrive)
        );
        assert_eq!(m.permission("cyb_other:drive.admin.keys"), None);
        assert_eq!(m.permission("drive.unknown"), None);
    }

    #[test]
    fn install_permissions_are_read_like_permissions_and_never_from_roles() {
        let m = mapper();
        let op = Some(InstallPermission::OperatorRead);
        assert_eq!(m.install_permission("drive.operator.read"), op);
        assert_eq!(m.install_permission("cyb_roles:drive.operator.read"), op);
        assert_eq!(m.install_permission("cyb_other:drive.operator.read"), None);
        assert_eq!(m.install_permission("drive.operator.write"), None);
        assert_eq!(
            m.permission("drive.operator.read"),
            None,
            "no product permission"
        );
        let id = m.identity(claims(json!({
            "sub": "u1",
            "org": {"id": "o1"},
            "orgs": [{"id": "o1"}],
            "roles": ["cyb_roles:admin"],
            "permissions": [],
            "org_roles": {"o1": ["cyb_roles:admin"]},
            "org_permissions": {"o2": ["drive.operator.read"]},
        })));
        assert!(
            id.org_grants[&OrgId::new("o1")].install.is_empty(),
            "admin role"
        );
        assert!(id.global_grants.unwrap().install.is_empty());
        assert_eq!(
            id.org_grants[&OrgId::new("o2")].install,
            [InstallPermission::OperatorRead].into()
        );
    }

    #[test]
    fn a_full_pyloros_token_maps_to_an_identity() {
        let id = mapper().identity(claims(json!({
            "sub": "u1",
            "org": {"id": "o1", "name": "Acme"},
            "orgs": [{"id": "o1"}, {"id": "o2"}],
            "roles": [],
            "permissions": [],
            "org_roles": {"o1": ["cyb_roles:member"], "o2": ["cyb_roles:admin", "cyb_other:guest"]},
            "org_permissions": {"o1": ["drive.admin.jobs"], "o3": ["drive.admin.keys"]},
            "scope": "openid rustdrive:read rustdrive:write profile",
        })));
        assert_eq!(id.subject, SubjectId::new("u1"));
        assert_eq!(id.primary_org, Some(OrgId::new("o1")));
        assert_eq!(id.orgs, [OrgId::new("o1"), OrgId::new("o2")].into());
        assert_eq!(id.scopes, [Scope::Read, Scope::Write].into());
        assert!(id.role_claims_present);
        let o1 = &id.org_grants[&OrgId::new("o1")];
        assert_eq!(o1.roles, [Role::Member].into());
        assert_eq!(o1.permissions, [Permission::AdminJobs].into());
        assert_eq!(id.org_grants[&OrgId::new("o2")].roles, [Role::Admin].into());
        assert_eq!(
            id.org_grants[&OrgId::new("o3")].permissions,
            [Permission::AdminKeys].into()
        );
        assert_eq!(id.global_grants, Some(Grants::default()));
    }

    #[test]
    fn absent_or_null_role_claims_are_reported_absent() {
        let id = mapper().identity(claims(json!({"sub": "u1", "org": {"id": "o1"}})));
        assert!(!id.role_claims_present);
        assert_eq!(id.global_grants, None);
        let id = mapper().identity(claims(json!({
            "sub": "u1", "roles": null, "org_roles": null,
        })));
        assert!(!id.role_claims_present);
    }

    #[test]
    fn empty_role_claims_are_present() {
        let id = mapper().identity(claims(json!({"sub": "u1", "org_roles": {}})));
        assert!(id.role_claims_present);
        assert!(id.org_grants.is_empty());
        assert_eq!(id.global_grants, None);
    }

    #[test]
    fn global_roles_are_mapped_like_org_roles() {
        let id = mapper().identity(claims(json!({
            "sub": "u1", "roles": ["cyb_roles:guest", "cyb_other:admin"],
        })));
        assert_eq!(id.global_grants.unwrap().roles, [Role::Guest].into());
    }
}
