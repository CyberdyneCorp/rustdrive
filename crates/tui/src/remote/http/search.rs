//! Search: `GET /v1/files?q=` (`listFiles` with a query).

use rustdrive_client::Client;
use rustdrive_client::types::files::{File, FileKind, ListFilesQuery};

use crate::remote::{EntryKind, RemoteResult, SearchHit, SearchPage};

/// Results on the one page the search modal shows.
pub const PAGE_SIZE: u16 = 50;

/// [`crate::remote::Remote::search`]: the first page of results. The server returns only what
/// the caller reads, and a query that does not parse is a 400 `invalid_query`.
pub async fn search(client: &Client, query: &str) -> RemoteResult<SearchPage> {
    let request = ListFilesQuery {
        q: Some(query.to_owned()),
        page_size: Some(PAGE_SIZE),
        ..ListFilesQuery::default()
    };
    let list = client.search_files(&request).await?;
    Ok(SearchPage {
        hits: list.files.into_iter().map(hit_of).collect(),
        more: list.next_page_token.is_some(),
    })
}

fn hit_of(file: File) -> SearchHit {
    SearchHit {
        id: file.id,
        name: file.name,
        kind: match file.kind {
            FileKind::File => EntryKind::File,
            FileKind::Folder => EntryKind::Folder,
            FileKind::Shortcut => EntryKind::Shortcut,
        },
        size: file.size,
        modified: file.modified_at,
    }
}

#[cfg(test)]
mod tests {
    use rustdrive_client::types::files::{CreateFileRequest, CreateKind};
    use uuid::Uuid;

    use super::*;
    use crate::remote::RemoteError;
    use crate::remote::http::test_server::{BOB, MEMBER, client, serve};

    async fn folder(client: &Client, parent_id: Uuid, name: &str) -> Uuid {
        let request = CreateFileRequest {
            name: name.into(),
            parent_id,
            kind: CreateKind::Folder,
            shortcut_target_id: None,
            description: None,
        };
        client.create_file(&request, None).await.unwrap().id
    }

    #[tokio::test]
    async fn finds_the_callers_matching_nodes_only() {
        let (world, base) = serve().await;
        let (_, alice_root) = world.personal_drive("alice").await;
        let (_, bob_root) = world.personal_drive("bob").await;
        let alice = client(&base, MEMBER);
        let plans = folder(&alice, alice_root.id.as_uuid(), "plans").await;
        folder(&alice, alice_root.id.as_uuid(), "photos").await;
        // Bob's folder matches too, but alice cannot read it.
        let bob = client(&base, BOB);
        folder(&bob, bob_root.id.as_uuid(), "plans of bob").await;

        let page = search(&alice, r#"name ~ "plan""#).await.unwrap();
        let names: Vec<_> = page.hits.iter().map(|h| h.name.as_str()).collect();
        assert_eq!(names, ["plans"]);
        assert_eq!(page.hits[0].id, plans);
        assert_eq!(page.hits[0].kind, EntryKind::Folder);
        assert!(!page.more);
    }

    #[tokio::test]
    async fn a_query_that_does_not_parse_is_rejected_with_the_servers_message() {
        let (world, base) = serve().await;
        world.personal_drive("alice").await;
        let rejected = search(&client(&base, MEMBER), "name ===").await;
        assert!(
            matches!(rejected, Err(RemoteError::Rejected { status: 400, .. })),
            "{rejected:?}"
        );
    }
}
