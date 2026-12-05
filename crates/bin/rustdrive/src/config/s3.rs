//! `s3.*`: the S3-compatible endpoint (`--role s3`, decision C18 of D-4a.6).

use std::net::SocketAddr;

use serde::{Deserialize, Serialize};

/// The longest `s3.multipart_expiry_hours` accepted: 30 days.
pub const MAX_MULTIPART_EXPIRY_HOURS: u64 = 30 * 24;

#[derive(Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct S3Config {
    /// Address the s3 role listens on.
    pub listen: SocketAddr,
    /// The region clients must sign for and `GetBucketLocation` returns: `[a-z0-9-]+`.
    pub region: String,
    /// Incomplete multipart uploads older than this are aborted; 1 to 720.
    pub multipart_expiry_hours: u64,
}

impl Default for S3Config {
    fn default() -> Self {
        Self {
            listen: SocketAddr::from(([0, 0, 0, 0], 8081)),
            region: "us-east-1".into(),
            multipart_expiry_hours: 168,
        }
    }
}

impl S3Config {
    pub fn gateway_settings(&self) -> rustdrive_s3::S3Settings {
        rustdrive_s3::S3Settings {
            region: self.region.clone(),
            multipart_expiry: std::time::Duration::from_hours(self.multipart_expiry_hours),
        }
    }

    /// `s3.region` is a region name (`[a-z0-9-]+`), which the gateway checks signatures
    /// against.
    pub fn ensure_valid_region(&self) -> Result<(), String> {
        let valid = !self.region.is_empty()
            && self
                .region
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
        if valid {
            Ok(())
        } else {
            Err(format!(
                "s3.region must be a region name like us-east-1, not {:?}",
                self.region
            ))
        }
    }
}
