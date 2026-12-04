//! Serves the test issuer (`tests/support/issuer.rs`) for the CI smoke job, where no Pyloros
//! runs, and writes one member token for it. For tests only; it is not part of the product.
//!
//! ```text
//! cargo run -p rustdrive --example test_issuer -- <listen addr> <token file> <org id>
//! ```
//!
//! The token file appears once the issuer answers (written to a temporary name, then renamed),
//! so a script can wait for it. The process serves until it is killed.

#[path = "../tests/support/issuer.rs"]
mod issuer;

use std::net::TcpListener;
use std::time::Duration;

use anyhow::Context as _;

/// Long enough for any smoke run.
const TOKEN_LIFETIME: Duration = Duration::from_hours(12);

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [listen, token_file, org] = args.as_slice() else {
        anyhow::bail!("usage: test_issuer <listen addr> <token file> <org id>");
    };
    let listener = TcpListener::bind(listen).with_context(|| format!("bind {listen}"))?;
    let issuer = issuer::TestIssuer::start(listener);
    let token = issuer.member_token("smoke-user", org, TOKEN_LIFETIME);
    let partial = format!("{token_file}.partial");
    std::fs::write(&partial, token).with_context(|| format!("write {partial}"))?;
    std::fs::rename(&partial, token_file).with_context(|| format!("rename to {token_file}"))?;
    loop {
        std::thread::park();
    }
}
