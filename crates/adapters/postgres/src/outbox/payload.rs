//! The stored form of a relationship batch (`relationship_outbox.payload`) and of the objects
//! it changes (`objects`).
//!
//! ```json
//! {"ops": [{"op": "delete", "object": "file:<uuid>", "relation": "parent", "subject": "folder:<uuid>"},
//!          {"op": "write",  "object": "file:<uuid>", "relation": "viewer", "subject": "user:<subject>"}]}
//! ```
//!
//! A subject is `user:<subject>`, `org:<id>`, or an object (`group:<uuid>`, `folder:<uuid>`,
//! `drive:<uuid>`). Decoding rebuilds every relationship through the domain constructors, in
//! the entry's tenant, so a stored row cannot produce a relationship the domain would refuse.

use rustdrive_application::AppError;
use rustdrive_domain::{
    DriveId, DriveRole, GroupId, NodeId, ObjectRef, ObjectType, OrgId, RelSubject, Relationship,
    RelationshipBatch, RelationshipOp, ScopedSubject, ShareRole, Subject, SubjectId, SubjectRecord,
    TenantId,
};
use serde_json::{Value, json};
use uuid::Uuid;

/// `type:uuid`, the form of `objects` entries and of object subjects.
pub(super) fn object_text(object: ObjectRef) -> String {
    format!("{}:{}", object.ty().as_str(), object.id())
}

pub(super) fn encode(batch: &RelationshipBatch) -> Value {
    let ops: Vec<Value> = batch
        .ops()
        .iter()
        .map(|op| {
            let (kind, r) = match op {
                RelationshipOp::Write(r) => ("write", r),
                RelationshipOp::Delete(r) => ("delete", r),
            };
            json!({
                "op": kind,
                "object": object_text(r.object()),
                "relation": r.relation().as_str(),
                "subject": subject_text(r.subject()),
            })
        })
        .collect();
    json!({ "ops": ops })
}

fn subject_text(subject: &RelSubject) -> String {
    match subject {
        RelSubject::User(id) => format!("user:{id}"),
        RelSubject::Org(id) => format!("org:{id}"),
        RelSubject::Object(object) => object_text(*object),
    }
}

/// The batch stored for `tenant`.
pub(super) fn decode(tenant: TenantId, payload: &Value) -> Result<RelationshipBatch, AppError> {
    let ops = payload
        .get("ops")
        .and_then(Value::as_array)
        .ok_or_else(|| bad("no ops"))?;
    let ops = ops
        .iter()
        .map(|op| decode_op(tenant, op))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(RelationshipBatch::new(ops)?)
}

fn decode_op(tenant: TenantId, op: &Value) -> Result<RelationshipOp, AppError> {
    let field = |name: &str| {
        op.get(name)
            .and_then(Value::as_str)
            .ok_or_else(|| bad("an op misses a field"))
    };
    let object = object(tenant, field("object")?)?;
    let subject = subject(tenant, field("subject")?)?;
    let relationship = relationship(object, field("relation")?, &subject)?;
    match field("op")? {
        "write" => Ok(RelationshipOp::Write(relationship)),
        "delete" => Ok(RelationshipOp::Delete(relationship)),
        _ => Err(bad("unknown op")),
    }
}

/// A decoded subject: a user or organization, or an object.
enum Stored {
    Scoped(ScopedSubject),
    Object(ObjectRef),
}

fn relationship(
    object: ObjectRef,
    relation: &str,
    subject: &Stored,
) -> Result<Relationship, AppError> {
    let built = match (relation, subject) {
        ("parent", Stored::Object(parent)) => Relationship::parent(object, *parent),
        ("parent", _) => return Err(bad("a parent is an object")),
        (_, Stored::Object(_)) => return Err(bad("an object subject outside `parent`")),
        (relation, Stored::Scoped(who)) => scoped_relationship(object, relation, who)?,
    };
    Ok(built?)
}

fn scoped_relationship(
    object: ObjectRef,
    relation: &str,
    who: &ScopedSubject,
) -> Result<Result<Relationship, rustdrive_domain::DomainError>, AppError> {
    Ok(match relation {
        "owner" => Relationship::grant(object, ShareRole::Owner, who),
        "editor" | "editor_group" => Relationship::grant(object, ShareRole::Editor, who),
        "commenter" => Relationship::grant(object, ShareRole::Commenter, who),
        "viewer" | "viewer_group" | "viewer_org" => {
            Relationship::grant(object, ShareRole::Viewer, who)
        }
        "organizer" => Relationship::drive_role(object, DriveRole::Organizer, who),
        "member" if object.ty() == ObjectType::Group => Relationship::group_member(object, who),
        "member" | "member_group" | "org" => {
            Relationship::drive_role(object, DriveRole::Member, who)
        }
        _ => return Err(bad("unknown relation")),
    })
}

fn object(tenant: TenantId, text: &str) -> Result<ObjectRef, AppError> {
    let (ty, id) = text
        .split_once(':')
        .ok_or_else(|| bad("an object is type:id"))?;
    let id = Uuid::parse_str(id).map_err(|_| bad("an object id is a uuid"))?;
    Ok(match ty {
        "drive" => ObjectRef::drive(tenant, DriveId::from_uuid(id)),
        "folder" => ObjectRef::folder(tenant, NodeId::from_uuid(id)),
        "file" => ObjectRef::file(tenant, NodeId::from_uuid(id)),
        "group" => ObjectRef::group(tenant, GroupId::from_uuid(id)),
        _ => return Err(bad("unknown object type")),
    })
}

fn subject(tenant: TenantId, text: &str) -> Result<Stored, AppError> {
    let (ty, id) = text
        .split_once(':')
        .ok_or_else(|| bad("a subject is type:id"))?;
    let scoped = |subject: Subject| {
        let record = SubjectRecord { tenant, subject };
        ScopedSubject::resolve(tenant, Some(record)).map(Stored::Scoped)
    };
    Ok(match ty {
        "user" => scoped(Subject::User(SubjectId::new(id)))?,
        "org" => scoped(Subject::Org(OrgId::new(id)))?,
        "group" => {
            let group = Uuid::parse_str(id).map_err(|_| bad("a group id is a uuid"))?;
            scoped(Subject::Group(GroupId::from_uuid(group)))?
        }
        _ => Stored::Object(object(tenant, text)?),
    })
}

fn bad(what: &'static str) -> AppError {
    AppError::internal(format!("a stored relationship batch is malformed: {what}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t() -> TenantId {
        TenantId::from_uuid(Uuid::from_u128(0xA))
    }

    fn scoped(subject: Subject) -> ScopedSubject {
        ScopedSubject::resolve(
            t(),
            Some(SubjectRecord {
                tenant: t(),
                subject,
            }),
        )
        .unwrap()
    }

    fn id(n: u128) -> Uuid {
        Uuid::from_u128(n)
    }

    /// One relationship of every relation the model has.
    fn every_relation() -> Vec<Relationship> {
        let file = ObjectRef::file(t(), NodeId::from_uuid(id(1)));
        let folder = ObjectRef::folder(t(), NodeId::from_uuid(id(2)));
        let drive = ObjectRef::drive(t(), DriveId::from_uuid(id(3)));
        let group = ObjectRef::group(t(), GroupId::from_uuid(id(4)));
        let user = scoped(Subject::User(SubjectId::new("auth0|u:1")));
        let team = scoped(Subject::Group(GroupId::from_uuid(id(4))));
        let org = scoped(Subject::Org(OrgId::new("acme")));
        let mut out = vec![
            Relationship::parent(file, folder).unwrap(),
            Relationship::parent(folder, drive).unwrap(),
            Relationship::drive_role(drive, DriveRole::Organizer, &user).unwrap(),
            Relationship::drive_role(drive, DriveRole::Member, &user).unwrap(),
            Relationship::drive_role(drive, DriveRole::Member, &team).unwrap(),
            Relationship::drive_role(drive, DriveRole::Member, &org).unwrap(),
            Relationship::group_member(group, &user).unwrap(),
            Relationship::grant(folder, ShareRole::Editor, &team).unwrap(),
            Relationship::grant(folder, ShareRole::Viewer, &team).unwrap(),
            Relationship::grant(folder, ShareRole::Viewer, &org).unwrap(),
        ];
        for role in [
            ShareRole::Owner,
            ShareRole::Editor,
            ShareRole::Commenter,
            ShareRole::Viewer,
        ] {
            out.push(Relationship::grant(file, role, &user).unwrap());
        }
        out
    }

    #[test]
    fn every_relation_round_trips() {
        let ops: Vec<RelationshipOp> = every_relation()
            .into_iter()
            .enumerate()
            .map(|(i, r)| {
                if i % 2 == 0 {
                    RelationshipOp::Write(r)
                } else {
                    RelationshipOp::Delete(r)
                }
            })
            .collect();
        let batch = RelationshipBatch::new(ops).unwrap();
        let stored = encode(&batch);
        assert_eq!(decode(t(), &stored).unwrap(), batch);
        assert_eq!(stored["ops"][0]["object"], format!("file:{}", id(1)));
        assert_eq!(stored["ops"][0]["subject"], format!("folder:{}", id(2)));
    }

    #[test]
    fn malformed_payloads_are_internal_errors() {
        for payload in [
            json!({}),
            json!({"ops": []}),
            json!({"ops": [{"op": "write", "object": "file:x", "relation": "viewer", "subject": "user:u"}]}),
            json!({"ops": [{"op": "write", "object": format!("file:{}", id(1)), "relation": "nope", "subject": "user:u"}]}),
            json!({"ops": [{"op": "write", "object": format!("file:{}", id(1)), "relation": "parent", "subject": "user:u"}]}),
        ] {
            assert!(decode(t(), &payload).is_err(), "{payload}");
        }
    }
}
