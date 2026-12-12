//! Serves the test issuer (`tests/support/issuer.rs`) for the CI smoke job, where no Pyloros
//! runs, and writes one member token for it, and optionally one admin token of the same
//! organization. For tests only; it is not part of the product.
//!
//! ```text
//! cargo run -p rustdrive --example test_issuer -- <listen addr> <token file> <org id> \
//!     [<admin token file> [<org id> <admin token file>]...]
//! ```
//!
//! Each further pair writes an admin token of another organization for the same admin subject
//! (tests/sharding/move-cli.sh moves two tenants).
//!
//! The subjects are `smoke-user` and `smoke-admin`, or the values of `TEST_ISSUER_MEMBER` and
//! `TEST_ISSUER_ADMIN`. Access keys and app passwords need UUID subjects, because Rustdrive's
//! role lookup (`auth-pyloros`, `roles.rs`) asks Pyloros only about those (`tests/s3/serve.sh`
//! sets them).
//!
//! `TEST_ISSUER_EXTRA_ORGS` (comma-separated organization IDs) mints the same subjects' tokens
//! for more organizations, as `<token file>.<org>` and `<admin token file>.<org>`: the kind
//! cluster pre-places one organization on each shard (phase 8).
//!
//! `TEST_ISSUER_OPERATOR_TOKEN=<file>` also writes an operator token for the admin subject in
//! `<org id>`: an admin there with the install permission `drive.operator.read`, for a server
//! whose `operator.org_id` is that organization (tui-console K11).
//!
//! The member token file appears last, once the issuer answers (written to a temporary name,
//! then renamed), so a script can wait for it. The process serves until it is killed.

#[path = "../tests/support/issuer.rs"]
mod issuer;

use std::net::TcpListener;
use std::time::Duration;

use anyhow::Context as _;

/// Long enough for any smoke run.
const TOKEN_LIFETIME: Duration = Duration::from_hours(12);

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (listen, token_file, org, admins) = match args.as_slice() {
        [listen, token, org, rest @ ..] if rest.is_empty() || rest.len() % 2 == 1 => {
            (listen, token, org, rest)
        }
        _ => anyhow::bail!(
            "usage: test_issuer <listen addr> <token file> <org id> \
             [<admin token file> [<org id> <admin token file>]...]"
        ),
    };
    let listener = TcpListener::bind(listen).with_context(|| format!("bind {listen}"))?;
    let issuer = issuer::TestIssuer::start(listener);
    let member = subject("TEST_ISSUER_MEMBER", "smoke-user");
    let admin = subject("TEST_ISSUER_ADMIN", "smoke-admin");
    let admin_file = admins.first();
    for extra in extra_orgs() {
        let member_token = issuer.member_token(&member, &extra, TOKEN_LIFETIME);
        write_token(&format!("{token_file}.{extra}"), &member_token)?;
        if let Some(admin_file) = admin_file {
            let admin_token = issuer.admin_token(&admin, &extra, TOKEN_LIFETIME);
            write_token(&format!("{admin_file}.{extra}"), &admin_token)?;
        }
    }
    if let Some((admin_file, others)) = admins.split_first() {
        write_token(admin_file, &issuer.admin_token(&admin, org, TOKEN_LIFETIME))?;
        for [other, file] in others.as_chunks::<2>().0 {
            write_token(file, &issuer.admin_token(&admin, other, TOKEN_LIFETIME))?;
        }
    }
    if let Ok(file) = std::env::var("TEST_ISSUER_OPERATOR_TOKEN")
        && !file.is_empty()
    {
        write_token(&file, &issuer.operator_token(&admin, org, TOKEN_LIFETIME))?;
    }
    write_token(
        token_file,
        &issuer.member_token(&member, org, TOKEN_LIFETIME),
    )?;
    loop {
        std::thread::park();
    }
}

/// The subject named by the environment variable `var`, else `default`.
fn subject(var: &str, default: &str) -> String {
    std::env::var(var)
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| default.to_owned())
}

/// The organizations of `TEST_ISSUER_EXTRA_ORGS`, without empty entries.
fn extra_orgs() -> Vec<String> {
    std::env::var("TEST_ISSUER_EXTRA_ORGS")
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|org| !org.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Writes `token` to `file` through a temporary name, so the file appears complete.
fn write_token(file: &str, token: &str) -> anyhow::Result<()> {
    let partial = format!("{file}.partial");
    std::fs::write(&partial, token).with_context(|| format!("write {partial}"))?;
    std::fs::rename(&partial, file).with_context(|| format!("rename to {file}"))
}
