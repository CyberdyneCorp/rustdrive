//! `ListObjectsV2` (task 2.2, decision C7 of D-4a.6): prefix, `delimiter=/`, `max-keys`,
//! `continuation-token` and `start-after` over `ObjectKeyIndex`, in key order, with each page
//! filtered through `AuthzPort::readable_nodes` and trashed nodes hidden
//! (`usecases::object_paths::list_objects`). `ListObjects` (version 1) is the same listing
//! paged by `marker`.
//!
//! A continuation token is the last listed key, signed with `api.signing_key` and bound to the
//! tenant, bucket, prefix and delimiter, so a token only continues the listing that issued it.
//! `encoding-type=url` percent-encodes the keys and prefixes of the answer (aws-cli asks for
//! it). Delimiters other than `/` are refused: keys are paths.
//!
//! Owned by W2-S3-READ.

use std::fmt::{self, Write as _};
use std::sync::Arc;

use hmac::{Hmac, KeyInit, Mac};
use rustdrive_application::usecases::object_paths::{
    self, Bucket, ListObjects, ListedObject, ObjectListing,
};
use rustdrive_domain::TenantId;
use s3s::dto::{
    CommonPrefix, EncodingType, ListObjectsInput, ListObjectsOutput, ListObjectsV2Input,
    ListObjectsV2Output, Object, ObjectStorageClass,
};
use s3s::{S3Error, S3ErrorCode, S3Request, S3Response, S3Result, s3_error};
use sha2::Sha256;

use crate::auth::principal;
use crate::buckets::resolve;
use crate::read::{etag, last_modified};
use crate::service::{S3Gateway, s3_error};

type HmacSha256 = Hmac<Sha256>;

const LABEL: &[u8] = b"rustdrive/v1/s3-continuation";
const TAG_LEN: usize = 16;

/// Signs and verifies continuation tokens.
#[derive(Clone)]
pub struct ContinuationTokens {
    mac: Arc<HmacSha256>,
}

impl fmt::Debug for ContinuationTokens {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ContinuationTokens").finish_non_exhaustive()
    }
}

/// What a token continues: the tenant and the listing's parameters.
#[derive(Debug, Clone, Copy)]
pub struct TokenBinding<'a> {
    pub tenant: TenantId,
    pub bucket: &'a str,
    pub prefix: &'a str,
    pub delimiter: bool,
}

impl ContinuationTokens {
    pub fn new(key: &[u8]) -> Self {
        let mac = <HmacSha256 as KeyInit>::new_from_slice(key).expect("HMAC accepts any key");
        Self { mac: Arc::new(mac) }
    }

    /// Tokens under a random key: they verify only on this process (tests, one dev node).
    pub fn ephemeral() -> Self {
        let mut key = Vec::with_capacity(32);
        key.extend_from_slice(uuid::Uuid::new_v4().as_bytes());
        key.extend_from_slice(uuid::Uuid::new_v4().as_bytes());
        Self::new(&key)
    }

    /// The token continuing `binding` after `last_key`.
    pub fn sign(&self, binding: TokenBinding<'_>, last_key: &str) -> String {
        let tag = self.tag(binding, last_key);
        format!("{}.{}", hex::encode(last_key), hex::encode(tag))
    }

    /// The key inside `token`, if this key signed it for `binding`.
    pub fn verify(&self, binding: TokenBinding<'_>, token: &str) -> Option<String> {
        let (key, tag) = token.split_once('.')?;
        let key = String::from_utf8(hex::decode(key).ok()?).ok()?;
        let tag = hex::decode(tag).ok()?;
        let verified = tag.len() == TAG_LEN
            && self
                .mac_for(binding, &key)
                .verify_truncated_left(&tag)
                .is_ok();
        verified.then_some(key)
    }

    fn tag(&self, binding: TokenBinding<'_>, last_key: &str) -> Vec<u8> {
        let bytes = self.mac_for(binding, last_key).finalize().into_bytes();
        bytes[..TAG_LEN].to_vec()
    }

    fn mac_for(&self, binding: TokenBinding<'_>, last_key: &str) -> HmacSha256 {
        let mut mac = (*self.mac).clone();
        mac.update(LABEL);
        mac.update(binding.tenant.as_uuid().as_bytes());
        for part in [binding.bucket, binding.prefix, last_key] {
            mac.update(&(part.len() as u64).to_be_bytes());
            mac.update(part.as_bytes());
        }
        mac.update(&[u8::from(binding.delimiter)]);
        mac
    }
}

pub async fn list_objects_v2(
    gateway: &S3Gateway,
    req: S3Request<ListObjectsV2Input>,
) -> S3Result<S3Response<ListObjectsV2Output>> {
    let principal = principal(gateway, &req).await?;
    let gateway = &gateway.route(&principal).await?;
    let input = req.input;
    let delimiter = delimiter(input.delimiter.as_deref())?;
    let max_keys = max_keys(input.max_keys)?;
    let prefix = input.prefix.clone().unwrap_or_default();
    let services = gateway.services();
    let bucket = resolve(services, &principal, &input.bucket).await?;
    let binding = TokenBinding {
        tenant: principal.ctx.tenant,
        bucket: &input.bucket,
        prefix: &prefix,
        delimiter,
    };
    let after = match input
        .continuation_token
        .as_deref()
        .filter(|t| !t.is_empty())
    {
        Some(token) => Some(
            gateway
                .tokens
                .verify(binding, token)
                .ok_or_else(bad_token)?,
        ),
        None => input.start_after.clone().filter(|s| !s.is_empty()),
    };
    let query = ListObjects {
        prefix: prefix.clone(),
        delimiter,
        after,
        max_keys,
    };
    let listing = object_paths::list_objects(services, &principal, &bucket, query)
        .await
        .map_err(|err| s3_error(&err))?;
    let next = listing
        .next_after
        .as_deref()
        .map(|key| gateway.tokens.sign(binding, key));
    let output = Output {
        bucket: &bucket,
        input: &input,
        max_keys,
        url: is_url(input.encoding_type.as_ref()),
    };
    Ok(S3Response::new(output.build(&listing, next)))
}

/// `ListObjects` (version 1), which rclone, s3fs and the s3-tests suite still send: the same
/// listing as `ListObjectsV2` with the plain key `marker` in place of a continuation token.
/// `NextMarker` is always set on a truncated page (S3 sets it only with a delimiter; clients
/// then fall back to the last key, which is the same value). With `encoding-type=url` the keys,
/// prefixes, markers and delimiter are encoded but `Prefix` is echoed as sent, as S3 does
/// (botocore decodes only the others in a version-1 answer).
pub async fn list_objects(
    gateway: &S3Gateway,
    req: S3Request<ListObjectsInput>,
) -> S3Result<S3Response<ListObjectsOutput>> {
    let principal = principal(gateway, &req).await?;
    let gateway = &gateway.route(&principal).await?;
    let input = req.input;
    let query = ListObjects {
        prefix: input.prefix.clone().unwrap_or_default(),
        delimiter: delimiter(input.delimiter.as_deref())?,
        after: input.marker.clone().filter(|s| !s.is_empty()),
        max_keys: max_keys(input.max_keys)?,
    };
    let services = gateway.services();
    let bucket = resolve(services, &principal, &input.bucket).await?;
    let max_keys = query.max_keys;
    let listing = object_paths::list_objects(services, &principal, &bucket, query)
        .await
        .map_err(|err| s3_error(&err))?;
    let url = is_url(input.encoding_type.as_ref());
    let encode = |s: &str| encode_if(url, s);
    Ok(S3Response::new(ListObjectsOutput {
        name: Some(bucket.name.to_string()),
        prefix: Some(input.prefix.clone().unwrap_or_default()),
        delimiter: echoed_delimiter(input.delimiter.as_deref(), url),
        marker: Some(encode(input.marker.as_deref().unwrap_or_default())),
        next_marker: listing.next_after.as_deref().map(encode),
        is_truncated: Some(listing.next_after.is_some()),
        encoding_type: input.encoding_type.clone(),
        max_keys: Some(i32::from(max_keys)),
        contents: Some(listing.objects.iter().map(|o| object(o, url)).collect()),
        common_prefixes: Some(common_prefixes(&listing, url)),
        ..ListObjectsOutput::default()
    }))
}

/// The request's delimiter for the answer; an empty one is no delimiter and is not echoed.
fn echoed_delimiter(delimiter: Option<&str>, url: bool) -> Option<String> {
    delimiter
        .filter(|d| !d.is_empty())
        .map(|d| encode_if(url, d))
}

fn common_prefixes(listing: &ObjectListing, url: bool) -> Vec<CommonPrefix> {
    listing
        .common_prefixes
        .iter()
        .map(|p| CommonPrefix {
            prefix: Some(encode_if(url, p)),
        })
        .collect()
}

/// The answer's fields besides the listing itself.
struct Output<'a> {
    bucket: &'a Bucket,
    input: &'a ListObjectsV2Input,
    max_keys: u16,
    url: bool,
}

impl Output<'_> {
    fn build(&self, listing: &ObjectListing, next: Option<String>) -> ListObjectsV2Output {
        let key_count = i32::try_from(listing.key_count()).unwrap_or(i32::MAX);
        let encode = |s: &str| encode_if(self.url, s);
        ListObjectsV2Output {
            name: Some(self.bucket.name.to_string()),
            prefix: Some(encode(self.input.prefix.as_deref().unwrap_or_default())),
            delimiter: echoed_delimiter(self.input.delimiter.as_deref(), self.url),
            start_after: self.input.start_after.as_deref().map(encode),
            encoding_type: self.input.encoding_type.clone(),
            max_keys: Some(i32::from(self.max_keys)),
            key_count: Some(key_count),
            is_truncated: Some(next.is_some()),
            continuation_token: self.input.continuation_token.clone(),
            next_continuation_token: next,
            contents: Some(
                listing
                    .objects
                    .iter()
                    .map(|o| object(o, self.url))
                    .collect(),
            ),
            common_prefixes: Some(common_prefixes(listing, self.url)),
            ..ListObjectsV2Output::default()
        }
    }
}

fn object(listed: &ListedObject, url: bool) -> Object {
    let size = listed.version.as_ref().map_or(listed.node.size, |v| v.size);
    Object {
        key: Some(encode_if(url, &listed.key)),
        size: Some(i64::try_from(size).unwrap_or(i64::MAX)),
        e_tag: listed.version.as_ref().map(|v| etag(v.id, v.blob)),
        last_modified: Some(last_modified(&listed.node, listed.version.as_ref())),
        storage_class: Some(ObjectStorageClass::from_static(
            ObjectStorageClass::STANDARD,
        )),
        ..Object::default()
    }
}

/// `delimiter=/` or none; anything else is refused (keys are paths).
fn delimiter(value: Option<&str>) -> S3Result<bool> {
    match value {
        None | Some("") => Ok(false),
        Some("/") => Ok(true),
        Some(_) => Err(S3Error::with_message(
            S3ErrorCode::InvalidArgument,
            "only `/` is supported as a delimiter",
        )),
    }
}

/// `max-keys`: 1000 when absent, at most 1000, never negative.
fn max_keys(value: Option<i32>) -> S3Result<u16> {
    let ceiling = object_paths::list::MAX_KEYS;
    match value {
        None => Ok(ceiling),
        Some(v) if v < 0 => Err(s3_error!(InvalidArgument, "max-keys must not be negative")),
        Some(v) => Ok(u16::try_from(v).map_or(ceiling, |v| v.min(ceiling))),
    }
}

fn bad_token() -> S3Error {
    S3Error::with_message(
        S3ErrorCode::InvalidArgument,
        "The continuation token provided is incorrect",
    )
}

fn is_url(encoding: Option<&EncodingType>) -> bool {
    encoding.is_some_and(|e| e.as_str() == EncodingType::URL)
}

/// `value` percent-encoded when `url`: every byte but unreserved characters and `/`.
fn encode_if(url: bool, value: &str) -> String {
    if !url {
        return value.to_owned();
    }
    let mut out = String::with_capacity(value.len());
    for b in value.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~' | b'/') {
            out.push(char::from(b));
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use uuid::Uuid;

    use super::*;

    fn binding(prefix: &str) -> TokenBinding<'_> {
        TokenBinding {
            tenant: TenantId::from_uuid(Uuid::from_u128(1)),
            bucket: "personal",
            prefix,
            delimiter: true,
        }
    }

    #[test]
    fn tokens_round_trip_only_for_the_listing_and_key_that_issued_them() {
        let tokens = ContinuationTokens::new(&[7; 32]);
        let token = tokens.sign(binding("a/"), "a/b c");
        assert_eq!(
            tokens.verify(binding("a/"), &token).as_deref(),
            Some("a/b c")
        );
        assert_eq!(tokens.verify(binding("b/"), &token), None, "another prefix");
        let other_key = ContinuationTokens::new(&[8; 32]);
        assert_eq!(other_key.verify(binding("a/"), &token), None);
        let forged = format!("{}.{}", hex::encode("z"), token.split_once('.').unwrap().1);
        assert_eq!(tokens.verify(binding("a/"), &forged), None);
        assert_eq!(tokens.verify(binding("a/"), "garbage"), None);
    }

    #[test]
    fn only_the_slash_delimiter_is_accepted() {
        assert_eq!(delimiter(None).ok(), Some(false));
        assert_eq!(delimiter(Some("")).ok(), Some(false));
        assert_eq!(delimiter(Some("/")).ok(), Some(true));
        assert!(delimiter(Some("-")).is_err());
    }

    #[test]
    fn max_keys_defaults_and_clamps_to_1000() {
        assert_eq!(max_keys(None).ok(), Some(1000));
        assert_eq!(max_keys(Some(5000)).ok(), Some(1000));
        assert_eq!(max_keys(Some(0)).ok(), Some(0));
        assert!(max_keys(Some(-1)).is_err());
    }

    #[test]
    fn url_encoding_keeps_slashes_and_unreserved_characters() {
        assert_eq!(encode_if(true, "a b/ü+x~.txt"), "a%20b/%C3%BC%2Bx~.txt");
        assert_eq!(encode_if(false, "a b"), "a b");
    }
}
