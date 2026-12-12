//! The operator area over the REST API: each method takes the session's client from
//! `HttpRemote::client` and maps the operator DTOs to the view models of `types.rs`. Tested
//! against the real `/v1` router with the operator API enabled
//! (`crate::remote::http::test_server`).

use super::OperatorRemote;
use crate::remote::http::HttpRemote;

impl OperatorRemote for HttpRemote {}
