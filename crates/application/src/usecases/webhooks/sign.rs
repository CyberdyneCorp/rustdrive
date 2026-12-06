//! Standard Webhooks signing: `webhook-id`, `webhook-timestamp` and `webhook-signature`
//! (`v1,` + base64 HMAC-SHA256 of `id.timestamp.body`) (decision C10).
//!
//! The body is `{"type": <kind>, "timestamp": <event time>, "data": <Change>}`, where `Change`
//! has the shape of the change feed's DTO: IDs and changed fields, never file content.

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use bytes::Bytes;
use hmac::{Hmac, KeyInit, Mac};
use rustdrive_domain::{Event, SubjectId, Timestamp};
use serde_json::{Value, json};
use sha2::Sha256;
use time::format_description::well_known::Rfc3339;

use crate::error::AppError;

pub const HEADER_ID: &str = "webhook-id";
pub const HEADER_TIMESTAMP: &str = "webhook-timestamp";
pub const HEADER_SIGNATURE: &str = "webhook-signature";

/// The `webhook-signature` of one attempt: `v1,` and the base64 HMAC-SHA256 under `key` of
/// `id.timestamp.body`, `timestamp` in Unix seconds.
pub fn signature(key: &[u8], id: &str, timestamp: i64, body: &[u8]) -> String {
    let mut mac =
        <Hmac<Sha256> as KeyInit>::new_from_slice(key).expect("HMAC accepts keys of any length");
    mac.update(format!("{id}.{timestamp}.").as_bytes());
    mac.update(body);
    format!("v1,{}", STANDARD.encode(mac.finalize().into_bytes()))
}

/// The headers of one attempt at `at`: the three Standard Webhooks headers and the content type.
pub fn headers(key: &[u8], id: &str, at: Timestamp, body: &[u8]) -> Vec<(String, String)> {
    let timestamp = at.unix_timestamp();
    vec![
        ("content-type".into(), "application/json".into()),
        (HEADER_ID.into(), id.to_owned()),
        (HEADER_TIMESTAMP.into(), timestamp.to_string()),
        (HEADER_SIGNATURE.into(), signature(key, id, timestamp, body)),
    ]
}

/// The JSON body delivered for `event`.
pub fn body(event: &Event) -> Result<Bytes, AppError> {
    let at = rfc3339(event.at)?;
    let data = json!({
        "kind": event.kind.as_str(),
        "fileId": event.node.map(|n| n.to_string()),
        "driveId": event.drive.map(|d| d.to_string()),
        "actor": event.actor.as_ref().map(SubjectId::as_str),
        "at": at,
        "fields": Value::Object(event.payload.clone()),
    });
    let body = json!({ "type": event.kind.as_str(), "timestamp": at, "data": data });
    serde_json::to_vec(&body)
        .map(Bytes::from)
        .map_err(|e| AppError::internal(format!("a webhook body does not serialize: {e}")))
}

fn rfc3339(at: Timestamp) -> Result<String, AppError> {
    at.format(&Rfc3339)
        .map_err(|e| AppError::internal(format!("an event time does not format: {e}")))
}

#[cfg(test)]
mod tests {
    use rustdrive_domain::{EventKind, EventSeq, NewEvent, NodeId, TenantId};
    use uuid::Uuid;

    use super::*;

    #[test]
    fn signatures_match_the_specification_example() {
        // The example of the Standard Webhooks specification (and its reference libraries).
        let key = STANDARD.decode("MfKQ9r8GKYqrTwjUPD8ILPZIo2LaLaSw").unwrap();
        let id = "msg_p5jXN8AQM9LWM0D4loKWxJek";
        let body = br#"{"test": 2432232314}"#;
        assert_eq!(
            signature(&key, id, 1_614_265_330, body),
            "v1,g0hM9SsE+OTPJTGt/tmIKtSyZlE3uFJELVlNIOLJ1OE="
        );
    }

    #[test]
    fn bodies_carry_the_change_and_no_content() {
        let tenant = TenantId::from_uuid(Uuid::from_u128(1));
        let node = NodeId::from_uuid(Uuid::from_u128(2));
        let new = NewEvent::new(tenant, EventKind::FileRenamed, Some(SubjectId::new("al")))
            .node_id(node)
            .change("name", "a.txt", "b.txt");
        let event = Event::stored(EventSeq(7), Timestamp::UNIX_EPOCH, new);
        let body: Value = serde_json::from_slice(&body(&event).unwrap()).unwrap();
        assert_eq!(body["type"], "file.renamed");
        assert_eq!(body["timestamp"], "1970-01-01T00:00:00Z");
        assert_eq!(body["data"]["kind"], "file.renamed");
        assert_eq!(body["data"]["fileId"], node.to_string());
        assert_eq!(body["data"]["driveId"], Value::Null);
        assert_eq!(body["data"]["actor"], "al");
        assert_eq!(body["data"]["fields"]["name"]["new"], "b.txt");
    }
}
