//! The `ai.process` job (task 3.3): every row of AI15's table, and what surrounds a request.

use rustdrive_domain::{ThumbnailReason, TokenUsage};

use super::testing::{Meanwhile, SlowGateway};
use super::*;
use crate::fakes::{FAKE_USAGE, FakeThumbnailRenderer};
use crate::jobs::JobHandler as _;
use crate::ports::job_queue::JobState;
use crate::ports::model_gateway::{ModelOperation, OutputBudget};
use crate::ports::{RenderedThumbnail, Rendering};

/// The renderer of `env`'s job, to be scripted.
fn renderer(env: &mut Env) -> Arc<FakeThumbnailRenderer> {
    let renderer = Arc::new(FakeThumbnailRenderer::default());
    env.job.renderer = Some(renderer.clone());
    renderer
}

#[tokio::test]
async fn a_picture_is_redrawn_then_transcribed_and_described() {
    let mut env = env().await;
    let photo = env.upload("scan.png", PNG).await;
    let jpeg = bytes::Bytes::from_static(b"\xFF\xD8\xFF redrawn");
    renderer(&mut env).script(Ok(Rendering::Ready(RenderedThumbnail {
        jpeg: jpeg.clone(),
        width: 9,
        height: 9,
    })));
    env.gateway.script(Ok("Dear Ann".into()));
    let view = env.make(photo.id).await;
    assert_eq!(view.text.as_deref(), Some("Dear Ann"));
    let requests = env.gateway.requests();
    assert!(
        matches!(&requests[..], [
            GatewayRequest::Transcribe { picture, .. },
            GatewayRequest::Describe { .. },
        ] if picture.0 == jpeg),
        "{requests:?}"
    );
    let sent = env.events(EventKind::AiContentSent).await;
    let operations: Vec<_> = sent
        .iter()
        .map(|e| e.payload["operation"].clone())
        .collect();
    assert_eq!(operations, ["transcribe", "describe_picture"]);
    assert!(sent.iter().all(|e| e.payload["bytes"] == jpeg.len()));
}

#[tokio::test]
async fn a_picture_without_text_has_a_summary_only() {
    let env = env().await;
    let photo = env.upload("photo.png", PNG).await;
    env.gateway
        .script(Ok(rustdrive_domain::model_answer::NO_TEXT_ANSWER.into()));
    let view = env.make(photo.id).await;
    assert_eq!((view.text, view.summary.as_str()), (None, "A file."));
}

/// AI6: the bytes decide, not the name.
#[tokio::test]
async fn the_type_is_decided_from_the_content() {
    let env = env().await;
    let picture = env.upload("notes.txt", PNG).await;
    env.make(picture.id).await;
    let first = &env.gateway.requests()[0];
    assert!(
        matches!(first, GatewayRequest::Transcribe { .. }),
        "{first:?}"
    );
}

#[tokio::test]
async fn a_long_text_is_cut_and_marked() {
    let mut env = env().await;
    env.job.max_text_bytes = 8;
    let file = env.upload("a.txt", TEXT).await;
    assert!(env.make(file.id).await.truncated);
    let requests = env.gateway.requests();
    let [GatewayRequest::Describe { content, .. }] = &requests[..] else {
        panic!("{requests:?}");
    };
    let text = crate::ports::model_gateway::ModelContent::Text("Dear Ann".into());
    assert_eq!(*content, text);
}

/// AI16: written before the request, with who, what and how much, and still there when the
/// gateway fails.
#[tokio::test]
async fn a_transfer_is_on_record_before_the_file_leaves() {
    let env = env().await;
    let file = env.upload("a.txt", TEXT).await;
    let uow = env.world.uow.clone();
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let gateway = {
        let seen = seen.clone();
        let look: Meanwhile = Box::pin(async move {
            let events = uow.events_of(EventKind::AiContentSent).await;
            *seen.lock().unwrap() = events;
        });
        SlowGateway::new(0, look)
    };
    gateway.inner.script(Err(GatewayError::Unreachable));
    env.queue(file.id).await;
    let job = ai_job(env.s(), Arc::new(gateway));
    run_ai_jobs(env.s(), &job).await;
    let events = seen.lock().unwrap().clone();
    assert_eq!(events.len(), 1, "committed before the answer");
    let event = &events[0];
    assert!(event.audited);
    assert_eq!(event.actor, Some(SubjectId::new("alice")));
    assert_eq!(event.node, Some(file.id));
    let version = file.current_version.unwrap().to_string();
    assert_eq!(event.payload["version"], version);
    assert_eq!(event.payload["provider"], "test-gateway");
    assert_eq!(event.payload["operation"], "describe_text");
    assert_eq!(event.payload["bytes"], TEXT.len());
    assert_eq!(env.sent().await, 1, "still there after the failure");
}

/// Without the audit entry nothing is sent.
#[tokio::test]
async fn nothing_is_sent_when_the_transfer_cannot_be_recorded() {
    let env = env().await;
    let file = env.upload("a.txt", TEXT).await;
    env.queue(file.id).await;
    // The claim commits first, then the audit entry.
    env.world.uow.fail_commit_number(2);
    let finished = env.run_due().await;
    assert!(
        matches!(finished[..], [Finished::Retrying(_)]),
        "{finished:?}"
    );
    assert_eq!(env.gateway.requests().len(), 0);
}

// --- AI15's table ----------------------------------------------------------------------------

#[tokio::test]
async fn a_fault_of_the_file_is_recorded_and_not_tried_again() {
    let cases: [(&str, &[u8], InsightReason); 3] = [
        ("empty.txt", b"  \n ", InsightReason::NoText),
        (
            "binary.txt",
            b"\xFE\x00\x01\x02 not text",
            InsightReason::Unsupported,
        ),
        ("nul.txt", b"a\0b", InsightReason::Unsupported),
    ];
    for (name, content, reason) in cases {
        let env = env().await;
        let file = env.upload(name, content).await;
        env.queue(file.id).await;
        assert_eq!(env.run_due().await, [Finished::Succeeded], "{name}");
        assert_refused(&env, &file, reason).await;
    }
}

/// Refused for `reason`, nothing sent, and nothing queued however often somebody asks, until a
/// newer pipeline.
async fn assert_refused(env: &Env, file: &Node, reason: InsightReason) {
    assert_eq!(env.outcome().await, InsightOutcome::Refused { reason });
    env.advance(Duration::from_hours(48));
    let answer = env.ask(file.id).await.unwrap();
    let refused = |answer: &InsightsAnswer| matches!(answer, InsightsAnswer::NotMade { reason: r, retry_at: None } if *r == reason);
    assert!(refused(&answer), "{answer:?}");
    assert!(refused(&env.read(file.id).await.unwrap()));
    assert_eq!(env.run_due().await.len(), 0);
    assert_eq!(env.gateway.requests().len(), 0, "{reason}: nothing sent");
    assert_eq!(env.sent().await, 0);
    {
        let state = env.world.uow.shared_state();
        let mut state = state.lock().await;
        let mut records = state.insights.rows.values_mut();
        records.next().unwrap().pipeline_version = PIPELINE_VERSION - 1;
    }
    env.queue(file.id).await;
}

#[tokio::test]
async fn every_refusal_of_the_decoder_is_the_files_fault_except_a_timeout() {
    for reason in ThumbnailReason::ALL
        .iter()
        .copied()
        .filter(|r| r.is_the_files_fault())
    {
        let mut env = env().await;
        renderer(&mut env).script(Ok(Rendering::Refused(reason)));
        let photo = env.upload("photo.png", PNG).await;
        env.queue(photo.id).await;
        assert_eq!(env.run_due().await, [Finished::Succeeded], "{reason}");
        let expected = InsightReason::parse(reason.as_str()).expect("the same names");
        assert_refused(&env, &photo, expected).await;
    }
}

#[tokio::test]
async fn a_bad_answer_is_asked_for_once_more_with_more_room() {
    let env = env().await;
    let file = env.upload("a.txt", TEXT).await;
    env.gateway.script(Ok("Sure! Here is the summary".into()));
    assert_eq!(env.make(file.id).await.summary, "A file.");
    let budgets = budgets(&env);
    assert_eq!(budgets, [OutputBudget::Normal, OutputBudget::Larger]);
    assert_eq!(env.sent().await, 2, "one entry per request");
    let twice = TokenUsage {
        input: 2 * FAKE_USAGE.input,
        output: 2 * FAKE_USAGE.output,
    };
    assert_eq!(env.records().await[0].tokens, twice);
    assert_eq!(tokens_today(&env).await, twice);
}

fn budgets(env: &Env) -> Vec<OutputBudget> {
    let requests = env.gateway.requests().into_iter();
    let budget = |request| match request {
        GatewayRequest::Describe { budget, .. } | GatewayRequest::Transcribe { budget, .. } => {
            Some(budget)
        }
        _ => None,
    };
    requests.filter_map(budget).collect()
}

async fn tokens_today(env: &Env) -> TokenUsage {
    let state = env.world.uow.state().await;
    state.ai_usage.values().next().expect("a day").tokens
}

#[tokio::test]
async fn two_bad_answers_are_a_failure_for_an_hour() {
    for answer in ["", "not json", r#"{"summary":"cut off"#] {
        let env = env().await;
        let file = env.upload("a.txt", TEXT).await;
        for _ in 0..2 {
            env.gateway.script(Ok(answer.into()));
        }
        env.queue(file.id).await;
        assert_eq!(env.run_due().await, [Finished::Succeeded]);
        assert_eq!(env.gateway.requests().len(), 2, "no third request");
        let failed = env.ask(file.id).await.unwrap();
        let InsightsAnswer::NotMade { reason, retry_at } = failed else {
            panic!("{failed:?}");
        };
        assert_eq!(reason, InsightReason::BadAnswer);
        assert!(retry_at.is_some());
        let blobs = env.world.uow.state().await.blobs.blobs.len();
        assert_eq!(blobs, 1, "nothing but the failure is stored");
        env.advance(Duration::from_hours(1));
        env.make(file.id).await;
    }
}

#[tokio::test]
async fn an_outage_ends_the_job_with_a_file_that_waits() {
    let asked_to_wait = GatewayError::Unavailable {
        status: 429,
        retry_after: Some(Duration::from_mins(20)),
    };
    let default = WAIT_FOR_GATEWAY;
    let cases = [
        (
            GatewayError::Unreachable,
            InsightReason::GatewayDown,
            default,
        ),
        (GatewayError::TimedOut, InsightReason::GatewayDown, default),
        (unavailable(503), InsightReason::GatewayDown, default),
        (unavailable(429), InsightReason::GatewayBusy, default),
        (
            asked_to_wait,
            InsightReason::GatewayBusy,
            Duration::from_mins(20),
        ),
        (
            GatewayError::KeyRefused { status: 401 },
            InsightReason::GatewayRefused,
            default,
        ),
    ];
    for (error, expected, wait) in cases {
        let env = env().await;
        let file = env.upload("a.txt", TEXT).await;
        env.gateway.script(Err(error));
        env.queue(file.id).await;
        assert_eq!(env.run_due().await, [Finished::Succeeded], "{error}");
        let InsightOutcome::Waiting {
            reason,
            retry_at,
            request,
        } = env.outcome().await
        else {
            panic!("{error}: waits");
        };
        assert_eq!((reason, retry_at), (expected, env.world.clock.now() + wait));
        assert_eq!(
            (request.node, request.by),
            (file.id, SubjectId::new("alice"))
        );
        for answer in [env.ask(file.id).await, env.read(file.id).await] {
            assert!(matches!(answer, Ok(InsightsAnswer::Pending)), "{answer:?}");
        }
        assert_eq!(env.run_due().await.len(), 0, "no job for it yet");
        env.advance(wait);
        env.make(file.id).await;
        assert_eq!(env.counted().await, 1, "counted once");
    }
}

/// A status that blames the request, not the gateway.
#[tokio::test]
async fn a_refused_request_is_a_failure_for_an_hour() {
    let env = env().await;
    let file = env.upload("a.txt", TEXT).await;
    env.gateway
        .script(Err(GatewayError::Refused { status: 400 }));
    env.queue(file.id).await;
    assert_eq!(env.run_due().await, [Finished::Succeeded]);
    let outcome = env.outcome().await;
    assert!(matches!(
        outcome,
        InsightOutcome::Failed {
            reason: InsightReason::Error,
            ..
        }
    ));
}

/// After five outages in a row nothing is sent; one sample per minute asks whether the gateway
/// is back, and its answer lets the files through.
#[tokio::test]
async fn an_open_breaker_sends_a_probe_a_minute_and_no_file() {
    let env = env().await;
    let mut files = Vec::new();
    for n in 0..8 {
        files.push(
            env.upload(&format!("{n}.txt"), format!("text {n}").as_bytes())
                .await,
        );
        env.queue(files[n].id).await;
    }
    for _ in 0..=OUTAGES_TO_OPEN {
        env.gateway.script(Err(GatewayError::Unreachable));
    }
    assert_eq!(env.run_due().await.len(), 8);
    let opened = OUTAGES_TO_OPEN as usize;
    assert_eq!(
        env.gateway.requests().len(),
        opened,
        "the rest was held back"
    );
    assert_eq!(env.sent().await, opened, "and not recorded as sent");
    let records = env.records().await;
    assert_eq!(records.len(), 8);
    assert!(
        records
            .iter()
            .all(|r| matches!(r.outcome, InsightOutcome::Waiting { .. }))
    );

    // Still down: one probe, no file.
    env.advance(WAIT_FOR_GATEWAY);
    for file in &files {
        env.queue(file.id).await;
    }
    env.run_due().await;
    let probe = GatewayRequest::Probe(ModelOperation::DescribeText);
    assert_eq!(
        env.gateway.requests()[opened..],
        *std::slice::from_ref(&probe)
    );

    // Back: the probe closes the breaker.
    env.advance(WAIT_FOR_GATEWAY);
    for file in &files {
        env.queue(file.id).await;
    }
    env.run_due().await;
    let requests = env.gateway.requests();
    assert_eq!(requests[opened + 1], probe);
    assert_eq!(requests.len(), opened + 2 + files.len());
    for file in &files {
        env.view(file.id).await;
    }
}

/// A wrong key stops everything at the first answer.
#[tokio::test]
async fn a_refused_key_stops_every_file_at_once() {
    let env = env().await;
    for name in ["a.txt", "b.txt", "c.txt"] {
        let file = env.upload(name, name.as_bytes()).await;
        env.queue(file.id).await;
    }
    env.gateway
        .script(Err(GatewayError::KeyRefused { status: 403 }));
    assert_eq!(env.run_due().await.len(), 3);
    assert_eq!(env.gateway.requests().len(), 1);
    for record in env.records().await {
        assert_eq!(record.outcome.reason(), Some(InsightReason::GatewayRefused));
    }
}

/// A worker killed during an attempt, twice: the last attempt sends nothing.
#[tokio::test]
async fn the_last_attempt_sends_nothing_and_records_the_failure() {
    let env = env().await;
    let file = env.upload("a.txt", TEXT).await;
    env.queue(file.id).await;
    let mut job = env.jobs().await.remove(0);
    (job.attempts, job.last_error) = (MAX_ATTEMPTS, None);
    env.job.run(&job).await.unwrap();
    assert_eq!(env.gateway.requests().len(), 0);
    assert_eq!(env.sent().await, 0);
    let outcome = env.outcome().await;
    assert!(matches!(
        outcome,
        InsightOutcome::Failed {
            reason: InsightReason::Error,
            ..
        }
    ));
}

#[tokio::test]
async fn a_picture_that_takes_too_long_is_retried_then_recorded_as_timeout() {
    let mut env = env().await;
    let renderer = renderer(&mut env);
    for _ in 0..2 {
        renderer.script(Ok(Rendering::Refused(ThumbnailReason::Timeout)));
    }
    let photo = env.upload("photo.png", PNG).await;
    env.queue(photo.id).await;
    for _ in 0..3 {
        env.run_due().await;
        env.advance(Duration::from_mins(10));
    }
    assert_eq!(renderer.decodes(), 2);
    assert_eq!(env.gateway.requests().len(), 0);
    let outcome = env.outcome().await;
    assert!(matches!(
        outcome,
        InsightOutcome::Failed {
            reason: InsightReason::Timeout,
            ..
        }
    ));
    assert!(
        env.jobs()
            .await
            .iter()
            .all(|j| j.state == JobState::Succeeded)
    );
}

// --- checked again before each request and before the commit ---------------------------------

/// What may end a file's standing.
#[derive(Debug, Clone, Copy)]
enum End {
    Withdraw,
    WithdrawAndConsentAgain,
    Shred,
    ShredTenant,
    Confidential,
    Quarantine,
    Trash,
    NewVersion,
}

const ENDS: [End; 8] = [
    End::Withdraw,
    End::WithdrawAndConsentAgain,
    End::Shred,
    End::ShredTenant,
    End::Confidential,
    End::Quarantine,
    End::Trash,
    End::NewVersion,
];

impl End {
    /// Whether what came back may still be stored: a file in the trash, or an earlier version,
    /// may be restored.
    fn keeps_the_content(self) -> bool {
        matches!(self, Self::Trash | Self::NewVersion)
    }
}

/// A scanned letter below a folder, asked for.
async fn asked() -> (Arc<Env>, Node, Node) {
    let env = env().await;
    let folder = env.folder("letters").await;
    let scan = env.upload_in(folder.id, "scan.png", PNG).await;
    env.queue(scan.id).await;
    (Arc::new(env), folder, scan)
}

async fn end(env: &Env, folder: &Node, file: &Node, end: End) {
    let admin = env.world.admin_ctx("admin");
    env.advance(Duration::from_secs(1));
    match end {
        End::Withdraw => {
            withdraw_consent(env.s(), &admin).await.unwrap();
        }
        End::WithdrawAndConsentAgain => {
            withdraw_consent(env.s(), &admin).await.unwrap();
            testing::consent(env.s(), &admin).await;
        }
        End::Shred => env.shred_file(file).await,
        End::ShredTenant => {
            let confirm = env.world.tenant();
            env.shred(ShredTarget::Tenant { confirm }).await;
        }
        End::Confidential => env.set_confidential(folder.id, true).await,
        End::Quarantine => {
            let state = env.world.uow.shared_state();
            state.lock().await.tree.quarantined.insert(file.id);
        }
        End::Trash => env.trash(file.id).await,
        End::NewVersion => {
            use crate::usecases::upload::target_from;
            use crate::usecases::upload::testing::upload_to;
            let target = target_from(None, None, Some(file.id)).unwrap();
            upload_to(&env.world, &env.world.ctx("alice"), target, b"a new text").await;
        }
    }
}

/// Before the job: nothing leaves. A consent given again covers what is sent after it.
#[tokio::test]
async fn a_file_that_may_not_be_sent_any_more_is_left_alone() {
    for how in ENDS {
        let (env, folder, scan) = asked().await;
        end(&env, &folder, &scan, how).await;
        assert_eq!(env.run_due().await, [Finished::Succeeded], "{how:?}");
        let sends = matches!(how, End::WithdrawAndConsentAgain);
        assert_eq!(env.gateway.requests().is_empty(), !sends, "{how:?}");
        assert_eq!(env.sent().await > 0, sends, "{how:?}");
        assert_eq!(env.records().await.is_empty(), !sends, "{how:?}");
    }
}

/// While the first of two requests is answered: the second is not sent, nothing is stored.
#[tokio::test]
async fn an_end_between_two_requests_stops_the_second() {
    for how in ENDS {
        let (env, folder, scan) = asked().await;
        let gateway = ending_after(&env, (&folder, &scan), how, 0);
        let sent = gateway.inner.clone();
        let job = ai_job(env.s(), Arc::new(gateway));
        let finished = run_ai_jobs(env.s(), &job).await;
        assert_eq!(finished, [Finished::Succeeded], "{how:?}");
        assert_eq!(sent.requests().len(), 1, "{how:?}");
        assert_eq!(env.sent().await, 1, "{how:?}");
        assert_eq!(env.records().await, [], "{how:?}");
    }
}

/// While the last request is answered: the answer is stored only if the content stands, and the
/// object of one that is not is deleted.
#[tokio::test]
async fn an_end_before_the_commit_drops_the_answer() {
    for how in ENDS {
        let (env, folder, scan) = asked().await;
        let gateway = ending_after(&env, (&folder, &scan), how, 1);
        let job = ai_job(env.s(), Arc::new(gateway));
        let finished = run_ai_jobs(env.s(), &job).await;
        assert_eq!(finished, [Finished::Succeeded], "{how:?}");
        let kept = usize::from(how.keeps_the_content());
        assert_eq!(env.records().await.len(), kept, "{how:?}");
        let state = env.world.uow.state().await;
        let named: Vec<&String> = state.blobs.blobs.values().map(|b| &b.object_key).collect();
        for key in env.world.blobs.keys() {
            assert!(named.contains(&&key), "{how:?}: {key} is an orphan");
        }
    }
}

/// A gateway during whose answer to request `after` the file ends.
fn ending_after(
    env: &Arc<Env>,
    (folder, file): (&Node, &Node),
    how: End,
    after: usize,
) -> SlowGateway {
    let (env, folder, file) = (env.clone(), folder.clone(), file.clone());
    let meanwhile = async move { end(&env, &folder, &file, how).await };
    SlowGateway::new(after, Box::pin(meanwhile))
}

/// A tenant being moved: its running job neither sends nor stores, and stays in the queue.
#[tokio::test]
async fn a_fenced_tenants_job_waits_for_the_move() {
    use crate::fakes::FakeResidency;
    let env = env().await;
    let file = env.upload("a.txt", TEXT).await;
    env.queue(file.id).await;
    let (uow, tenant) = (env.world.uow.clone(), env.world.tenant());
    let fence: Meanwhile = {
        let uow = uow.clone();
        Box::pin(async move { uow.set_residency(tenant, Some(FakeResidency::Fenced)).await })
    };
    let job = ai_job(env.s(), Arc::new(SlowGateway::new(0, fence)));
    let finished = run_ai_jobs(env.s(), &job).await;
    assert!(
        matches!(finished[..], [Finished::Retrying(_)]),
        "{finished:?}"
    );
    assert_eq!(env.records().await, []);
    uow.set_residency(tenant, None).await;
    env.advance(Duration::from_mins(10));
    assert_eq!(env.run_due().await, [Finished::Succeeded]);
    env.view(file.id).await;
}
