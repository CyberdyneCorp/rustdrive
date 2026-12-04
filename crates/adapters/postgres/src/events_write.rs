//! `EventWriter`: appends to the transactional event log (design D9).

use async_trait::async_trait;
use rustdrive_application::AppError;
use rustdrive_application::ports::EventWriter;
use rustdrive_domain::{EventSeq, NewEvent, SubjectId};
use serde_json::Value;

use crate::error::db_err;
use crate::tx::PgTx;

#[async_trait]
impl EventWriter for PgTx {
    async fn append(&mut self, event: &NewEvent) -> Result<EventSeq, AppError> {
        // `at` and `xid` take their defaults: the database clock and the writing transaction.
        let seq = sqlx::query_scalar!(
            r#"INSERT INTO events (tenant_id, drive_id, node_id, actor_id, kind, payload, audited)
               VALUES ($1, $2, $3, $4, $5, $6, $7)
               RETURNING seq"#,
            event.tenant.as_uuid(),
            event.drive.map(|d| d.as_uuid()),
            event.node.map(|n| n.as_uuid()),
            event.actor.as_ref().map(SubjectId::as_str),
            event.kind.as_str(),
            Value::Object(event.payload.clone()),
            event.audited,
        )
        .fetch_one(self.conn())
        .await
        .map_err(db_err)?;
        self.appended(EventSeq(seq));
        Ok(EventSeq(seq))
    }
}
