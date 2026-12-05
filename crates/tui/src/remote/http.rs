//! [`super::Remote`] over the REST API: one module per area (decision D-4c.7 C3), each turning
//! `rustdrive_client::Client` answers into the view models of [`super`]. The type that
//! implements the trait for a signed-in session delegates each method to its area's module.

pub mod admin;
pub mod feed;
pub mod search;

/// Serves the real `/v1` router over the application's fakes on a loopback port, for the area
/// modules' tests.
#[cfg(test)]
pub(crate) mod test_server {
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;
    use std::time::Duration;

    use rustdrive_application::fakes::{FakeAuthenticator, FakeWorld};
    use rustdrive_client::Client;
    use rustdrive_http::{ApiState, AppState, router};

    pub const MEMBER: &str = "member-token";
    pub const BOB: &str = "bob-token";
    pub const ADMIN: &str = "admin-token";

    /// A world with alice and bob as members and root as an admin, served; returns it with the
    /// base URL.
    pub async fn serve() -> (FakeWorld, String) {
        let world = FakeWorld::new();
        let auth = FakeAuthenticator::default();
        auth.insert(MEMBER, world.ctx("alice"));
        auth.insert(BOB, world.ctx("bob"));
        auth.insert(ADMIN, world.admin_ctx("root"));
        let health = ApiState {
            probes: Vec::new(),
            draining: Arc::new(AtomicBool::new(false)),
            probe_timeout: Duration::from_secs(1),
        };
        let state = AppState {
            auth: Arc::new(auth),
            services: Arc::new(world.services.clone()),
        };
        let app = router(health, state);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (world, format!("http://{addr}"))
    }

    pub fn client(base: &str, token: &str) -> Client {
        Client::new(base).unwrap().with_token(token)
    }
}
