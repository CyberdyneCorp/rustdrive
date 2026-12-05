//! The caller (`/v1/me`).

use reqwest::Method;
use rustdrive_api_types::me::Me;

use crate::client::Client;
use crate::error::Result;

impl Client {
    /// `GET /v1/me` (`getMe`): the caller's subject, tenant, roles, permissions and scopes.
    pub async fn get_me(&self) -> Result<Me> {
        self.json(self.request(Method::GET, &["v1", "me"])).await
    }
}
