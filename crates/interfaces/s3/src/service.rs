//! The gateway: the full `impl S3`, each supported operation delegating to its area's module
//! (decision C17 of D-4a.6), the axum router and the `AppError` to S3 error mapping.
//!
//! Streams fill the module functions; this file only changes if an operation is added to the
//! supported set.

use std::fmt;
use std::ops::Deref;
use std::sync::Arc;

use async_trait::async_trait;
use axum::Router;
use axum::body::Body;
use axum::extract::Request;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use rustdrive_application::credentials::Principal;
use rustdrive_application::ports::CredentialAuthenticator;
use rustdrive_application::tenancy::{TenantRouter, TenantServices};
use rustdrive_application::{AppError, ErrorCode, Services};
use s3s::config::{S3Config, StaticConfigProvider};
use s3s::dto::{
    AbortMultipartUploadInput, AbortMultipartUploadOutput, CompleteMultipartUploadInput,
    CompleteMultipartUploadOutput, CopyObjectInput, CopyObjectOutput, CreateMultipartUploadInput,
    CreateMultipartUploadOutput, DeleteObjectInput, DeleteObjectOutput, DeleteObjectTaggingInput,
    DeleteObjectTaggingOutput, DeleteObjectsInput, DeleteObjectsOutput, GetBucketLocationInput,
    GetBucketLocationOutput, GetObjectInput, GetObjectOutput, GetObjectTaggingInput,
    GetObjectTaggingOutput, HeadBucketInput, HeadBucketOutput, HeadObjectInput, HeadObjectOutput,
    ListBucketsInput, ListBucketsOutput, ListMultipartUploadsInput, ListMultipartUploadsOutput,
    ListObjectsInput, ListObjectsOutput, ListObjectsV2Input, ListObjectsV2Output, ListPartsInput,
    ListPartsOutput, PutObjectInput, PutObjectOutput, PutObjectTaggingInput,
    PutObjectTaggingOutput, UploadPartCopyInput, UploadPartCopyOutput, UploadPartInput,
    UploadPartOutput,
};
use s3s::service::S3ServiceBuilder;
use s3s::{S3, S3Error, S3ErrorCode, S3Request, S3Response, S3Result};
use tower::ServiceExt;

use crate::{auth, buckets, list, multipart, read, tagging, write};

/// The `s3.*` settings the gateway needs (config C18).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct S3Settings {
    /// Returned by `GetBucketLocation`; signatures for another region are refused (`s3.region`).
    pub region: String,
    /// How long a multipart upload may stay incomplete (`s3.multipart_expiry_hours`).
    pub multipart_expiry: std::time::Duration,
}

impl Default for S3Settings {
    /// The configuration's defaults: `us-east-1`, 168 hours.
    fn default() -> Self {
        Self {
            region: "us-east-1".into(),
            multipart_expiry: std::time::Duration::from_hours(168),
        }
    }
}

/// The S3 operations over the application core. It holds the tenant router, not a `Services`:
/// an operation reaches the use cases through [`S3Gateway::route`] once its caller is known
/// (phase 8, decision T4).
#[derive(Clone)]
pub struct S3Gateway {
    pub(crate) router: Arc<TenantRouter>,
    pub(crate) credentials: Arc<dyn CredentialAuthenticator>,
    pub(crate) settings: S3Settings,
    /// Signs `ListObjectsV2` continuation tokens.
    pub(crate) tokens: list::ContinuationTokens,
    /// The client address of a request, from its peer and headers (`api.trusted_proxies`).
    pub(crate) client_ip: Option<auth::ClientIpResolver>,
}

impl fmt::Debug for S3Gateway {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("S3Gateway")
            .field("credentials", &self.credentials)
            .field("settings", &self.settings)
            .finish_non_exhaustive()
    }
}

impl S3Gateway {
    pub fn new(
        router: Arc<TenantRouter>,
        credentials: Arc<dyn CredentialAuthenticator>,
        settings: S3Settings,
    ) -> Self {
        Self {
            router,
            credentials,
            settings,
            tokens: list::ContinuationTokens::ephemeral(),
            client_ip: None,
        }
    }

    /// Signs continuation tokens with `key` (`api.signing_key`), so every node accepts every
    /// node's tokens. Without it a random per-process key is used.
    #[must_use]
    pub fn with_signing_key(mut self, key: &[u8]) -> Self {
        self.tokens = list::ContinuationTokens::new(key);
        self
    }

    /// Resolves each request's client address with `resolve` (the API's `client_ip` rule over
    /// `api.trusted_proxies`). Without it the connection's peer is the client.
    #[must_use]
    pub fn with_client_ip(mut self, resolve: auth::ClientIpResolver) -> Self {
        self.client_ip = Some(resolve);
        self
    }

    /// The gateway for `principal`'s request: the services of the shard holding its tenant
    /// (`503 ServiceUnavailable` when that shard cannot be reached).
    pub async fn route(&self, principal: &Principal) -> S3Result<Routed<'_>> {
        let services = self.router.services(principal.ctx.tenant).await;
        let services = services.map_err(|err| s3_error(&err))?;
        Ok(Routed {
            gateway: self,
            services,
        })
    }

    pub fn settings(&self) -> &S3Settings {
        &self.settings
    }
}

/// The gateway of one routed request: the gateway's settings, and the use cases of the shard
/// that holds the caller's tenant.
#[derive(Debug)]
pub struct Routed<'a> {
    gateway: &'a S3Gateway,
    services: TenantServices,
}

impl Routed<'_> {
    /// The use cases of the caller's shard.
    pub fn services(&self) -> &Services {
        &self.services
    }

    /// The use cases of the caller's shard, for work that outlives the operation.
    pub fn tenant_services(&self) -> TenantServices {
        self.services.clone()
    }
}

impl Deref for Routed<'_> {
    type Target = S3Gateway;

    fn deref(&self) -> &S3Gateway {
        self.gateway
    }
}

/// The router serving `gateway` on every path: anonymous requests are refused with
/// `403 AccessDenied`, signed ones are verified through [`auth::CredentialAuth`] for
/// `s3.region`, and a `SignatureDoesNotMatch` answer is reported to the authenticator.
pub fn router(gateway: S3Gateway) -> Router {
    let credentials = gateway.credentials.clone();
    let client_ip = gateway.client_ip.clone();
    let config = s3s_config(&gateway.settings);
    let mut builder = S3ServiceBuilder::new(gateway);
    builder.set_auth(auth::CredentialAuth::new(credentials.clone()));
    builder.set_config(Arc::new(StaticConfigProvider::new(Arc::new(config))));
    let service = builder.build();
    Router::new().fallback(move |req: Request| {
        let service = service.clone();
        let credentials = credentials.clone();
        let info = auth::RequestInfo::of(&req, client_ip.as_ref());
        let stamp = info.clone();
        let serve = async move {
            let key_id = auth::signing_key_id(&req);
            let res = match service.oneshot(req).await {
                Ok(res) => res.map(Body::new),
                Err(err) => {
                    tracing::error!(error = ?err, "s3 request failed outside the protocol");
                    return StatusCode::INTERNAL_SERVER_ERROR.into_response();
                }
            };
            auth::report_signature_failure(credentials.as_ref(), key_id, res).await
        };
        async move { stamp.stamp(info.scope(serve).await) }
    })
}

/// The longest a presigned URL may stay valid (`X-Amz-Expires`), as S3 allows: seven days. A
/// presigned URL is checked like a signed header on every request, so revoking or expiring its
/// key, or narrowing its scope, takes effect on the URL's next use.
pub const PRESIGNED_URL_MAX_EXPIRES_SECS: u32 = 7 * 24 * 60 * 60;

/// The s3s settings: signatures must name `s3.region`, and presigned URLs may not outlive
/// [`PRESIGNED_URL_MAX_EXPIRES_SECS`]. Configuration validation refuses a region s3s cannot
/// parse; one that still gets here leaves the region unchecked, and is logged.
fn s3s_config(settings: &S3Settings) -> S3Config {
    let mut config = S3Config::default();
    config.presigned_url_max_expires_secs = PRESIGNED_URL_MAX_EXPIRES_SECS;
    config.expected_region = settings.region.parse().ok();
    if config.expected_region.is_none() {
        tracing::warn!(region = %settings.region, "s3.region is not a valid region name");
    }
    config
}

/// The S3 error for a use-case error. A missing node is `NoSuchKey`; bucket lookups map
/// `not_found` to `NoSuchBucket` themselves. Authorization never fails open: an unavailable
/// dependency is `503 ServiceUnavailable`, never a denial or a success.
pub fn s3_error(err: &AppError) -> S3Error {
    use ErrorCode as C;
    let code = match err.code() {
        // No S3 path asks for a thumbnail (TH14) or insights (AI18); mapped for completeness,
        // like the other AI codes below.
        C::NotFound
        | C::Quarantined
        | C::ContentDestroyed
        | C::NoThumbnail
        | C::AiOff
        | C::NoInsights => S3ErrorCode::NoSuchKey,
        C::Unauthenticated | C::PasswordRequired => S3ErrorCode::InvalidAccessKeyId,
        // A rejecting upload hook's reason is the message (decision C13 of phase 5).
        // S3 answers `AccessDenied` for a locked object too (retention R20).
        C::Forbidden | C::InsufficientScope | C::MissingOrg | C::HookRejected | C::Retained => {
            S3ErrorCode::AccessDenied
        }
        C::PreconditionFailed => S3ErrorCode::PreconditionFailed,
        C::RangeNotSatisfiable => S3ErrorCode::InvalidRange,
        C::PayloadTooLarge => S3ErrorCode::EntityTooLarge,
        C::RateLimited | C::AiLimit => S3ErrorCode::SlowDown,
        C::Unavailable
        | C::RoleClaimsMissing
        | C::TenantMoving
        | C::ShardUnavailable
        | C::TenantNotHere => S3ErrorCode::ServiceUnavailable,
        C::NotImplemented => S3ErrorCode::NotImplemented,
        C::NameConflict
        | C::Cycle
        | C::Conflict
        | C::OffsetMismatch
        | C::LastOwner
        | C::ConfirmationInvalid
        | C::AiNotAllowed
        | C::SlugTaken => S3ErrorCode::OperationAborted,
        // No phase-6 path reaches S3 (decision C25); mapped for completeness.
        C::InsufficientCredits => S3ErrorCode::AccessDenied,
        C::QuotaExceeded => return quota_exceeded(err),
        C::Locked => return locked(),
        C::InvalidRequest
        | C::UnsupportedMediaType
        | C::DepthLimit
        | C::IdempotencyMismatch
        | C::InvalidRoleForSubject
        | C::InvalidSubject
        | C::InvalidQuery
        | C::SchemaViolation
        | C::InvalidAnchor
        | C::InvalidMention
        | C::EgressBlocked
        | C::InvalidComponent
        | C::CursorExpired
        | C::LinkGone => S3ErrorCode::InvalidArgument,
        C::Internal | C::Integrity => S3ErrorCode::InternalError,
    };
    if code == S3ErrorCode::InternalError {
        // Internal details stay in the log.
        tracing::error!(error = %err, "s3 operation failed");
        return S3Error::new(code);
    }
    S3Error::with_message(code, err.detail().to_owned())
}

/// A storage quota refusal (quotas Q16): `403 QuotaExceeded`, as Ceph RGW answers it. S3 has
/// no standard quota error; a 4xx is what matters, since S3 clients retry a 5xx (re-sending
/// the whole body), and `QuotaExceeded` is a code S3 tools already print meaningfully. The
/// message names the scope and the free bytes.
fn quota_exceeded(err: &AppError) -> S3Error {
    rustdrive_application::quota::metrics::count_refusal("s3", err);
    let code = S3ErrorCode::Custom("QuotaExceeded".into());
    let mut s3 = S3Error::with_message(code, err.detail().to_owned());
    s3.set_status_code(StatusCode::FORBIDDEN);
    s3
}

/// S3 has no lock error; WebDAV's `423 Locked` is kept so clients see why (decision C14).
fn locked() -> S3Error {
    let mut err = S3Error::with_message(
        S3ErrorCode::Custom("Locked".into()),
        "the object is locked by another user",
    );
    err.set_status_code(StatusCode::LOCKED);
    err
}

#[async_trait]
impl S3 for S3Gateway {
    async fn list_buckets(
        &self,
        req: S3Request<ListBucketsInput>,
    ) -> S3Result<S3Response<ListBucketsOutput>> {
        buckets::list_buckets(self, req).await
    }

    async fn head_bucket(
        &self,
        req: S3Request<HeadBucketInput>,
    ) -> S3Result<S3Response<HeadBucketOutput>> {
        buckets::head_bucket(self, req).await
    }

    async fn get_bucket_location(
        &self,
        req: S3Request<GetBucketLocationInput>,
    ) -> S3Result<S3Response<GetBucketLocationOutput>> {
        buckets::get_bucket_location(self, req).await
    }

    async fn list_objects(
        &self,
        req: S3Request<ListObjectsInput>,
    ) -> S3Result<S3Response<ListObjectsOutput>> {
        list::list_objects(self, req).await
    }

    async fn list_objects_v2(
        &self,
        req: S3Request<ListObjectsV2Input>,
    ) -> S3Result<S3Response<ListObjectsV2Output>> {
        list::list_objects_v2(self, req).await
    }

    async fn get_object(
        &self,
        req: S3Request<GetObjectInput>,
    ) -> S3Result<S3Response<GetObjectOutput>> {
        read::get_object(self, req).await
    }

    async fn head_object(
        &self,
        req: S3Request<HeadObjectInput>,
    ) -> S3Result<S3Response<HeadObjectOutput>> {
        read::head_object(self, req).await
    }

    async fn put_object(
        &self,
        req: S3Request<PutObjectInput>,
    ) -> S3Result<S3Response<PutObjectOutput>> {
        write::put_object(self, req).await
    }

    async fn copy_object(
        &self,
        req: S3Request<CopyObjectInput>,
    ) -> S3Result<S3Response<CopyObjectOutput>> {
        write::copy_object(self, req).await
    }

    async fn delete_object(
        &self,
        req: S3Request<DeleteObjectInput>,
    ) -> S3Result<S3Response<DeleteObjectOutput>> {
        write::delete_object(self, req).await
    }

    async fn delete_objects(
        &self,
        req: S3Request<DeleteObjectsInput>,
    ) -> S3Result<S3Response<DeleteObjectsOutput>> {
        write::delete_objects(self, req).await
    }

    async fn create_multipart_upload(
        &self,
        req: S3Request<CreateMultipartUploadInput>,
    ) -> S3Result<S3Response<CreateMultipartUploadOutput>> {
        multipart::create_multipart_upload(self, req).await
    }

    async fn upload_part(
        &self,
        req: S3Request<UploadPartInput>,
    ) -> S3Result<S3Response<UploadPartOutput>> {
        multipart::upload_part(self, req).await
    }

    async fn upload_part_copy(
        &self,
        req: S3Request<UploadPartCopyInput>,
    ) -> S3Result<S3Response<UploadPartCopyOutput>> {
        multipart::upload_part_copy(self, req).await
    }

    async fn complete_multipart_upload(
        &self,
        req: S3Request<CompleteMultipartUploadInput>,
    ) -> S3Result<S3Response<CompleteMultipartUploadOutput>> {
        multipart::complete_multipart_upload(self, req).await
    }

    async fn abort_multipart_upload(
        &self,
        req: S3Request<AbortMultipartUploadInput>,
    ) -> S3Result<S3Response<AbortMultipartUploadOutput>> {
        multipart::abort_multipart_upload(self, req).await
    }

    async fn list_parts(
        &self,
        req: S3Request<ListPartsInput>,
    ) -> S3Result<S3Response<ListPartsOutput>> {
        multipart::list_parts(self, req).await
    }

    async fn list_multipart_uploads(
        &self,
        req: S3Request<ListMultipartUploadsInput>,
    ) -> S3Result<S3Response<ListMultipartUploadsOutput>> {
        multipart::list_multipart_uploads(self, req).await
    }

    async fn get_object_tagging(
        &self,
        req: S3Request<GetObjectTaggingInput>,
    ) -> S3Result<S3Response<GetObjectTaggingOutput>> {
        tagging::get_object_tagging(self, req).await
    }

    async fn put_object_tagging(
        &self,
        req: S3Request<PutObjectTaggingInput>,
    ) -> S3Result<S3Response<PutObjectTaggingOutput>> {
        tagging::put_object_tagging(self, req).await
    }

    async fn delete_object_tagging(
        &self,
        req: S3Request<DeleteObjectTaggingInput>,
    ) -> S3Result<S3Response<DeleteObjectTaggingOutput>> {
        tagging::delete_object_tagging(self, req).await
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn use_case_errors_map_to_s3_codes_and_never_fail_open() {
        let cases = [
            (AppError::not_found(), S3ErrorCode::NoSuchKey),
            (AppError::forbidden("no"), S3ErrorCode::AccessDenied),
            (AppError::retained(), S3ErrorCode::AccessDenied),
            (AppError::no_thumbnail(), S3ErrorCode::NoSuchKey),
            (
                AppError::new(ErrorCode::Unavailable, "authz down"),
                S3ErrorCode::ServiceUnavailable,
            ),
            (
                AppError::rate_limited(Duration::from_secs(1)),
                S3ErrorCode::SlowDown,
            ),
            (AppError::not_implemented("x"), S3ErrorCode::NotImplemented),
            // Phase 8: a moving tenant or an unreachable shard is never a denial.
            (AppError::tenant_moving(), S3ErrorCode::ServiceUnavailable),
            (
                AppError::shard_unavailable(),
                S3ErrorCode::ServiceUnavailable,
            ),
            (AppError::tenant_not_here(), S3ErrorCode::ServiceUnavailable),
            (
                AppError::new(ErrorCode::InvalidRequest, "bad"),
                S3ErrorCode::InvalidArgument,
            ),
        ];
        for (err, code) in cases {
            assert_eq!(*s3_error(&err).code(), code, "{err}");
        }
    }

    #[test]
    fn locked_keeps_its_423() {
        let err = s3_error(&AppError::locked());
        assert_eq!(err.status_code(), Some(StatusCode::LOCKED));
    }

    #[test]
    fn internal_details_are_not_sent() {
        let err = s3_error(&AppError::new(ErrorCode::Internal, "db password=x"));
        assert_eq!(*err.code(), S3ErrorCode::InternalError);
        assert!(err.message().is_none_or(|m| !m.contains("password")));
    }
}
