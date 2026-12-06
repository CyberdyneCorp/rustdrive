//! The tenant egress allowlist (`/v1/admin/egress-allowlist`, phase 5, decision C6): the
//! hosts webhooks and hook `http-fetch` calls may reach. `rustdrive:admin` and the admin role.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

/// The allowlist, read and written whole.
// `hosts` is required even though it is nullable, and unknown fields are refused: a missing or
// misspelled field must be a 400, not a silent `null` that opens egress to every public host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EgressAllowlist {
    /// Exact host names or `*.suffix` patterns, lowercase. `null`: every public host; `[]`:
    /// none. Private and internal addresses are refused whatever it says.
    #[schema(required = true, example = json!(["hooks.example.com", "*.example.org"]))]
    #[serde(deserialize_with = "Option::deserialize")]
    pub hosts: Option<Vec<String>>,
}
