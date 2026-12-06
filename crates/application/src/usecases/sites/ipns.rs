//! Per-site IPNS keys and the republish singleton (W2-SITES-BUILD, tasks 5.4 and 5.9).

/// The job kind that unpublishes an IPFS site (empty directory, unpin, key removal).
pub const UNPUBLISH_KIND: &str = "site.unpublish";
/// The singleton that republishes every published IPFS site's IPNS record.
pub const REPUBLISH_NAME: &str = "sites.ipns_republish";
