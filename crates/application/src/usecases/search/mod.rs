//! Search: scope, candidate batches, `readable_nodes` confirmation, the batch cap and the page
//! token (W3-SEARCH, task 6.4; design D-3.4, decision C8).

/// Results per page when the client sends no `pageSize` (decision C9).
pub const DEFAULT_PAGE_SIZE: u16 = 50;
/// Largest `pageSize` a search accepts.
pub const MAX_PAGE_SIZE: u16 = 100;

/// The `search` config section.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SearchSettings {
    /// Candidates read per batch, each batch confirmed by one round of `readable_nodes`.
    pub batch_size: u32,
    /// Batches per request before a partial page and a token are returned.
    pub max_batches: u32,
    /// Most share roots in a caller's search scope (as for shared-with-me).
    pub max_share_roots: u32,
}

impl Default for SearchSettings {
    fn default() -> Self {
        Self {
            batch_size: 200,
            max_batches: 5,
            max_share_roots: 10_000,
        }
    }
}
