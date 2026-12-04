//! The file tree: create, get, list, rename, move, copy, star, trash, restore, delete, and
//! `ensure_path` for path-based interfaces (decision A6). Every operation enforces the domain
//! tree invariants and writes one event in its transaction.

mod create_folder;

pub use create_folder::{CreateFolder, create_folder};
