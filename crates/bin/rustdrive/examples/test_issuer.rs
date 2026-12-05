//! Serves the test issuer (`tests/support/issuer.rs`) for the CI smoke job, where no Pyloros
//! runs, and writes a member token for it, and an admin token of the same organization next to
//! it (`<token file>.admin`). For tests only; it is not part of the product.
//!
//! ```text
//! cargo run -p rustdrive --example test_issuer -- <listen addr> <token file> <org id>
//! ```
//!
//! The member token file appears once the issuer answers and the admin token is written (each
//! goes to a temporary name, then is renamed), so a script can wait for it. The process serves until it is killed.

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
    let admin = issuer.admin_token("smoke-admin", org, TOKEN_LIFETIME);
    write_atomically(&format!("{token_file}.admin"), &admin)?;
    let token = issuer.member_token("smoke-user", org, TOKEN_LIFETIME);
    write_atomically(token_file, &token)?;
    loop {
        std::thread::park();
    }
}

/// Writes `contents` to a temporary name, then renames it to `path`.
fn write_atomically(path: &str, contents: &str) -> anyhow::Result<()> {
    let partial = format!("{path}.partial");
    std::fs::write(&partial, contents).with_context(|| format!("write {partial}"))?;
    std::fs::rename(&partial, path).with_context(|| format!("rename to {path}"))
}
