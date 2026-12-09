//! The `mcp` role's state (phase 4b, decisions C3 and C8): the same application services as
//! the api role, a second authenticator whose tokens must carry `mcp.audience`, and the api's
//! page-token signer, so MCP cursors are the REST API's signed page tokens.

use std::sync::Arc;

use anyhow::Context as _;
use rustdrive_application::AppError;
use rustdrive_application::ports::BlobStore;
use rustdrive_application::ports::kms::KmsKeyId;
use rustdrive_application::ports::page::PageCursor;
use rustdrive_application::tenancy::TenantRouter;
use rustdrive_application::usecases::tenancy::Provisioner;
use rustdrive_domain::{TenantId, Timestamp};
use rustdrive_http::PageTokens;
use rustdrive_http::conventions::QueryBinding;
use rustdrive_mcp::{McpSettings, McpState, PageTokenSigner};
use rustdrive_postgres::Database;

use crate::config::Config;

pub fn mcp_state(
    config: &Config,
    db: &Database,
    blobs: Arc<dyn BlobStore>,
    page_tokens: PageTokens,
) -> anyhow::Result<McpState> {
    let shard = super::shard(config, db, blobs)?;
    let tenants = Provisioner::new(shard.shard_wide(), KmsKeyId(config.kms.key_id.clone()));
    let auth = super::auth::authenticator_for_audience(
        &config.identity,
        &config.mcp.audience,
        Arc::new(tenants),
    );
    Ok(McpState {
        auth,
        router: Arc::new(TenantRouter::with_shard(shard)),
        page_tokens: Arc::new(ApiPageTokens(page_tokens)),
        settings: Arc::new(settings(config)?),
    })
}

/// The role's settings; `validate_for` has checked that both URLs are present.
fn settings(config: &Config) -> anyhow::Result<McpSettings> {
    let mcp = &config.mcp;
    Ok(McpSettings {
        resource_url: mcp
            .resource_url
            .clone()
            .context("mcp.resource_url is not set")?,
        issuer: config
            .identity
            .issuer
            .clone()
            .context("identity.issuer is not set")?,
        read_chunk_bytes: mcp.read_chunk_bytes,
        read_max_file_bytes: mcp.read_max_file_bytes,
    })
}

/// The api's [`PageTokens`] behind the MCP crate's signer trait.
#[derive(Debug)]
struct ApiPageTokens(PageTokens);

fn binding(operation: &str, params: &[(&str, &str)]) -> QueryBinding {
    params
        .iter()
        .fold(QueryBinding::new(operation), |b, (name, value)| {
            b.param(name, value)
        })
}

impl PageTokenSigner for ApiPageTokens {
    fn sign(
        &self,
        tenant: TenantId,
        operation: &str,
        params: &[(&str, &str)],
        cursor: &PageCursor,
        now: Timestamp,
    ) -> Result<String, AppError> {
        self.0
            .sign(tenant, &binding(operation, params), cursor, now)
    }

    fn verify(
        &self,
        tenant: TenantId,
        operation: &str,
        params: &[(&str, &str)],
        token: &str,
        now: Timestamp,
    ) -> Result<PageCursor, AppError> {
        let binding = binding(operation, params);
        self.0.verify(tenant, &binding, token, now).map_err(|e| e.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustdrive_application::ErrorCode;

    #[test]
    fn tokens_verify_only_for_their_listing_and_tenant() {
        let signer = ApiPageTokens(PageTokens::new(&[7; 32]));
        let tenant = TenantId::from_uuid(uuid::Uuid::from_u128(1));
        let now = Timestamp::now_utc();
        let params = [("folderId", "f1")];
        let token = signer
            .sign(
                tenant,
                "mcp.list_folder",
                &params,
                &PageCursor("c".into()),
                now,
            )
            .unwrap();
        let cursor = signer.verify(tenant, "mcp.list_folder", &params, &token, now);
        assert_eq!(cursor.unwrap().0, "c");
        let other = signer.verify(
            tenant,
            "mcp.list_folder",
            &[("folderId", "f2")],
            &token,
            now,
        );
        assert_eq!(other.unwrap_err().code(), ErrorCode::InvalidRequest);
        let tenant_b = TenantId::from_uuid(uuid::Uuid::from_u128(2));
        let foreign = signer.verify(tenant_b, "mcp.list_folder", &params, &token, now);
        assert!(foreign.is_err());
    }
}
