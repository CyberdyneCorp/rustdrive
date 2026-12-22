//! Asking, reading and deleting (task 3.2).

use rustdrive_domain::{Access, DriveRole, LabelName};

use super::*;
use crate::usecases::labels::{NewLabel, attach_label, create_label, delete_label};

#[tokio::test]
async fn a_text_is_described_once_and_reads_back() {
    let env = env().await;
    let file = env.upload("letter.txt", TEXT).await;
    assert_eq!(code(env.read(file.id).await), ErrorCode::NoInsights);
    env.queue(file.id).await;
    let waiting = env.read(file.id).await.unwrap();
    assert!(matches!(waiting, InsightsAnswer::Pending));
    assert_eq!(env.run_due().await, [Finished::Succeeded]);
    let view = env.view(file.id).await;
    assert_eq!(view.summary, "A file.");
    assert_eq!((view.language.as_str(), view.text.as_deref()), ("en", None));
    assert_eq!(
        (view.models, view.provider.as_str()),
        (vec!["fake".to_owned()], "test-gateway")
    );
    assert_eq!(view.version, file.current_version.unwrap());
    assert!(!view.truncated && !view.outdated);
    let again = env.ask(file.id).await.unwrap();
    assert!(matches!(again, InsightsAnswer::Ready(_)));
    assert_eq!(env.gateway.requests().len(), 1, "sent once");
}

/// The operator's switch, then the organization's: nothing is queued without either.
#[tokio::test]
async fn without_a_gateway_or_a_consent_the_answer_is_ai_off() {
    let mut env = unconsented().await;
    let file = env.upload("a.txt", TEXT).await;
    let ctx = env.world.ctx("alice");
    for enabled in [true, false] {
        env.world.services.settings.ai.enabled = enabled;
        assert_eq!(code(env.ask(file.id).await), ErrorCode::AiOff);
        assert_eq!(code(env.read(file.id).await), ErrorCode::AiOff);
        let deleted = delete_insights(env.s(), &ctx, file.id).await;
        assert_eq!(code(deleted), ErrorCode::AiOff);
    }
    assert_eq!(env.jobs().await.len(), 0);
}

/// Who may ask, read and delete, through a shared drive.
#[tokio::test]
async fn asking_and_deleting_need_write_access_and_reading_needs_read_access() {
    let env = env().await;
    let (drive, root) = env.world.shared_drive("Team", "alice").await;
    env.world
        .authz
        .grant_drive("victor", drive.id, Access::Read);
    env.world
        .add_member(drive.id, "edith", DriveRole::Member)
        .await;
    let file = env.upload_in(root.id, "a.txt", TEXT).await;
    let ctx = |who| env.world.ctx(who);

    for (who, refused) in [
        ("mallory", ErrorCode::NotFound),
        ("victor", ErrorCode::Forbidden),
    ] {
        let asked = request_insights(env.s(), &ctx(who), file.id).await;
        assert_eq!(code(asked), refused, "{who} asks");
        let deleted = delete_insights(env.s(), &ctx(who), file.id).await;
        assert_eq!(code(deleted), refused, "{who} deletes");
    }
    let read = read_insights(env.s(), &ctx("mallory"), file.id).await;
    assert_eq!(code(read), ErrorCode::NotFound);
    let denials = env.events(EventKind::AuthzDenied).await;
    assert_eq!(denials.len(), 5, "each is on record");
    assert_eq!(env.jobs().await.len(), 0, "nothing queued");

    let asked = request_insights(env.s(), &ctx("edith"), file.id).await;
    assert!(matches!(asked, Ok(InsightsAnswer::Pending)));
    env.run_due().await;
    let read = read_insights(env.s(), &ctx("victor"), file.id).await;
    assert!(matches!(read, Ok(InsightsAnswer::Ready(_))), "viewers read");
    let deleted = delete_insights(env.s(), &ctx("edith"), file.id).await;
    assert_eq!(deleted.unwrap().documents, 1);
}

#[tokio::test]
async fn a_token_without_the_scope_is_refused() {
    use rustdrive_domain::Scope;
    let env = env().await;
    let file = env.upload("a.txt", TEXT).await;
    let mut reader = env.world.ctx("alice");
    reader.scopes.retain(|s| *s == Scope::Read);
    let asked = request_insights(env.s(), &reader, file.id).await;
    assert_eq!(code(asked), ErrorCode::InsufficientScope);
    let deleted = delete_insights(env.s(), &reader, file.id).await;
    assert_eq!(code(deleted), ErrorCode::InsufficientScope);
}

#[tokio::test]
async fn confidential_trashed_shredded_and_unsupported_files_are_not_sent() {
    let env = env().await;
    let secret = env.folder("secret").await;
    let deep = env.upload_in(secret.id, "a.txt", TEXT).await;
    env.set_confidential(secret.id, true).await;
    assert_eq!(code(env.ask(deep.id).await), ErrorCode::AiNotAllowed);

    let archive = env.upload("a.zip", b"PK\x03\x04 an archive").await;
    assert!(!supports(&env.s().settings, &archive));
    assert_eq!(code(env.ask(archive.id).await), ErrorCode::AiNotAllowed);

    let trashed = env.upload("old.txt", b"an old text").await;
    env.trash(trashed.id).await;
    assert_eq!(code(env.ask(trashed.id).await), ErrorCode::Conflict);

    let shredded = env.upload("gone.txt", b"a shredded text").await;
    env.shred_file(&shredded).await;
    assert_eq!(
        code(env.ask(shredded.id).await),
        ErrorCode::ContentDestroyed
    );
    assert_eq!(env.jobs().await.len(), 0);
    assert_eq!(env.gateway.requests().len(), 0);
}

#[tokio::test]
async fn a_quarantined_file_cannot_be_asked_for() {
    let env = env().await;
    let file = env.upload("a.txt", TEXT).await;
    let state = env.world.uow.shared_state();
    state.lock().await.tree.quarantined.insert(file.id);
    assert_eq!(code(env.ask(file.id).await), ErrorCode::NotFound);
    assert_eq!(code(env.read(file.id).await), ErrorCode::NotFound);
    assert_eq!(env.jobs().await.len(), 0);
}

#[tokio::test]
async fn a_build_without_the_decoder_describes_text_only() {
    let mut env = env().await;
    env.world.services.settings.ai.pictures = false;
    let photo = env.upload("photo.png", PNG).await;
    assert_eq!(code(env.ask(photo.id).await), ErrorCode::AiNotAllowed);
    let text = env.upload("a.txt", TEXT).await;
    env.queue(text.id).await;
}

/// One content is sent once, whoever asks, through whichever file.
#[tokio::test]
async fn one_job_per_content_is_queued_and_counted() {
    let env = env().await;
    let first = env.upload("a.txt", TEXT).await;
    let copy = env.upload("b.txt", TEXT).await;
    for node in [first.id, first.id, copy.id] {
        env.queue(node).await;
    }
    assert_eq!(env.jobs().await.len(), 1);
    assert_eq!(env.counted().await, 1);
    env.run_due().await;
    assert_eq!(env.view(copy.id).await.summary, "A file.");
    assert_eq!(env.gateway.requests().len(), 1);
}

#[tokio::test]
async fn a_folder_made_confidential_hides_its_insights_until_it_is_not() {
    let env = env().await;
    let folder = env.folder("letters").await;
    let file = env.upload_in(folder.id, "a.txt", TEXT).await;
    env.make(file.id).await;
    env.set_confidential(folder.id, true).await;
    assert_eq!(code(env.read(file.id).await), ErrorCode::NoInsights);
    assert_eq!(code(env.ask(file.id).await), ErrorCode::AiNotAllowed);
    let ctx = env.world.ctx("alice");
    let deleted = delete_insights(env.s(), &ctx, file.id).await.unwrap();
    assert_eq!(deleted.records, 1, "removing them is always allowed");
}

/// AI3: what is sent is the content and names of the catalog, nothing about the file or who
/// asked.
#[tokio::test]
async fn a_request_holds_no_name_path_or_identifier() {
    let env = env().await;
    let folder = env.folder("Salaries-2026").await;
    let text = env.upload_in(folder.id, "raise-for-bob.txt", TEXT).await;
    let photo = env.upload_in(folder.id, "passport-carol.png", PNG).await;
    label(&env, "finance").await;
    env.make(text.id).await;
    env.make(photo.id).await;
    let requests = env.gateway.requests();
    assert_eq!(requests.len(), 3);
    let seen: Vec<String> = requests.iter().map(everything).collect();
    let tenant = env.world.tenant().to_string();
    let ids = [text.id, photo.id, folder.id].map(|id| id.to_string());
    let versions = [&text, &photo].map(|f| f.current_version.unwrap().to_string());
    let secrets = [
        "Salaries", "raise", "bob", "passport", "carol", "alice", &tenant,
    ];
    for sent in &seen {
        for secret in secrets
            .into_iter()
            .chain(ids.iter().chain(&versions).map(String::as_str))
        {
            assert!(!sent.contains(secret), "{secret} in {sent}");
        }
    }
    assert_eq!(seen[0], format!("{}finance", String::from_utf8_lossy(TEXT)));
}

/// All that a request hands to the gateway, as text.
fn everything(request: &GatewayRequest) -> String {
    use crate::ports::model_gateway::ModelContent;
    let picture = |jpeg: &[u8]| String::from_utf8_lossy(jpeg).into_owned();
    match request {
        GatewayRequest::Describe {
            content, labels, ..
        } => {
            let content = match content {
                ModelContent::Text(text) => text.clone(),
                ModelContent::Picture(p) => picture(&p.0),
            };
            let labels: String = labels.iter().map(LabelName::as_str).collect();
            content + &labels
        }
        GatewayRequest::Transcribe { picture: p, .. } => picture(&p.0),
        other => panic!("{other:?} is not about a file"),
    }
}

async fn label(env: &Env, name: &str) -> rustdrive_domain::Label {
    let cmd = NewLabel {
        name: name.into(),
        color: "#112233".into(),
    };
    create_label(env.s(), &env.world.admin_ctx("admin"), cmd)
        .await
        .unwrap()
}

/// AI7: suggestions come from the catalog, follow it, and attach nothing.
#[tokio::test]
async fn suggested_labels_come_from_the_catalog_and_are_not_attached() {
    let env = env().await;
    let (finance, letters) = (label(&env, "finance").await, label(&env, "letters").await);
    let used = env.upload("used.txt", b"a labelled text").await;
    let ctx = env.world.ctx("alice");
    attach_label(env.s(), &ctx, used.id, letters.id)
        .await
        .unwrap();
    let file = env.upload("a.txt", TEXT).await;
    let answer =
        r#"{"summary":"An invoice.","labels":["finance","approved","letters"],"language":"en"}"#;
    env.gateway.script(Ok(answer.into()));
    let view = env.make(file.id).await;
    assert_eq!(view.labels, [finance, letters.clone()]);
    let GatewayRequest::Describe { labels, .. } = &env.gateway.requests()[0] else {
        panic!("described");
    };
    let names: Vec<&str> = labels.iter().map(LabelName::as_str).collect();
    assert_eq!(names, ["letters", "finance"], "the most used first");
    let state = env.world.uow.state().await;
    assert_eq!(state.labels.on_nodes.len(), 1, "nothing attached");

    delete_label(env.s(), &env.world.admin_ctx("admin"), letters.id)
        .await
        .unwrap();
    assert_eq!(
        env.view(file.id).await.labels.len(),
        1,
        "gone from the catalog"
    );
}

#[tokio::test]
async fn deleted_insights_can_be_made_again() {
    let env = env().await;
    let file = env.upload("a.txt", TEXT).await;
    env.make(file.id).await;
    let document = env.document().await;
    let ctx = env.world.ctx("alice");
    let report = delete_insights(env.s(), &ctx, file.id).await.unwrap();
    assert_eq!((report.records, report.documents), (1, 1));
    assert!(!env.is_readable(document).await);
    let purged = env.events(EventKind::AiPurged).await;
    assert_eq!(purged.len(), 1);
    assert_eq!(purged[0].payload["cause"], "request");
    assert_eq!(purged[0].node, Some(file.id));
    let again = delete_insights(env.s(), &ctx, file.id).await;
    assert_eq!(code(again), ErrorCode::NoInsights);
    env.make(file.id).await;
    assert_eq!(env.counted().await, 2);
}

#[tokio::test]
async fn an_earlier_pipelines_insights_stay_and_are_marked() {
    let env = env().await;
    let file = env.upload("a.txt", TEXT).await;
    env.make(file.id).await;
    {
        let state = env.world.uow.shared_state();
        let mut state = state.lock().await;
        for record in state.insights.rows.values_mut() {
            record.pipeline_version = PIPELINE_VERSION - 1;
        }
    }
    assert!(env.view(file.id).await.outdated);
    let asked = env.ask(file.id).await.unwrap();
    assert!(matches!(asked, InsightsAnswer::Ready(view) if view.outdated));
    assert_eq!(env.gateway.requests().len(), 1, "nothing is sent for it");
}

// --- limits (3.7) ----------------------------------------------------------------------------

#[tokio::test]
async fn a_person_may_ask_for_twenty_files_a_minute() {
    let env = env().await;
    for n in 0..PERSON_RATE {
        let file = env
            .upload(&format!("{n}.txt"), format!("text {n}").as_bytes())
            .await;
        env.queue(file.id).await;
    }
    let one_more = env.upload("more.txt", b"one more").await;
    let err = env.ask(one_more.id).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::RateLimited);
    assert!(err.retry_after().is_some());
    env.advance(Duration::from_mins(1));
    env.queue(one_more.id).await;
}

#[tokio::test]
async fn an_organization_at_its_limit_waits_for_the_next_day() {
    let mut env = env().await;
    env.world.services.settings.ai.daily_files_per_tenant = 1;
    let (first, second) = (
        env.upload("a.txt", TEXT).await,
        env.upload("b.txt", b"another text").await,
    );
    env.make(first.id).await;
    let err = env.ask(second.id).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::AiLimit);
    let wait = err.retry_after().expect("until midnight");
    assert!(wait <= Duration::from_hours(24));
    assert_eq!(env.jobs().await.len(), 1, "nothing queued");
    let read = env.ask(first.id).await.unwrap();
    assert!(matches!(read, InsightsAnswer::Ready(_)), "costs nothing");
    env.advance(wait);
    env.queue(second.id).await;
}
