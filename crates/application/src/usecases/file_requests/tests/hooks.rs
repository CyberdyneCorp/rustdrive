//! Pre-commit hooks on file-request uploads (task 5.8), anonymous ones included: a rejection
//! leaves no node, version, receipt or quarantine entry and returns the reason; the hook reads
//! the stored, not yet committed, content; accepted writes land on the quarantined file.

use std::sync::Arc;

use bytes::Bytes;
use rustdrive_domain::{EventKind, HookTrigger, Namespace, RunOutcome};
use serde_json::json;

use super::{PDF, env, pdfs};
use crate::error::{ErrorCode, ProblemExtra};
use crate::ports::RunReport;
use crate::ports::hook_runner::NoHooksRole;
use crate::usecases::hooks::tests::Observer;

#[tokio::test]
async fn a_rejected_request_upload_leaves_no_node_receipt_or_quarantine_entry() {
    let env = env().await;
    let created = env.create("bob", pdfs(None)).await;
    env.world
        .bind_hook("reject_executables", HookTrigger::PreCommit)
        .await;
    env.world
        .hooks
        .script(Ok(RunReport::rejected("receipts must be PDFs")));
    let nodes_before = env.world.uow.state().await.tree.nodes.len();

    let err = env
        .upload(&created.token, None, "receipt.pdf", PDF)
        .await
        .unwrap_err();

    assert_eq!(err.code(), ErrorCode::HookRejected);
    assert_eq!(
        err.extra(),
        Some(&ProblemExtra::Reason("receipts must be PDFs".into()))
    );
    let state = env.world.uow.state().await;
    assert_eq!(
        state.tree.nodes.len(),
        nodes_before,
        "no node, no subfolder"
    );
    assert!(state.versions.versions.is_empty());
    assert!(state.file_requests.uploads.is_empty(), "no receipt");
    drop(state);
    assert!(env.scan_jobs().await.is_empty(), "nothing quarantined");
    let runs = env.world.uow.state().await.hook_runs.runs;
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].outcome, RunOutcome::Rejected);
    assert_eq!(runs[0].node, None);
    let failed = env.world.uow.events_of(EventKind::HookFailed).await;
    assert_eq!(failed.len(), 1);
    assert_eq!(failed[0].node, Some(env.inbox.id), "the request's folder");
    assert_eq!(failed[0].payload["name"], "receipt.pdf");
}

#[tokio::test]
async fn the_hook_reads_the_stored_upload_before_it_is_committed() {
    let mut env = env().await;
    let created = env.create("bob", pdfs(None)).await;
    env.world
        .bind_hook("observer", HookTrigger::PreCommit)
        .await;
    let observer = Observer::new(&env.world);
    env.world.services.hooks = observer.clone();

    env.upload(&created.token, None, "receipt.pdf", PDF)
        .await
        .unwrap();

    let seen = observer.seen();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].1, Some(Bytes::from_static(b"%PDF-")));
}

#[tokio::test]
async fn accepted_writes_land_on_the_quarantined_file() {
    let env = env().await;
    let created = env.create("bob", pdfs(None)).await;
    env.world
        .bind_hook("classifier", HookTrigger::PreCommit)
        .await;
    env.world.hooks.script(Ok(RunReport {
        metadata: json!({ "kind": "receipt" }).as_object().cloned(),
        ..RunReport::no_op(HookTrigger::PreCommit)
    }));

    let receipt = env
        .upload(&created.token, None, "receipt.pdf", PDF)
        .await
        .unwrap();

    let state = env.world.uow.state().await;
    let namespace = Namespace::parse("hook.classifier").unwrap();
    let entry = &state.metadata.docs[&(env.world.tenant(), receipt.node, namespace)];
    assert_eq!(entry.doc.as_map()["kind"], "receipt");
    drop(state);
    assert_eq!(
        env.scan_jobs().await.len(),
        1,
        "still quarantined and scanned"
    );
}

#[tokio::test]
async fn without_a_hooks_role_a_fail_closed_binding_refuses_request_uploads() {
    let mut env = env().await;
    let created = env.create("bob", pdfs(None)).await;
    let mut binding = env.world.bind_hook("scanner", HookTrigger::PreCommit).await;
    env.world.services.hooks = Arc::new(NoHooksRole);

    let err = env
        .upload(&created.token, None, "a.pdf", PDF)
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::HookRejected);
    assert_eq!(env.scan_jobs().await.len(), 0);

    binding.fail_open = true;
    env.world.store_binding(binding).await;
    env.upload(&created.token, None, "a.pdf", PDF)
        .await
        .unwrap();
    assert_eq!(env.scan_jobs().await.len(), 1);
}
