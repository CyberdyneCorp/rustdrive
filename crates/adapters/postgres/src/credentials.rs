//! `CredentialStore`: access keys and app passwords in `access_keys` (task 1.3; design D-4a.1,
//! decisions C4 and C5 of D-4a.6).
//!
//! The adapter stores what the application made of the secret and never sees the secret: an
//! S3 secret sealed with the tenant KEK (`secret_sealed`, `kek_version`), an app password as
//! an Argon2id PHC string (`password_hash`). The table's CHECK constraint keeps exactly one of
//! the two per row, matching its kind. Credentials are found by key ID across tenants (S3 and
//! WebDAV requests name none); every other read is scoped to a tenant.

use async_trait::async_trait;
use rustdrive_application::AppError;
use rustdrive_application::ports::page::{Page, PageCursor, PageRequest};
use rustdrive_application::ports::{CredentialStore, StoredCredential, StoredSecret};
use rustdrive_domain::{Credential, CredentialKind, KeyId, NodeId, SubjectId, TenantId, Timestamp};
use uuid::Uuid;

use crate::error::db_err;
use crate::tx::PgTx;

/// An `access_keys` row as selected below.
struct Row {
    key_id: String,
    tenant_id: Uuid,
    subject_id: String,
    kind: String,
    label: String,
    read_only: bool,
    root_node_id: Option<Uuid>,
    secret_sealed: Option<Vec<u8>>,
    kek_version: Option<i32>,
    password_hash: Option<String>,
    expires_at: Option<Timestamp>,
    created_at: Timestamp,
    last_used_at: Option<Timestamp>,
}

impl Row {
    fn credential(&self) -> Result<Credential, AppError> {
        let corrupt = |what: &str| AppError::internal(format!("access key: bad {what}"));
        Ok(Credential {
            key_id: KeyId::parse(self.key_id.as_str()).map_err(|_| corrupt("key ID"))?,
            tenant: TenantId::from_uuid(self.tenant_id),
            subject: SubjectId::new(self.subject_id.as_str()),
            kind: CredentialKind::parse(&self.kind).ok_or_else(|| corrupt("kind"))?,
            label: self.label.clone(),
            read_only: self.read_only,
            root: self.root_node_id.map(NodeId::from_uuid),
            expires_at: self.expires_at,
            created_at: self.created_at,
            last_used_at: self.last_used_at,
        })
    }

    fn stored(self) -> Result<StoredCredential, AppError> {
        let credential = self.credential()?;
        let secret = match (self.secret_sealed, self.kek_version, self.password_hash) {
            (Some(ciphertext), Some(version), None) => StoredSecret::Sealed {
                ciphertext,
                kek_version: u32::try_from(version)
                    .map_err(|_| AppError::internal("access key: bad KEK version"))?,
            },
            (None, None, Some(hash)) => StoredSecret::PasswordHash(hash),
            _ => return Err(AppError::internal("access key: bad secret columns")),
        };
        Ok(StoredCredential { credential, secret })
    }
}

/// `secret_sealed`, `kek_version` and `password_hash` of one row.
type SecretColumns<'a> = (Option<&'a [u8]>, Option<i32>, Option<&'a str>);

/// The secret columns of `secret`: sealed bytes and KEK version, or the password hash.
fn secret_columns(secret: &StoredSecret) -> Result<SecretColumns<'_>, AppError> {
    match secret {
        StoredSecret::Sealed {
            ciphertext,
            kek_version,
        } => {
            let version = i32::try_from(*kek_version)
                .map_err(|_| AppError::internal("KEK version out of range"))?;
            Ok((Some(ciphertext.as_slice()), Some(version), None))
        }
        StoredSecret::PasswordHash(hash) => Ok((None, None, Some(hash.as_str()))),
    }
}

/// The list cursor: `<created_at micros>|<key ID>`, newest first.
fn cursor(credential: &Credential) -> PageCursor {
    let micros = credential.created_at.unix_timestamp_nanos() / 1000;
    PageCursor(format!("{micros}|{}", credential.key_id))
}

fn parse_cursor(cursor: &PageCursor) -> Result<(Timestamp, String), AppError> {
    let bad = || AppError::invalid("the page cursor is malformed");
    let (micros, key) = cursor.0.split_once('|').ok_or_else(bad)?;
    let micros: i128 = micros.parse().map_err(|_| bad())?;
    let at = Timestamp::from_unix_timestamp_nanos(micros * 1000).map_err(|_| bad())?;
    Ok((at, key.to_owned()))
}

#[async_trait]
impl CredentialStore for PgTx {
    async fn insert(&mut self, stored: &StoredCredential) -> Result<(), AppError> {
        let c = &stored.credential;
        let (sealed, kek_version, hash) = secret_columns(&stored.secret)?;
        sqlx::query!(
            r#"INSERT INTO access_keys (key_id, tenant_id, subject_id, kind, label, read_only,
                   root_node_id, secret_sealed, kek_version, password_hash, expires_at,
                   created_at)
               VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12)"#,
            c.key_id.as_str(),
            c.tenant.as_uuid(),
            c.subject.as_str(),
            c.kind.as_str(),
            c.label.as_str(),
            c.read_only,
            c.root.as_ref().map(NodeId::as_uuid),
            sealed,
            kek_version,
            hash,
            c.expires_at,
            c.created_at,
        )
        .execute(self.conn())
        .await
        .map_err(|e| match e {
            sqlx::Error::Database(db) if db.is_unique_violation() => {
                AppError::conflict("the key ID exists")
            }
            other => db_err(other),
        })?;
        Ok(())
    }

    async fn get(
        &mut self,
        tenant: TenantId,
        key_id: &KeyId,
    ) -> Result<Option<Credential>, AppError> {
        let row = sqlx::query_as!(
            Row,
            r#"SELECT key_id, tenant_id, subject_id, kind, label, read_only, root_node_id,
                      secret_sealed, kek_version, password_hash, expires_at, created_at,
                      last_used_at
               FROM access_keys WHERE tenant_id = $1 AND key_id = $2"#,
            tenant.as_uuid(),
            key_id.as_str(),
        )
        .fetch_optional(self.conn())
        .await
        .map_err(db_err)?;
        row.as_ref().map(Row::credential).transpose()
    }

    async fn list(
        &mut self,
        tenant: TenantId,
        subject: &SubjectId,
        page: &PageRequest,
    ) -> Result<Page<Credential>, AppError> {
        let (at, after) = match &page.after {
            Some(c) => {
                let (at, key) = parse_cursor(c)?;
                (Some(at), Some(key))
            }
            None => (None, None),
        };
        let rows = sqlx::query_as!(
            Row,
            r#"SELECT key_id, tenant_id, subject_id, kind, label, read_only, root_node_id,
                      secret_sealed, kek_version, password_hash, expires_at, created_at,
                      last_used_at
               FROM access_keys
               WHERE tenant_id = $1 AND subject_id = $2
                 AND ($3::timestamptz IS NULL OR (created_at, key_id) < ($3, $4::text))
               ORDER BY created_at DESC, key_id DESC
               LIMIT $5"#,
            tenant.as_uuid(),
            subject.as_str(),
            at,
            after,
            i64::from(page.limit) + 1,
        )
        .fetch_all(self.conn())
        .await
        .map_err(db_err)?;
        let mut items = rows
            .iter()
            .map(Row::credential)
            .collect::<Result<Vec<_>, _>>()?;
        let next = if items.len() > page.limit_usize() {
            items.truncate(page.limit_usize());
            items.last().map(cursor)
        } else {
            None
        };
        Ok(Page { items, next })
    }

    async fn find_active(
        &mut self,
        key_id: &KeyId,
        at: Timestamp,
    ) -> Result<Option<StoredCredential>, AppError> {
        let row = sqlx::query_as!(
            Row,
            r#"SELECT key_id, tenant_id, subject_id, kind, label, read_only, root_node_id,
                      secret_sealed, kek_version, password_hash, expires_at, created_at,
                      last_used_at
               FROM access_keys
               WHERE key_id = $1 AND (expires_at IS NULL OR expires_at > $2)"#,
            key_id.as_str(),
            at,
        )
        .fetch_optional(self.conn())
        .await
        .map_err(db_err)?;
        row.map(Row::stored).transpose()
    }

    async fn delete(&mut self, tenant: TenantId, key_id: &KeyId) -> Result<bool, AppError> {
        let done = sqlx::query!(
            "DELETE FROM access_keys WHERE tenant_id = $1 AND key_id = $2",
            tenant.as_uuid(),
            key_id.as_str(),
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        Ok(done.rows_affected() == 1)
    }

    async fn touch(&mut self, key_id: &KeyId, at: Timestamp) -> Result<bool, AppError> {
        let done = sqlx::query!(
            r#"UPDATE access_keys SET last_used_at = $2
               WHERE key_id = $1
                 AND (last_used_at IS NULL OR last_used_at < $2::timestamptz - interval '1 minute')"#,
            key_id.as_str(),
            at,
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        Ok(done.rows_affected() == 1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cursors_round_trip_and_malformed_ones_are_refused() {
        let credential = Credential {
            key_id: KeyId::generate(&[7; KeyId::RANDOM_BYTES]),
            tenant: TenantId::from_uuid(Uuid::nil()),
            subject: SubjectId::new("alice"),
            kind: CredentialKind::S3,
            label: "k".into(),
            read_only: false,
            root: None,
            expires_at: None,
            created_at: Timestamp::from_unix_timestamp(1_700_000_000).unwrap(),
            last_used_at: None,
        };
        let (at, key) = parse_cursor(&cursor(&credential)).unwrap();
        assert_eq!(at, credential.created_at);
        assert_eq!(key, credential.key_id.as_str());
        for bad in ["", "x|y", "12"] {
            assert!(parse_cursor(&PageCursor(bad.into())).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn secret_columns_hold_one_kind_of_secret() {
        let sealed = StoredSecret::Sealed {
            ciphertext: vec![1, 2],
            kek_version: 3,
        };
        assert_eq!(
            secret_columns(&sealed).unwrap(),
            (Some(&[1u8, 2][..]), Some(3), None)
        );
        let hashed = StoredSecret::PasswordHash("$argon2id$x".into());
        assert_eq!(
            secret_columns(&hashed).unwrap(),
            (None, None, Some("$argon2id$x"))
        );
    }
}
