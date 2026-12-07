//! Published sites (phase 6, decisions C15 to C19). W1-CORE owns this file; the modules
//! belong to their streams.
//!
//! - [`publish`], [`unpublish`], [`list`], [`snapshot`] (W2-SITES-CORE): the preview and
//!   confirmed publish with `drive.site.publish` and `Manage` access, unpublish, the sites list,
//!   and the snapshot of a folder's live files.
//! - [`build`], [`ipns`] (W2-SITES-BUILD): the `site.build` and `site.unpublish` jobs for the
//!   IPFS and Arweave targets and the `sites.ipns_republish` singleton. `build.rs` is the only
//!   file that implements [`crate::publishing::PlaintextSource`] (decision C27).
//! - [`serve`] (W2-SITES-ROLE): host to slug to snapshot to file, for the `sites` role.

pub mod build;
pub mod ipns;
pub mod list;
pub mod publish;
pub mod serve;
pub mod snapshot;
pub mod unpublish;
