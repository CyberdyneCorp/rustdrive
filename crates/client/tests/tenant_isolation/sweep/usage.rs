//! Storage usage (quotas) called by the outsiders: `getUsage` and the tenant admin's routes
//! answer the outsider's own tenant only, and a cap on one of A's users is refused (404 or 422
//! `invalid_subject`) without storing anything; the after-sweep snapshot lists A's users with
//! their caps.

use rustdrive_client::types::usage::{ListUserUsageQuery, PutCapRequest, SnapshotQuery};

use super::{Attacker, Case, Expect, admin, case, no_leak};

/// One of A's users who is no user of tenant B.
const A_USER: &str = "mallory";

impl Attacker {
    pub(super) async fn usage(&self) -> Vec<Case> {
        let c = &self.c;
        let cap = PutCapRequest { cap_bytes: 1 };
        vec![
            no_leak("getUsage", c.get_usage().await),
            admin(no_leak("getAdminUsage", c.get_admin_usage().await)),
            admin(no_leak(
                "listUserUsage",
                c.list_user_usage(&ListUserUsageQuery::default()).await,
            )),
            admin(case(
                "putUserCap",
                "A's user",
                Expect::UnknownSubject,
                c.put_user_cap(A_USER, &cap).await,
            )),
            admin(case(
                "deleteUserCap",
                "A's user",
                Expect::UnknownSubject,
                c.delete_user_cap(A_USER).await,
            )),
            admin(no_leak("refreshPlan", c.refresh_plan().await)),
            admin(no_leak(
                "listUsageSnapshots",
                c.list_usage_snapshots(&SnapshotQuery::default()).await,
            )),
        ]
    }
}
