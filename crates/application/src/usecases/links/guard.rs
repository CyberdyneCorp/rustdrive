//! What keeps tokens and passwords from being guessed (design D-2.6, decision B8).
//!
//! - Every failed open of an unknown or gone token, and every wrong password, costs one
//!   Argon2id verification: the real one for a wrong password, one against a fixed dummy hash
//!   otherwise. Unknown, gone and wrong-password answers therefore take the same time, so
//!   timing tells a prober nothing a status code does not. Infrastructure failures (503, a
//!   database error) are not failed opens: they are neither counted nor padded.
//! - Every Argon2id run passes the process-wide [`PasswordChecks`] gate; past its limit the
//!   request answers 503 at once.
//! - Opens of unknown or gone tokens are limited per client (`links.failed_opens`); past the
//!   limit every open from that client answers 429, valid tokens included.
//! - Wrong passwords are limited per link and client (`links.password_attempts`) and per link
//!   from every client together (`links.link_password_attempts`). A permit is taken from both
//!   before the password is checked, so concurrent guesses are counted when they arrive, and
//!   given back when the password is right; a client past either limit gets 429 even for the
//!   right password and learns nothing from further guesses.
//! - A client is its IPv4 address, or the /64 network of its IPv6 address: one IPv6 host
//!   usually holds a whole /64, so keying on the full address would give it 2^64 limits.

use std::net::{IpAddr, Ipv6Addr};

use rustdrive_domain::{Rate, ShareLink};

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
        let client = client_ip.map_or_else(|| "unknown".to_owned(), rate_client);
        Self { s, client }
    }

    fn failed_opens(&self) -> RateKey {
        RateKey::new("link.open_failed", self.client.clone())
    }

    /// The password limits of `link`: per client, then for every client together.
    fn password_limits(&self, link: &ShareLink) -> [(RateKey, Rate); 2] {
        let links = &self.s.settings.links;
        [
            (
                RateKey::new("link.password", format!("{} {}", link.id, self.client)),
                links.password_attempts,
            ),
            (
                RateKey::new("link.password_total", link.id.to_string()),
                links.link_password_attempts,
            ),
        ]
    }

    /// 429 when this client opened too many unknown or gone tokens. A peek: the permit is
    /// taken by [`Self::failed_open`].
    pub(super) async fn require_unblocked(&self) -> Result<(), AppError> {
        let rate = self.s.settings.links.failed_opens;
        self.s
            .rate_limiter
            .require_unblocked(&self.failed_opens(), rate)
            .await
    }

    /// Answers a failed open. An unknown or gone token counts against this client's limit
    /// (429 past it) and then pays one dummy password check before `err` is returned; any
    /// other error is returned as it is.
    pub(super) async fn failed_open(&self, err: AppError) -> AppError {
        if !(err.is(ErrorCode::NotFound) || err.is(ErrorCode::LinkGone)) {
            return err;
        }
        let rate = self.s.settings.links.failed_opens;
        if let Err(limited) = self
            .s
            .rate_limiter
            .require(&self.failed_opens(), rate)
            .await
        {
            return limited;
        }
        let checks = &self.s.settings.links.password_checks;
        match checks.verify(String::new(), DUMMY_HASH.to_owned()).await {
            Ok(_) => err,
            Err(e) => e,
        }
    }

    /// Passes when `link` has no password or `password` is its password.
    ///
    /// A missing password answers 401 without a check: the answer already tells the link
    /// exists, so there is nothing for timing to hide, and nothing is counted.
    pub(super) async fn check_password(
        &self,
        link: &ShareLink,
        password: Option<&str>,
    ) -> Result<(), AppError> {
        let Some(phc) = &link.password_hash else {
            return Ok(());
        };
        let Some(password) = password else {
            return Err(password_required("this link needs its password"));
        };
        let limits = self.password_limits(link);
        self.reserve(&limits).await?;
        let checks = &self.s.settings.links.password_checks;
        let matched = checks.verify(password.to_owned(), phc.clone()).await;
        if !matches!(matched, Ok(false)) {
            // Right, or not checked at all: the attempt does not count.
            self.release(&limits).await?;
        }
        if matched? {
            Ok(())
        } else {
            Err(password_required("the password is not correct"))
        }
    }

    /// Takes a permit from every limit, or none: 429 when one is exhausted.
    async fn reserve(&self, limits: &[(RateKey, Rate)]) -> Result<(), AppError> {
        for (taken, (key, rate)) in limits.iter().enumerate() {
            if let Err(limited) = self.s.rate_limiter.require(key, *rate).await {
                self.release(&limits[..taken]).await?;
                return Err(limited);
            }
        }
        Ok(())
    }

    async fn release(&self, limits: &[(RateKey, Rate)]) -> Result<(), AppError> {
        for (key, rate) in limits {
            self.s.rate_limiter.release(key, *rate).await?;
        }
        Ok(())
    }
}

/// The rate-limit identity of a client address: IPv4 addresses (also IPv4-mapped IPv6 ones)
/// as they are, IPv6 addresses as their /64 network.
pub(crate) fn rate_client(ip: IpAddr) -> String {
    match ip.to_canonical() {
        IpAddr::V4(v4) => v4.to_string(),
        IpAddr::V6(v6) => {
            let network = Ipv6Addr::from_bits(v6.to_bits() & (u128::MAX << 64));
            format!("{network}/64")
        }
    }
}

fn password_required(detail: &'static str) -> AppError {
    AppError::new(ErrorCode::PasswordRequired, detail)
}

/// Argon2id, with the parameters new hashes get, of a password no one knows. The
/// `dummy_hash_costs_what_a_real_one_does` test keeps the parameters in step.
const DUMMY_HASH: &str = "$argon2id$v=19$m=19456,t=2,p=1$8IwBefz8+x6qBhs8WWjrKw$\
                          JwPyknCm4CHVbwKLufjqONeCzncoksBF//kFoJDTaqg";

#[cfg(test)]
mod tests {
    use super::*;
    use crate::usecases::links::PasswordChecks;

    #[tokio::test]
    async fn dummy_hash_costs_what_a_real_one_does() {
        let checks = PasswordChecks::default();
        let params = |phc: &str| phc.split('$').nth(3).map(str::to_owned);
        let real = checks.hash("pw".into()).await.unwrap();
        assert_eq!(params(DUMMY_HASH), params(&real));
        let dummy = || DUMMY_HASH.to_owned();
        assert!(!checks.verify(String::new(), dummy()).await.unwrap());
        let known = "rustdrive: no link has this password".to_owned();
        assert!(checks.verify(known, dummy()).await.unwrap());
    }

    #[test]
    fn ipv6_clients_are_their_64_network() {
        let ip = |s: &str| s.parse::<IpAddr>().unwrap();
        assert_eq!(rate_client(ip("203.0.113.7")), "203.0.113.7");
        assert_eq!(rate_client(ip("::ffff:203.0.113.7")), "203.0.113.7");
        assert_eq!(rate_client(ip("2001:db8:1:2:aaaa::1")), "2001:db8:1:2::/64");
        assert_eq!(
            rate_client(ip("2001:db8:1:2:ffff:ffff:ffff:ffff")),
            rate_client(ip("2001:db8:1:2::9")),
        );
        assert_ne!(
            rate_client(ip("2001:db8:1:3::1")),
            rate_client(ip("2001:db8:1:2::1")),
        );
    }
}
