//! The tenant egress allowlist (`/v1/admin/egress-allowlist`, phase 5, decision C6): the
//! hosts webhooks and hook `http-fetch` calls may reach. `rustdrive:admin` and the admin role.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

/// The allowlist, read and written whole.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct EgressAllowlist {
    /// Exact host names or `*.suffix` patterns, lowercase. `null`: every public host; `[]`:
    /// none. Private and internal addresses are refused whatever it says.
    #[schema(example = json!(["hooks.example.com", "*.example.org"]))]
    pub hosts: Option<Vec<String>>,
}
