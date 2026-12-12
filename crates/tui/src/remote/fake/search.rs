//! Search in the fake: it does not parse the filter language. It matches the query's last
//! quoted string (`name ~ "plan"` looks for `plan`), or the whole query when it quotes
//! nothing, against the names of the nodes the caller can read, case-insensitively, sorted by
//! name. Like the server, it never returns a node the caller cannot read.

use time::OffsetDateTime;

use super::Inner;
use crate::remote::{EntryKind, SearchHit, SearchPage};

/// Home's recent files: the readable files, newest first. The fake's files carry fixed dates
/// (its epoch), so it ignores `since`: the demo and the snapshots show the same files any day.
pub(super) fn recent(inner: &Inner, _since: OffsetDateTime, limit: usize) -> Vec<SearchHit> {
    let mut hits: Vec<SearchHit> = inner
        .folders
        .values()
        .flatten()
        .filter(|(entry, readable)| *readable && entry.kind == EntryKind::File)
        .map(|(entry, _)| SearchHit {
            id: entry.id,
            name: entry.name.clone(),
            kind: entry.kind,
            size: entry.size,
            modified: entry.modified,
        })
        .collect();
    hits.sort_by(|a, b| b.modified.cmp(&a.modified).then(a.name.cmp(&b.name)));
    hits.truncate(limit);
    hits
}

pub(super) fn search(inner: &Inner, query: &str) -> SearchPage {
    let needle = needle(query).to_lowercase();
    let mut hits: Vec<SearchHit> = inner
        .folders
        .values()
        .flatten()
        .filter(|(entry, readable)| *readable && entry.name.to_lowercase().contains(&needle))
        .map(|(entry, _)| SearchHit {
            id: entry.id,
            name: entry.name.clone(),
            kind: entry.kind,
            size: entry.size,
            modified: entry.modified,
        })
        .collect();
    hits.sort_by(|a, b| a.name.cmp(&b.name).then(a.id.cmp(&b.id)));
    SearchPage { hits, more: false }
}

/// The last `"..."` of the query, else the trimmed query.
fn needle(query: &str) -> &str {
    let mut quoted = query.rsplit('"');
    match (quoted.next(), quoted.next()) {
        (Some(_), Some(text)) if query.matches('"').count() >= 2 => text,
        _ => query.trim(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote::DriveRemote;
    use crate::remote::fake::FakeRemote;

    #[test]
    fn the_needle_is_the_last_quoted_string() {
        assert_eq!(needle(r#"name ~ "plan""#), "plan");
        assert_eq!(needle(r#"name = "a" OR name ~ "b""#), "b");
        assert_eq!(needle("  plan "), "plan");
        assert_eq!(needle(r#"name ~ "open"#), r#"name ~ "open"#);
    }

    #[tokio::test]
    async fn finds_readable_nodes_by_name_in_every_folder() {
        let fake = FakeRemote::demo();
        fake.add_unreadable_file(fake.root_id(), "plan-secret.md");
        let page = fake.search(r#"name ~ "PLAN""#).await.unwrap();
        let names: Vec<_> = page.hits.iter().map(|h| h.name.as_str()).collect();
        assert_eq!(names, ["plan.md"]);
    }
}
