//! The tenant-admin area over the REST API: each method takes the session's client from
//! `HttpRemote::client` and maps the answer to the view models of `types.rs`. Tested against the
//! real `/v1` router over the application's fakes (`crate::remote::http::test_server`).

use super::AdminRemote;
use crate::remote::http::HttpRemote;

impl AdminRemote for HttpRemote {}
