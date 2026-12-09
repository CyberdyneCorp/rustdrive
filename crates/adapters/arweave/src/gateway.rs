//! The gateway's HTTP API: `GET /price/{bytes}`, `GET /tx_anchor`, `GET /info`,
//! `GET /tx/{id}/status`, `GET /raw/{id}` or `GET /{id}` (item data), `POST /graphql`, and the
//! layer-1 uploads `POST /tx` and `POST /chunk` the `direct` transport uses.

use std::collections::HashSet;

use rustdrive_application::error::{AppError, ErrorCode};
use rustdrive_application::ports::{
    EgressError, EgressLimits, EgressMethod, ItemPage, ItemQuery, ItemRef, ItemStatus, Tag,
};
use rustdrive_domain::{ArweaveId, Winston};
use serde::Deserialize;
use serde_json::json;

use crate::http::{Body, Http, SMALL, egress_error, invalid_answer};

/// Largest item `fetch_item` reads (anchors and proofs are small JSON documents).
pub const MAX_FETCH_BYTES: u64 = 64 * 1024;
/// Items per GraphQL page.
pub const PAGE_SIZE: u32 = 100;

const QUERY: &str = "query($tags: [TagFilter!], $owners: [String!], $after: String, $first: Int) { \
     transactions(tags: $tags, owners: $owners, after: $after, first: $first, sort: HEIGHT_DESC) { \
     pageInfo { hasNextPage } edges { cursor node { id tags { name value } } } } }";

const STATUS: &str = "query($ids: [ID!]) { transactions(ids: $ids) { \
     edges { node { id block { height } } } } }";

#[derive(Debug, Clone)]
pub(crate) struct Gateway {
    http: Http,
    base: String,
}

impl Gateway {
    pub(crate) fn new(http: Http, base: &str) -> Self {
        Self {
            http,
            base: base.trim_end_matches('/').to_owned(),
        }
    }

    pub(crate) fn url(&self, path: &str) -> String {
        format!("{}/{path}", self.base)
    }

    pub(crate) async fn price(&self, bytes: u64) -> Result<Winston, AppError> {
        let answer = self
            .http
            .get(&self.url(&format!("price/{bytes}")), SMALL)
            .await?;
        let answer = answer.success("price")?;
        Winston::parse(answer.text()?).map_err(|_| invalid_answer("the price is not a number"))
    }

    /// The anchor (`last_tx`) a new layer-1 transaction refers to.
    pub(crate) async fn tx_anchor(&self) -> Result<String, AppError> {
        let answer = self.http.get(&self.url("tx_anchor"), SMALL).await?;
        Ok(answer.success("tx_anchor")?.text()?.to_owned())
    }

    /// Posts a signed layer-1 transaction (its data follows in chunks).
    pub(crate) async fn post_tx(&self, tx: &serde_json::Value) -> Result<(), AppError> {
        self.http
            .post_json(&self.url("tx"), tx)
            .await?
            .success("tx")?;
        Ok(())
    }

    pub(crate) async fn post_chunk(&self, chunk: &serde_json::Value) -> Result<(), AppError> {
        let answer = self.http.post_json(&self.url("chunk"), chunk).await?;
        answer.success("chunk")?;
        Ok(())
    }

    /// The status of a layer-1 transaction: 404 not found, 202 (or arlocal's 200 `Pending`)
    /// pending, else its confirmations.
    pub(crate) async fn tx_status(&self, id: &ArweaveId) -> Result<ItemStatus, AppError> {
        let answer = self
            .http
            .get(&self.url(&format!("tx/{id}/status")), SMALL)
            .await?;
        match answer.status() {
            404 => return Ok(ItemStatus::NotFound),
            202 => return Ok(ItemStatus::Pending),
            _ => {}
        }
        let answer = answer.success("status")?;
        if answer.text()?.eq_ignore_ascii_case("pending") {
            return Ok(ItemStatus::Pending);
        }
        let status: Status = answer.json()?;
        Ok(ItemStatus::Confirmed {
            confirmations: status.number_of_confirmations,
        })
    }

    /// The status of a bundled item (bundler uploads): its block through GraphQL against the
    /// network height; mined in the newest block is one confirmation.
    pub(crate) async fn item_status(&self, id: &ArweaveId) -> Result<ItemStatus, AppError> {
        let data = self
            .graphql(STATUS, json!({ "ids": [id.as_str()] }))
            .await?;
        let edges = data["transactions"]["edges"]
            .as_array()
            .ok_or_else(|| invalid_answer("no transactions in the status query"))?;
        let Some(edge) = edges.first() else {
            return Ok(ItemStatus::NotFound);
        };
        let Some(block) = edge["node"]["block"]["height"].as_u64() else {
            return Ok(ItemStatus::Pending);
        };
        let height = self.height().await?;
        let confirmations = u32::try_from((height + 1).saturating_sub(block)).unwrap_or(u32::MAX);
        Ok(ItemStatus::Confirmed { confirmations })
    }

    async fn height(&self) -> Result<u64, AppError> {
        #[derive(Deserialize)]
        struct Info {
            height: u64,
        }
        let answer = self.http.get(&self.url("info"), SMALL).await?;
        Ok(answer.success("info")?.json::<Info>()?.height)
    }

    /// A small item's data: `GET /raw/{id}`, then `GET /{id}` when the gateway has no `/raw`
    /// route (arlocal). ar.io gateways (arweave.net) answer `/{id}` with a redirect to a
    /// sandbox subdomain, which the egress guard does not follow; `/raw/{id}` answers the
    /// item's own bytes directly (a manifest's JSON, not its index).
    pub(crate) async fn fetch_item(&self, id: &ArweaveId) -> Result<bytes::Bytes, AppError> {
        match self.fetch(&format!("raw/{id}")).await? {
            Some(body) => Ok(body),
            None => self
                .fetch(id.as_str())
                .await?
                .ok_or_else(AppError::not_found),
        }
    }

    /// The body at `path` (at most [`MAX_FETCH_BYTES`]); `None` on 404.
    async fn fetch(&self, path: &str) -> Result<Option<bytes::Bytes>, AppError> {
        let limits = EgressLimits {
            max_response_bytes: MAX_FETCH_BYTES,
            ..SMALL
        };
        let answer = self
            .http
            .exchange(
                EgressMethod::Get,
                &self.url(path),
                Vec::new(),
                Body::empty(),
                limits,
            )
            .await
            .map_err(|err| match err {
                EgressError::TooLarge => {
                    AppError::new(ErrorCode::PayloadTooLarge, "the item is larger than 64 KiB")
                }
                other => egress_error(other),
            })?;
        if answer.status() == 404 {
            return Ok(None);
        }
        Ok(Some(answer.success("item")?.0.body))
    }

    pub(crate) async fn query(&self, query: &ItemQuery) -> Result<ItemPage, AppError> {
        let tags: Vec<_> = query
            .tags
            .iter()
            .map(|t| json!({ "name": t.name, "values": [t.value] }))
            .collect();
        let variables = json!({
            "tags": tags,
            "owners": [query.owner],
            "after": query.after,
            "first": PAGE_SIZE,
        });
        let data = self.graphql(QUERY, variables).await?;
        let connection: Connection = serde_json::from_value(data["transactions"].clone())
            .map_err(|_| invalid_answer("the GraphQL answer is not a transaction list"))?;
        connection.into_page()
    }

    async fn graphql(
        &self,
        query: &str,
        variables: serde_json::Value,
    ) -> Result<serde_json::Value, AppError> {
        let body = json!({ "query": query, "variables": variables });
        let answer = self.http.post_json(&self.url("graphql"), &body).await?;
        let mut answer: serde_json::Value = answer.success("graphql")?.json()?;
        if answer.get("errors").is_some_and(|e| !e.is_null()) {
            return Err(invalid_answer("the GraphQL query failed"));
        }
        Ok(answer["data"].take())
    }
}

/// The answer of `GET /tx/{id}/status` for a mined transaction.
#[derive(Deserialize)]
struct Status {
    number_of_confirmations: u32,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Connection {
    page_info: PageInfo,
    edges: Vec<Edge>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PageInfo {
    has_next_page: bool,
}

#[derive(Deserialize)]
struct Edge {
    cursor: String,
    node: Node,
}

#[derive(Deserialize)]
struct Node {
    id: String,
    tags: Vec<NodeTag>,
}

#[derive(Deserialize)]
struct NodeTag {
    name: String,
    value: String,
}

impl Connection {
    fn into_page(self) -> Result<ItemPage, AppError> {
        let next = if self.page_info.has_next_page {
            self.edges.last().map(|e| e.cursor.clone())
        } else {
            None
        };
        // A gateway may list an item once per bundle it was indexed from (arlocal does when it
        // unbundles a chunked bundle twice): a page holds each item once. Pages are not
        // de-duplicated against each other: a caller walking pages that counts items keeps a
        // set of the IDs it has seen.
        let mut seen = HashSet::new();
        let items = self
            .edges
            .into_iter()
            .filter(|edge| seen.insert(edge.node.id.clone()))
            .map(|edge| {
                let id = ArweaveId::parse(edge.node.id)
                    .map_err(|_| invalid_answer("an item ID is malformed"))?;
                let tags = edge
                    .node
                    .tags
                    .into_iter()
                    .map(|t| Tag::new(t.name, t.value));
                Ok(ItemRef {
                    id,
                    tags: tags.collect(),
                })
            })
            .collect::<Result<_, AppError>>()?;
        Ok(ItemPage { items, next })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_page_lists_each_item_once_and_keeps_the_last_cursor() {
        let id = |c: char| c.to_string().repeat(43);
        let edge = |c: char, cursor: &str| json!({ "cursor": cursor, "node": { "id": id(c), "tags": [{ "name": "A", "value": "b" }] } });
        let connection: Connection = serde_json::from_value(json!({
            "pageInfo": { "hasNextPage": true },
            "edges": [edge('a', "1"), edge('a', "2"), edge('b', "3"), edge('b', "4")],
        }))
        .unwrap();
        let page = connection.into_page().unwrap();
        let ids: Vec<_> = page.items.iter().map(|i| i.id.to_string()).collect();
        assert_eq!(ids, [id('a'), id('b')]);
        assert_eq!(page.items[0].tags, [Tag::new("A", "b")]);
        assert_eq!(page.next.as_deref(), Some("4"));
    }
}
