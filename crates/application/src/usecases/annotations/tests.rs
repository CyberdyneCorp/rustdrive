//! Annotation use cases over the in-memory fakes. Files are real simple uploads, so version 2
//! is a real new version.

use std::time::Duration;

use rustdrive_domain::{
    Access, DriveId, EventKind, Node, Scope, SubjectId, UploadTarget, VersionId,
};
use serde_json::{Value, json};

use super::*;
use crate::error::ErrorCode;
use crate::fakes::FakeWorld;
use crate::ports::page::PageRequest;
use crate::ports::{AnnotationFilter, Clock};
use crate::uow::UnitOfWork;
use crate::usecases::tree;
use crate::usecases::upload::testing::{provision_keys, upload_bytes, upload_to};

/// Alice's personal drive with `report.txt` (one version). Bob may write, Carol comment and
/// Rita read; Eve has no access.
struct Fixture {
    world: FakeWorld,
    drive: DriveId,
    root: Node,
    file: Node,
}

async fn fixture() -> Fixture {
    let world = FakeWorld::new();
    provision_keys(&world).await;
    let (drive, root) = world.personal_drive("alice").await;
    for (who, access) in [
        ("bob", Access::Write),
        ("carol", Access::Comment),
        ("rita", Access::Read),
    ] {
        world.authz.grant_drive(who, drive.id, access);
    }
    let file = upload_bytes(&world, &world.ctx("alice"), root.id, "report.txt", b"v1")
        .await
        .node;
    Fixture {
        world,
        drive: drive.id,
        root,
        file,
    }
}

fn text(start: u64, end: u64) -> Value {
    json!({"type": "text_range", "start": start, "end": end})
}

impl Fixture {
    async fn create(&self, who: &str, anchor: Value) -> Result<AnnotationView, AppError> {
        let cmd = CreateAnnotation {
            file: self.file.id,
            anchor,
            body: json!({"text": format!("note by {who}")}),
        };
        create_annotation(&self.world.services, &self.world.ctx(who), cmd).await
    }

    async fn created(&self, who: &str) -> Annotation {
        self.create(who, text(0, 4)).await.unwrap().annotation
    }

    fn at(&self, a: &Annotation) -> AnnotationRef {
        AnnotationRef {
            file: self.file.id,
            annotation: a.id,
        }
    }

    async fn update(
        &self,
        who: &str,
        a: &Annotation,
        body: Option<Value>,
        resolved: Option<bool>,
    ) -> Result<AnnotationView, AppError> {
        let change = UpdateAnnotation { body, resolved };
        update_annotation(
            &self.world.services,
            &self.world.ctx(who),
            self.at(a),
            change,
        )
        .await
    }

    async fn delete(&self, who: &str, a: &Annotation) -> Result<(), AppError> {
        delete_annotation(&self.world.services, &self.world.ctx(who), self.at(a)).await
    }

    async fn list(&self, who: &str, filter: AnnotationFilter) -> Vec<AnnotationView> {
        let page = PageRequest::first(100);
        let ctx = self.world.ctx(who);
        list_annotations(&self.world.services, &ctx, self.file.id, filter, &page)
            .await
            .unwrap()
            .items
    }

    async fn new_version(&self) -> VersionId {
        let target = UploadTarget::NewVersion { file: self.file.id };
        let ctx = self.world.ctx("alice");
        upload_to(&self.world, &ctx, target, b"v2").await.version.id
    }

    async fn events(&self, kind: EventKind) -> Vec<rustdrive_domain::Event> {
        self.world.uow.events_of(kind).await
    }
}

fn code<T: std::fmt::Debug>(result: Result<T, AppError>) -> ErrorCode {
    result.unwrap_err().code()
}

mod create {
    use super::*;

    #[tokio::test]
    async fn a_commenter_annotates_the_current_version() {
        let f = fixture().await;
        let anchor = json!({"type": "bbox", "page": 3, "x": 0.12, "y": 0.4, "w": 0.2, "h": 0.05});
        let view = f.create("carol", anchor.clone()).await.unwrap();

        let a = &view.annotation;
        assert!(view.on_current_version);
        assert_eq!(Some(a.version), f.file.current_version);
        assert_eq!(a.author, SubjectId::new("carol"));
        assert_eq!(a.created_at, f.world.clock.now());
        assert_eq!(a.anchor.to_json(), anchor);
        assert_eq!(a.body.as_map()["text"], "note by carol");
        assert_eq!((a.edited_at, a.resolution.clone()), (None, None));
        let stored = f.world.uow.state().await.annotations.annotations;
        assert_eq!(stored.values().next(), Some(a));
    }

    #[tokio::test]
    async fn a_reader_is_forbidden_and_a_stranger_finds_nothing() {
        let f = fixture().await;
        assert_eq!(
            code(f.create("rita", text(0, 1)).await),
            ErrorCode::Forbidden
        );
        assert_eq!(code(f.create("eve", text(0, 1)).await), ErrorCode::NotFound);
        let mut read_only = f.world.ctx("alice");
        read_only.scopes.remove(&Scope::Write);
        let cmd = CreateAnnotation {
            file: f.file.id,
            anchor: text(0, 1),
            body: json!({}),
        };
        let denied = create_annotation(&f.world.services, &read_only, cmd).await;
        assert_eq!(code(denied), ErrorCode::InsufficientScope);
        assert!(f.world.uow.state().await.annotations.annotations.is_empty());
    }

    #[tokio::test]
    async fn bad_anchors_are_422_and_bad_bodies_400_or_413() {
        let f = fixture().await;
        for anchor in [
            json!({"type": "time_range", "start_ms": 5000, "end_ms": 1000}),
            json!({"type": "polygon"}),
            json!({"type": "bbox", "page": 1, "x": 0.9, "y": 0, "w": 0.2, "h": 0.1}),
            json!("text_range"),
        ] {
            assert_eq!(
                code(f.create("alice", anchor).await),
                ErrorCode::InvalidAnchor
            );
        }
        let ctx = f.world.ctx("alice");
        let with_body = |body: Value| CreateAnnotation {
            file: f.file.id,
            anchor: text(0, 1),
            body,
        };
        let s = &f.world.services;
        let not_object = create_annotation(s, &ctx, with_body(json!("typo"))).await;
        assert_eq!(code(not_object), ErrorCode::InvalidRequest);
        let huge = json!({"t": "x".repeat(33 * 1024)});
        let too_large = create_annotation(s, &ctx, with_body(huge)).await;
        assert_eq!(code(too_large), ErrorCode::PayloadTooLarge);
        assert_eq!(f.events(EventKind::AnnotationCreated).await.len(), 0);
    }

    #[tokio::test]
    async fn folders_are_400_and_trashed_files_409() {
        let f = fixture().await;
        let ctx = f.world.ctx("alice");
        let cmd = CreateAnnotation {
            file: f.root.id,
            anchor: text(0, 1),
            body: json!({}),
        };
        let on_folder = create_annotation(&f.world.services, &ctx, cmd).await;
        assert_eq!(code(on_folder), ErrorCode::InvalidRequest);
        tree::trash_node(&f.world.services, &ctx, f.file.id)
            .await
            .unwrap();
        assert_eq!(
            code(f.create("alice", text(0, 1)).await),
            ErrorCode::Conflict
        );
    }

    #[tokio::test]
    async fn a_file_without_content_is_409() {
        let f = fixture().await;
        let shared = f.world.uow.shared_state();
        let mut state = shared.lock().await;
        state
            .tree
            .nodes
            .get_mut(&f.file.id)
            .unwrap()
            .current_version = None;
        drop(state);
        assert_eq!(
            code(f.create("alice", text(0, 1)).await),
            ErrorCode::Conflict
        );
        assert_eq!(f.events(EventKind::AnnotationCreated).await.len(), 0);
    }

    #[tokio::test]
    async fn the_created_event_names_the_annotation_without_its_body() {
        let f = fixture().await;
        let a = f.created("carol").await;
        let events = f.events(EventKind::AnnotationCreated).await;
        assert_eq!(events.len(), 1);
        let e = &events[0];
        assert_eq!(e.node, Some(f.file.id));
        assert_eq!(e.drive, Some(f.drive));
        assert_eq!(e.actor, Some(SubjectId::new("carol")));
        assert!(!e.audited);
        assert_eq!(
            Value::Object(e.payload.clone()),
            json!({
                "annotation_id": a.id.to_string(),
                "version_id": a.version.to_string(),
                "anchor_type": "text_range",
            })
        );
    }
}

mod read {
    use super::*;

    #[tokio::test]
    async fn annotations_survive_a_new_version_and_filter_by_version() {
        let f = fixture().await;
        let v1 = f.file.current_version.unwrap();
        let first = f.created("alice").await;
        let v2 = f.new_version().await;
        f.world.clock.advance(Duration::from_secs(1));
        let second = f.created("carol").await;

        let all = f.list("rita", AnnotationFilter::default()).await;
        let summary: Vec<_> = all
            .iter()
            .map(|v| (v.annotation.id, v.annotation.version, v.on_current_version))
            .collect();
        assert_eq!(
            summary,
            [(first.id, v1, false), (second.id, v2, true)],
            "oldest first, each marked against the current version"
        );
        let only_v1 = AnnotationFilter {
            version: Some(v1),
            ..AnnotationFilter::default()
        };
        let listed = f.list("rita", only_v1).await;
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].annotation.id, first.id);

        let get = get_annotation(&f.world.services, &f.world.ctx("rita"), f.at(&first)).await;
        assert!(!get.unwrap().on_current_version);
    }

    #[tokio::test]
    async fn lists_page_and_answer_404_without_read_access() {
        let f = fixture().await;
        for _ in 0..3 {
            f.created("alice").await;
            f.world.clock.advance(Duration::from_secs(1));
        }
        let s = &f.world.services;
        let ctx = f.world.ctx("rita");
        let none = AnnotationFilter::default();
        let first = list_annotations(s, &ctx, f.file.id, none, &PageRequest::first(2))
            .await
            .unwrap();
        assert_eq!(first.items.len(), 2);
        let rest = PageRequest::after(first.next.unwrap(), 2);
        let second = list_annotations(s, &ctx, f.file.id, none, &rest)
            .await
            .unwrap();
        assert_eq!((second.items.len(), second.next), (1, None));

        let eve = f.world.ctx("eve");
        let page = PageRequest::first(2);
        let listed = list_annotations(s, &eve, f.file.id, none, &page).await;
        assert_eq!(code(listed), ErrorCode::NotFound);
        let a = &first.items[0].annotation;
        assert_eq!(
            code(get_annotation(s, &eve, f.at(a)).await),
            ErrorCode::NotFound
        );
        let folder = list_annotations(s, &ctx, f.root.id, none, &page).await;
        assert_eq!(code(folder), ErrorCode::InvalidRequest);
    }

    #[tokio::test]
    async fn an_annotation_of_another_file_is_not_found() {
        let f = fixture().await;
        let a = f.created("alice").await;
        let alice = f.world.ctx("alice");
        let other = upload_bytes(&f.world, &alice, f.root.id, "other.txt", b"x").await;
        let elsewhere = AnnotationRef {
            file: other.node.id,
            annotation: a.id,
        };
        let s = &f.world.services;
        assert_eq!(
            code(get_annotation(s, &alice, elsewhere).await),
            ErrorCode::NotFound
        );
        let resolve = UpdateAnnotation {
            resolved: Some(true),
            ..UpdateAnnotation::default()
        };
        let updated = update_annotation(s, &alice, elsewhere, resolve).await;
        assert_eq!(code(updated), ErrorCode::NotFound);
        assert_eq!(
            code(delete_annotation(s, &alice, elsewhere).await),
            ErrorCode::NotFound
        );
    }
}

mod update {
    use super::*;

    #[tokio::test]
    async fn the_author_edits_the_body_and_others_are_forbidden() {
        let f = fixture().await;
        let a = f.created("carol").await;
        f.world.clock.advance(Duration::from_secs(5));
        let edited = f
            .update("carol", &a, Some(json!({"text": "fixed"})), None)
            .await
            .unwrap()
            .annotation;
        assert_eq!(edited.body.as_map()["text"], "fixed");
        assert_eq!(edited.edited_at, Some(f.world.clock.now()));

        let by_owner = f.update("alice", &a, Some(json!({"text": "mine"})), None);
        assert_eq!(code(by_owner.await), ErrorCode::Forbidden);
        let by_reader = f.update("rita", &a, None, Some(true));
        assert_eq!(code(by_reader.await), ErrorCode::Forbidden);
        let by_stranger = f.update("eve", &a, None, Some(true));
        assert_eq!(code(by_stranger.await), ErrorCode::NotFound);
        let bad_body = f.update("carol", &a, Some(json!([1])), None);
        assert_eq!(code(bad_body.await), ErrorCode::InvalidRequest);

        let events = f.events(EventKind::AnnotationUpdated).await;
        assert_eq!(events.len(), 1);
        assert!(!events[0].payload.contains_key("body"));
        assert!(!format!("{:?}", events[0].payload).contains("fixed"));
    }

    #[tokio::test]
    async fn a_body_edit_by_someone_else_is_an_audited_denial() {
        let f = fixture().await;
        let a = f.created("carol").await;
        let by_bob = f.update("bob", &a, Some(json!({"text": "mine"})), Some(true));
        assert_eq!(code(by_bob.await), ErrorCode::Forbidden);

        let denials = f.events(EventKind::AuthzDenied).await;
        let denial = denials.last().unwrap();
        assert_eq!(denial.actor, Some(SubjectId::new("bob")));
        assert_eq!(denial.payload["operation"], "annotation.edit_body");
        assert_eq!(denial.payload["needed"], "comment");
        assert_eq!(denial.payload["target"], f.file.id.to_string());
        let stored = f.world.uow.state().await.annotations.annotations;
        assert_eq!(stored.values().next(), Some(&a));
        assert_eq!(f.events(EventKind::AnnotationResolved).await.len(), 0);
    }

    #[tokio::test]
    async fn any_commenter_resolves_and_reopens() {
        let f = fixture().await;
        let a = f.created("alice").await;
        let resolved = f.update("carol", &a, None, Some(true)).await.unwrap();
        let resolution = resolved.annotation.resolution.clone().unwrap();
        assert_eq!(resolution.by, SubjectId::new("carol"));
        assert_eq!(resolution.at, f.world.clock.now());
        let open = AnnotationFilter {
            resolved: Some(false),
            ..AnnotationFilter::default()
        };
        assert_eq!(f.list("rita", open).await.len(), 0);

        // Resolving again changes nothing and writes nothing.
        let again = f.update("bob", &a, None, Some(true)).await.unwrap();
        assert_eq!(again.annotation.resolution, Some(resolution));
        assert_eq!(f.events(EventKind::AnnotationResolved).await.len(), 1);

        let reopened = f.update("bob", &a, None, Some(false)).await.unwrap();
        assert_eq!(reopened.annotation.resolution, None);
        assert_eq!(f.list("rita", open).await.len(), 1);
        let events = f.events(EventKind::AnnotationReopened).await;
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].actor, Some(SubjectId::new("bob")));
        assert_eq!(f.events(EventKind::AnnotationUpdated).await.len(), 0);
    }

    #[tokio::test]
    async fn one_request_edits_and_resolves_with_one_event_each() {
        let f = fixture().await;
        let a = f.created("alice").await;
        let view = f
            .update("alice", &a, Some(json!({"text": "done"})), Some(true))
            .await
            .unwrap();
        assert!(view.annotation.resolution.is_some());
        assert_eq!(f.events(EventKind::AnnotationUpdated).await.len(), 1);
        assert_eq!(f.events(EventKind::AnnotationResolved).await.len(), 1);

        f.world.clock.advance(Duration::from_secs(1));
        let same = f.update("alice", &a, Some(json!({"text": "done"})), None);
        assert_eq!(same.await.unwrap().annotation, view.annotation);
        assert_eq!(f.events(EventKind::AnnotationUpdated).await.len(), 1);
    }

    #[tokio::test]
    async fn a_trashed_files_annotations_are_read_only() {
        let f = fixture().await;
        let a = f.created("alice").await;
        let alice = f.world.ctx("alice");
        tree::trash_node(&f.world.services, &alice, f.file.id)
            .await
            .unwrap();
        let resolve = f.update("alice", &a, None, Some(true));
        assert_eq!(code(resolve.await), ErrorCode::Conflict);
        assert_eq!(code(f.delete("alice", &a).await), ErrorCode::Conflict);
        assert_eq!(f.list("alice", AnnotationFilter::default()).await.len(), 1);
    }
}

mod delete {
    use super::*;

    #[tokio::test]
    async fn the_author_or_a_manager_deletes() {
        let f = fixture().await;
        let by_carol = f.created("carol").await;
        let by_bob = f.created("bob").await;

        assert_eq!(
            code(f.delete("rita", &by_carol).await),
            ErrorCode::Forbidden
        );
        assert_eq!(code(f.delete("bob", &by_carol).await), ErrorCode::Forbidden);
        assert_eq!(code(f.delete("eve", &by_carol).await), ErrorCode::NotFound);
        f.delete("carol", &by_carol).await.unwrap();
        f.delete("alice", &by_bob).await.unwrap();
        assert!(f.world.uow.state().await.annotations.annotations.is_empty());
        assert_eq!(
            code(f.delete("carol", &by_carol).await),
            ErrorCode::NotFound
        );

        let events = f.events(EventKind::AnnotationDeleted).await;
        assert_eq!(events.len(), 2);
        assert!(events.iter().all(|e| e.audited));
        assert_eq!(events[1].actor, Some(SubjectId::new("alice")));
        assert_eq!(events[1].payload["annotation_id"], by_bob.id.to_string());
    }

    #[tokio::test]
    async fn an_author_who_lost_comment_access_cannot_delete() {
        let f = fixture().await;
        let a = f.created("carol").await;
        f.world.authz.grant_drive("carol", f.drive, Access::Read);
        assert_eq!(code(f.delete("carol", &a).await), ErrorCode::Forbidden);
        let denials = f.events(EventKind::AuthzDenied).await;
        assert_eq!(denials.last().unwrap().payload["needed"], "comment");
    }
}

/// C15: a quarantined file is invisible, so are its annotations.
#[tokio::test]
async fn a_quarantined_files_annotations_are_not_found() {
    let f = fixture().await;
    let a = f.created("carol").await;
    let mut tx = f.world.uow.begin().await.unwrap();
    tx.tree()
        .quarantine(f.world.tenant(), f.file.id)
        .await
        .unwrap();
    tx.commit().await.unwrap();

    let (s, ctx) = (&f.world.services, f.world.ctx("alice"));
    let page = PageRequest::first(10);
    let listed = list_annotations(s, &ctx, f.file.id, AnnotationFilter::default(), &page);
    assert_eq!(code(listed.await), ErrorCode::NotFound);
    assert_eq!(
        code(get_annotation(s, &ctx, f.at(&a)).await),
        ErrorCode::NotFound
    );
    assert_eq!(
        code(f.create("alice", text(0, 1)).await),
        ErrorCode::NotFound
    );
    let resolve = f.update("carol", &a, None, Some(true));
    assert_eq!(code(resolve.await), ErrorCode::NotFound);
    assert_eq!(code(f.delete("carol", &a).await), ErrorCode::NotFound);
    assert_eq!(f.world.uow.state().await.annotations.annotations.len(), 1);
}
