//! Admin-managed S3 bucket aliases (task 2.2, design D-4a.2, decisions C6 and C16 of D-4a.6).
//!
//! Filled by W2-S3-READ: list, create (a readable folder, a valid bucket name that is no drive
//! slug and no other alias, else 409 `name_conflict`; `bucket_alias.created`) and delete
//! (`bucket_alias.deleted`), for callers with `rustdrive:admin` and the admin role. Until then
//! the `/v1/admin/bucket-aliases` routes answer 501. Resolution of aliases is in
//! [`super::object_paths`].
