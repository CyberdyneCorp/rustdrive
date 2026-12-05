//! Issuing, listing and revoking access keys and app passwords (tasks 1.4 to 1.6, design
//! D-4a.1, decisions C2, C4, C5 and C16 of D-4a.6).
//!
//! Filled by W2-CREDS: create (`rustdrive:write`, non-guest, a readable scope root, the secret
//! returned once, `access_key.created`), list (the caller's own, never secrets) and revoke
//! (owner or tenant admin, anyone else 404, `access_key.revoked`). Until then the
//! `/v1/access-keys` routes answer 501 and the `credentials` repository is not wired.
