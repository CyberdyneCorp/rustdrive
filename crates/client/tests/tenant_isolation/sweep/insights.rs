//! AI insights called by the outsiders: tenant B consents for itself, so the calls on A's file
//! run their whole path and answer 404 like a download's; the consent an admin reads or gives
//! is their own organization's. The after-sweep snapshot shows A's consent, its use and the
//! insights that were asked for.

use super::{Attacker, Case, TenantA, admin, no_leak, not_found};
use crate::tenant_a::ai_consent;

impl Attacker {
    pub(super) async fn insights(&self, a: &TenantA) -> Vec<Case> {
        let c = &self.c;
        let consent = c.put_admin_ai(&ai_consent()).await;
        vec![
            admin(no_leak("putAdminAi", consent)),
            admin(no_leak("getAdminAi", c.get_admin_ai().await)),
            not_found("getFileInsights", "A's file", c.file_insights(a.file).await),
            not_found(
                "requestFileInsights",
                "A's file",
                c.request_file_insights(a.file).await,
            ),
            not_found(
                "deleteFileInsights",
                "A's file",
                c.delete_file_insights(a.file).await,
            ),
        ]
    }
}
