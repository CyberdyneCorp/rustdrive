//! The phase-2 operations that are still contract stubs (no client method yet), called raw with
//! tenant A's IDs. Each answers [`Expect::Pending`] until its stream lands; that stream turns
//! its cases into client calls with the real expectation (`NotFound` for A's nodes, links,
//! requests and groups; `NoLeak` for `listSharedWithMe` and `listGroups`).

use reqwest::Method;
use uuid::Uuid;

use super::{Attacker, Case, Expect, admin, case};
use crate::tenant_a::TenantA;
use rustdrive_client::Result;

/// A well-formed public token that resolves to nothing (32 bytes, base64url).
const UNKNOWN_TOKEN: &str = "KioqKioqKioqKioqKioqKioqKioqKioqKioqKioqKio";

impl Attacker {
    /// `method path` with an optional JSON body, raw.
    async fn call(&self, method: Method, path: &str, json: Option<&str>) -> Result<String> {
        let mut request = self.http.request(method, format!("{}{path}", self.base));
        if let Some(body) = json {
            request = request
                .header("content-type", "application/json")
                .body(body.to_owned());
        }
        self.send(request).await
    }

    async fn stub(&self, op: &'static str, method: Method, path: &str, json: Option<&str>) -> Case {
        case(
            op,
            "pending stub",
            Expect::Pending,
            self.call(method, path, json).await,
        )
    }

    pub(super) async fn pending(&self, a: &TenantA) -> Vec<Case> {
        let mut cases = self.pending_sharing(a).await;
        cases.extend(self.pending_links(a).await);
        cases.extend(self.pending_requests(a).await);
        cases.extend(self.pending_groups().await);
        cases
    }

    async fn pending_sharing(&self, a: &TenantA) -> Vec<Case> {
        let file = format!("/v1/files/{}", a.file);
        let grant = format!("{file}/permissions/{}", Uuid::now_v7());
        let to_self = format!(
            r#"{{"subject":{{"type":"user","id":"{}"}},"role":"owner"}}"#,
            self.subject
        );
        let transfer = format!(r#"{{"newOwner":"{}"}}"#, self.subject);
        vec![
            self.stub(
                "listPermissions",
                Method::GET,
                &format!("{file}/permissions"),
                None,
            )
            .await,
            self.stub(
                "createPermission",
                Method::POST,
                &format!("{file}/permissions"),
                Some(&to_self),
            )
            .await,
            self.stub(
                "updatePermission",
                Method::PATCH,
                &grant,
                Some(r#"{"role":"owner"}"#),
            )
            .await,
            self.stub("deletePermission", Method::DELETE, &grant, None)
                .await,
            self.stub(
                "transferOwnership",
                Method::POST,
                &format!("{file}/transfer-ownership"),
                Some(&transfer),
            )
            .await,
            self.stub("listSharedWithMe", Method::GET, "/v1/shared-with-me", None)
                .await,
        ]
    }

    async fn pending_links(&self, a: &TenantA) -> Vec<Case> {
        let links = format!("/v1/files/{}/links", a.file);
        vec![
            self.stub("listLinks", Method::GET, &links, None).await,
            self.stub(
                "createLink",
                Method::POST,
                &links,
                Some(r#"{"role":"edit"}"#),
            )
            .await,
            self.stub(
                "revokeLink",
                Method::DELETE,
                &format!("/v1/links/{}", Uuid::now_v7()),
                None,
            )
            .await,
            self.stub(
                "openLink",
                Method::GET,
                &format!("/v1/s/{UNKNOWN_TOKEN}"),
                None,
            )
            .await,
            self.stub(
                "downloadLinkContent",
                Method::GET,
                &format!("/v1/s/{UNKNOWN_TOKEN}/content"),
                None,
            )
            .await,
        ]
    }

    async fn pending_requests(&self, a: &TenantA) -> Vec<Case> {
        let requests = format!("/v1/folders/{}/requests", a.folder);
        let request = format!("/v1/requests/{}", Uuid::now_v7());
        let upload = format!("/v1/r/{UNKNOWN_TOKEN}/uploads?name=probe.txt&uploaderName=x");
        vec![
            self.stub("listFileRequests", Method::GET, &requests, None)
                .await,
            self.stub(
                "createFileRequest",
                Method::POST,
                &requests,
                Some(r#"{"title":"probe"}"#),
            )
            .await,
            self.stub("updateFileRequest", Method::PATCH, &request, Some("{}"))
                .await,
            self.stub("deleteFileRequest", Method::DELETE, &request, None)
                .await,
            self.stub(
                "openFileRequest",
                Method::GET,
                &format!("/v1/r/{UNKNOWN_TOKEN}"),
                None,
            )
            .await,
            self.stub("uploadToFileRequest", Method::POST, &upload, None)
                .await,
        ]
    }

    async fn pending_groups(&self) -> Vec<Case> {
        let group = format!("/v1/admin/groups/{}", Uuid::now_v7());
        let member = format!("{group}/members/{}", self.subject);
        vec![
            admin(
                self.stub("listGroups", Method::GET, "/v1/admin/groups", None)
                    .await,
            ),
            admin(
                self.stub(
                    "createGroup",
                    Method::POST,
                    "/v1/admin/groups",
                    Some(r#"{"name":"probe"}"#),
                )
                .await,
            ),
            admin(self.stub("deleteGroup", Method::DELETE, &group, None).await),
            admin(
                self.stub(
                    "listGroupMembers",
                    Method::GET,
                    &format!("{group}/members"),
                    None,
                )
                .await,
            ),
            admin(
                self.stub("putGroupMember", Method::PUT, &member, None)
                    .await,
            ),
            admin(
                self.stub("removeGroupMember", Method::DELETE, &member, None)
                    .await,
            ),
        ]
    }
}
