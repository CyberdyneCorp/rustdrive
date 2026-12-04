//! What keeps tokens and passwords from being guessed (design D-2.6, decision B8).
//!
//! - Every failed open (unknown token, gone link, missing or wrong password) costs one Argon2id
//!   verification: the real one for a wrong password, one against a fixed dummy hash
//!   otherwise. Unknown, gone and wrong-password answers therefore take the same time, so
//!   timing tells a prober nothing a status code does not.
//! - Opens of unknown or gone tokens are limited per client address (`links.failed_opens`);
//!   past the limit every open from that address answers 429, valid tokens included.
//! - Wrong passwords are limited per link and client address (`links.password_attempts`).
//!   The limit is checked before the password is, and a permit is taken only when it is
//!   wrong, so a client past the limit gets 429 even for the right password and learns nothing
//!   from further guesses.

use std::net::IpAddr;

use rustdrive_crypto::{hash_password, verify_password};
use rustdrive_domain::ShareLink;

use crate::error::{AppError, ErrorCode};
use crate::ports::RateKey;
use crate::usecases::Services;

/// The rate limits of one public request.
pub(super) struct Guard<'a> {
    s: &'a Services,
    client: String,
}

impl<'a> Guard<'a> {
    pub(super) fn new(s: &'a Services, client_ip: Option<IpAddr>) -> Self {
        let client = client_ip.map_or_else(|| "unknown".to_owned(), |ip| ip.to_string());
        Self { s, client }
    }

    fn failed_opens(&self) -> RateKey {
        RateKey::new("link.open_failed", self.client.clone())
    }

    fn password_attempts(&self, link: &ShareLink) -> RateKey {
        RateKey::new("link.password", format!("{} {}", link.id, self.client))
    }

    /// 429 when this client opened too many unknown or gone tokens.
    pub(super) async fn require_unblocked(&self) -> Result<(), AppError> {
        let rate = self.s.settings.links.failed_opens;
        self.s
            .rate_limiter
            .require_unblocked(&self.failed_opens(), rate)
            .await
    }

    /// Answers a failed open: pays one dummy password check, counts the failure for this
    /// client, and returns `err` (or 429 once the client is past its limit).
    pub(super) async fn failed_open(&self, err: AppError) -> AppError {
        if let Err(e) = verify(String::new(), DUMMY_HASH.to_owned()).await {
            return e;
        }
        let rate = self.s.settings.links.failed_opens;
        match self
            .s
            .rate_limiter
            .require(&self.failed_opens(), rate)
            .await
        {
            Ok(()) => err,
            Err(limited) => limited,
        }
    }

    /// Passes when `link` has no password or `password` is its password.
    pub(super) async fn check_password(
        &self,
        link: &ShareLink,
        password: Option<&str>,
    ) -> Result<(), AppError> {
        let Some(phc) = &link.password_hash else {
            return Ok(());
        };
        let key = self.password_attempts(link);
        let rate = self.s.settings.links.password_attempts;
        self.s.rate_limiter.require_unblocked(&key, rate).await?;
        let Some(password) = password else {
            verify(String::new(), DUMMY_HASH.to_owned()).await?;
            return Err(password_required("this link needs its password"));
        };
        if verify(password.to_owned(), phc.clone()).await? {
            return Ok(());
        }
        self.s.rate_limiter.require(&key, rate).await?;
        Err(password_required("the password is not correct"))
    }
}

fn password_required(detail: &'static str) -> AppError {
    AppError::new(ErrorCode::PasswordRequired, detail)
}

/// Argon2id with the same parameters as stored passwords, off the async executor.
async fn verify(password: String, phc: String) -> Result<bool, AppError> {
    tokio::task::spawn_blocking(move || verify_password(&password, &phc))
        .await
        .map_err(AppError::internal)
}

/// Argon2id, with the parameters new hashes get, of a password no one knows. The
/// `dummy_hash_costs_what_a_real_one_does` test keeps the parameters in step.
const DUMMY_HASH: &str = "$argon2id$v=19$m=19456,t=2,p=1$8IwBefz8+x6qBhs8WWjrKw$\
                          JwPyknCm4CHVbwKLufjqONeCzncoksBF//kFoJDTaqg";

/// Argon2id of a new link's password, off the async executor.
pub(super) async fn hash(password: String) -> Result<String, AppError> {
    tokio::task::spawn_blocking(move || hash_password(&password))
        .await
        .map_err(AppError::internal)?
        .map_err(AppError::internal)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn dummy_hash_costs_what_a_real_one_does() {
        let params = |phc: &str| phc.split('$').nth(3).map(str::to_owned);
        let real = hash("pw".into()).await.unwrap();
        assert_eq!(params(DUMMY_HASH), params(&real));
        assert!(!verify(String::new(), DUMMY_HASH.to_owned()).await.unwrap());
        assert!(
            verify(
                "rustdrive: no link has this password".into(),
                DUMMY_HASH.to_owned()
            )
            .await
            .unwrap()
        );
    }
}
