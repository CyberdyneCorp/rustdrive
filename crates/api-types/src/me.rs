//! The caller (`GET /v1/me`, phase 4b C9).

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

/// The authenticated caller exactly as the request's authorization sees it. It says nothing
/// about other users.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct Me {
    /// The identity provider's subject (`sub`).
    pub subject: String,
    /// The tenant the request runs in (the token's organization, or the one
    /// `X-Rustdrive-Tenant` selected).
    pub tenant_id: Uuid,
    /// Product roles in that tenant: `admin`, `member`, `guest`.
    pub roles: Vec<String>,
    /// Effective product permissions, such as `drive.create_shared` or `drive.admin.audit`.
    pub permissions: Vec<String>,
    /// The token's Rustdrive scopes, such as `rustdrive:read`.
    pub scopes: Vec<String>,
    /// Installation-wide permissions: `drive.operator.read` when the operator API is enabled
    /// and the caller holds it in the operator organization; empty otherwise (tui-console K11).
    #[serde(default)]
    pub install_permissions: Vec<String>,
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn install_permissions_are_camel_case_and_absent_from_older_servers() {
        let me = Me {
            subject: "op".into(),
            tenant_id: Uuid::nil(),
            roles: vec!["member".into()],
            permissions: Vec::new(),
            scopes: vec!["rustdrive:admin".into()],
            install_permissions: vec!["drive.operator.read".into()],
        };
        let wire = serde_json::to_value(&me).unwrap();
        assert_eq!(wire["installPermissions"], json!(["drive.operator.read"]));
        assert_eq!(serde_json::from_value::<Me>(wire).unwrap(), me);
        let older: Me = serde_json::from_value(json!({
            "subject": "op", "tenantId": Uuid::nil(), "roles": [], "permissions": [], "scopes": []
        }))
        .unwrap();
        assert_eq!(older.install_permissions, Vec::<String>::new());
    }
}
