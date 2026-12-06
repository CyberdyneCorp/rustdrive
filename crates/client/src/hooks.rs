//! Upload hooks (`/v1/hooks`, `/v1/hook-bindings`, phase 5) and the tenant egress allowlist
//! (`/v1/admin/egress-allowlist`). Every call needs `rustdrive:admin`; the hook calls also
//! `drive.admin.hooks`.

use reqwest::Body;
use reqwest::Method;
use reqwest::header::CONTENT_TYPE;
use rustdrive_api_types::PageQuery;
use rustdrive_api_types::egress::EgressAllowlist;
use rustdrive_api_types::hooks::{
    CreateHookBindingRequest, HookBinding, HookBindingList, HookComponent, HookComponentList,
    HookRunList, HookTestResult, TestHookQuery, UpdateHookBindingRequest, UploadHookQuery,
};
use uuid::Uuid;

use crate::client::Client;
use crate::error::Result;

const V1: &str = "v1";
const HOOKS: &str = "hooks";
const BINDINGS: &str = "hook-bindings";

impl Client {
    /// `POST /v1/hooks` (`uploadHookComponent`): the next version of the named component.
    pub async fn upload_hook_component(
        &self,
        query: &UploadHookQuery,
        wasm: impl Into<Body>,
    ) -> Result<HookComponent> {
        let builder = self
            .request(Method::POST, &[V1, HOOKS])
            .query(query)
            .header(CONTENT_TYPE, "application/wasm")
            .body(wasm);
        self.json(builder).await
    }

    /// `GET /v1/hooks` (`listHookComponents`).
    pub async fn list_hook_components(&self, query: &PageQuery) -> Result<HookComponentList> {
        let builder = self.request(Method::GET, &[V1, HOOKS]).query(query);
        self.json(builder).await
    }

    /// `GET /v1/hooks/{id}` (`getHookComponent`).
    pub async fn get_hook_component(&self, id: Uuid) -> Result<HookComponent> {
        let id = id.to_string();
        let builder = self.request(Method::GET, &[V1, HOOKS, &id]);
        self.json(builder).await
    }

    /// `POST /v1/hooks/{id}/test` (`testHookComponent`): runs it on `sample`, commits nothing.
    pub async fn test_hook_component(
        &self,
        id: Uuid,
        query: &TestHookQuery,
        sample: impl Into<Body>,
    ) -> Result<HookTestResult> {
        let id = id.to_string();
        let builder = self
            .request(Method::POST, &[V1, HOOKS, &id, "test"])
            .query(query)
            .header(CONTENT_TYPE, "application/octet-stream")
            .body(sample);
        self.json(builder).await
    }

    /// `GET /v1/hooks/{id}/runs` (`listHookRuns`), newest first.
    pub async fn list_hook_runs(&self, id: Uuid, query: &PageQuery) -> Result<HookRunList> {
        let id = id.to_string();
        let builder = self
            .request(Method::GET, &[V1, HOOKS, &id, "runs"])
            .query(query);
        self.json(builder).await
    }

    /// `GET /v1/hook-bindings` (`listHookBindings`).
    pub async fn list_hook_bindings(&self, query: &PageQuery) -> Result<HookBindingList> {
        let builder = self.request(Method::GET, &[V1, BINDINGS]).query(query);
        self.json(builder).await
    }

    /// `POST /v1/hook-bindings` (`createHookBinding`).
    pub async fn create_hook_binding(
        &self,
        request: &CreateHookBindingRequest,
    ) -> Result<HookBinding> {
        let builder = self.request(Method::POST, &[V1, BINDINGS]).json(request);
        self.json(builder).await
    }

    /// `PATCH /v1/hook-bindings/{id}` (`updateHookBinding`).
    pub async fn update_hook_binding(
        &self,
        id: Uuid,
        request: &UpdateHookBindingRequest,
    ) -> Result<HookBinding> {
        let id = id.to_string();
        let builder = self
            .request(Method::PATCH, &[V1, BINDINGS, &id])
            .json(request);
        self.json(builder).await
    }

    /// `DELETE /v1/hook-bindings/{id}` (`deleteHookBinding`).
    pub async fn delete_hook_binding(&self, id: Uuid) -> Result<()> {
        let id = id.to_string();
        let builder = self.request(Method::DELETE, &[V1, BINDINGS, &id]);
        self.empty(builder).await.map(drop)
    }

    /// `GET /v1/admin/egress-allowlist` (`getEgressAllowlist`).
    pub async fn get_egress_allowlist(&self) -> Result<EgressAllowlist> {
        let builder = self.request(Method::GET, &[V1, "admin", "egress-allowlist"]);
        self.json(builder).await
    }

    /// `PUT /v1/admin/egress-allowlist` (`putEgressAllowlist`).
    pub async fn put_egress_allowlist(
        &self,
        allowlist: &EgressAllowlist,
    ) -> Result<EgressAllowlist> {
        let builder = self
            .request(Method::PUT, &[V1, "admin", "egress-allowlist"])
            .json(allowlist);
        self.json(builder).await
    }
}
