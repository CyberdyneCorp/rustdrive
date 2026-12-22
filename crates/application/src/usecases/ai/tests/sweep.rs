//! `ai.sweep` (task 3.7): what waits is tried again, what nobody may see goes.

use super::*;
use crate::ports::job_queue::JobState;
use crate::usecases::tree::delete_node;

/// AI15 and the scenario "Gateway down for an hour": ten files asked for during an outage are
/// described after it, with nobody acting and nothing dead-lettered.
#[tokio::test]
async fn an_hours_outage_recovers_by_itself() {
    let env = env().await;
    let mut files = Vec::new();
    for n in 0..10 {
        let file = env
            .upload(&format!("{n}.txt"), format!("text {n}").as_bytes())
            .await;
        env.queue(file.id).await;
        files.push(file);
    }
    for _ in 0..200 {
        env.gateway.script(Err(GatewayError::Unreachable));
    }
    let minute = Duration::from_mins(1);
    for _ in 0..60 {
        env.run_due().await;
        env.advance(minute);
        env.tick().await;
    }
    assert_eq!(env.records().await.len(), 10);
    let during = env.gateway.requests().len();
    assert!(during <= 70, "{during} requests: at most a probe a minute");
    assert!(
        env.sent().await <= 5,
        "files are not sent to a gateway that is down"
    );

    env.gateway.forget_script();
    for _ in 0..10 {
        env.run_due().await;
        env.advance(minute);
        env.tick().await;
    }
    for file in &files {
        env.view(file.id).await;
    }
    assert!(
        env.jobs()
            .await
            .iter()
            .all(|j| j.state == JobState::Succeeded)
    );
    assert_eq!(env.counted().await, 10, "each counted once");
}

#[tokio::test]
async fn a_second_organization_is_served_while_the_first_is_at_its_limit() {
    use crate::usecases::upload::testing::other_tenant;

    let mut env = env().await;
    env.world.services.settings.ai.daily_files_per_tenant = 1;
    let file = env.upload("a.txt", TEXT).await;
    let more = env.upload("b.txt", b"another text").await;
    env.queue(file.id).await;
    assert_eq!(code(env.ask(more.id).await), ErrorCode::AiLimit);

    let (olga, root) = other_tenant(&env.world, "olga").await;
    let mut admin = env.world.admin_ctx("olga");
    admin.tenant = olga.tenant;
    testing::consent(env.s(), &admin).await;
    let theirs = upload_bytes(&env.world, &olga, root.id, "c.txt", TEXT)
        .await
        .node;
    let asked = request_insights(env.s(), &olga, theirs.id).await;
    assert!(matches!(asked, Ok(InsightsAnswer::Pending)), "{asked:?}");
    assert_eq!(env.run_due().await.len(), 2);
    let read = read_insights(env.s(), &olga, theirs.id).await;
    assert!(matches!(read, Ok(InsightsAnswer::Ready(_))), "{read:?}");
}

/// P36: hidden at once, deleted within the hour; other files with the content keep it alive.
#[tokio::test]
async fn contents_without_an_eligible_file_lose_their_insights_within_the_hour() {
    let env = env().await;
    let sweep = testing::sweep(env.s());
    testing::tick(&sweep).await.unwrap();
    let folder = env.folder("letters").await;
    let hidden = env.upload_in(folder.id, "a.txt", TEXT).await;
    let deleted = env.upload("b.txt", b"a deleted text").await;
    let shared = env.upload_in(folder.id, "c.txt", b"a shared text").await;
    let copy = env.upload("c.txt", b"a shared text").await;
    for file in [&hidden, &deleted, &shared] {
        env.make_quietly(file.id).await;
    }
    env.set_confidential(folder.id, true).await;
    delete_node(env.s(), &env.world.ctx("alice"), deleted.id)
        .await
        .unwrap();
    testing::tick(&sweep).await.unwrap();
    assert_eq!(env.records().await.len(), 3, "searched once an hour");
    env.advance(AiSweep::SEARCH_INTERVAL);
    testing::tick(&sweep).await.unwrap();
    assert_eq!(env.records().await.len(), 1);
    assert_eq!(env.view(copy.id).await.summary, "A file.");
    assert_eq!(code(env.read(shared.id).await), ErrorCode::NoInsights);
    let purged = env.events(EventKind::AiPurged).await;
    assert_eq!(purged.len(), 1);
    assert_eq!(purged[0].payload["cause"], "no_eligible_file");
    assert_eq!(purged[0].payload["documents"], 2);
}

impl Env {
    async fn make_quietly(&self, node: NodeId) {
        self.queue(node).await;
        assert_eq!(self.run_due().await, [Finished::Succeeded]);
    }

    /// A file that waits for the gateway, its wait over.
    async fn waiting(&self) -> Node {
        let file = self.upload("a.txt", TEXT).await;
        self.gateway.script(Err(GatewayError::Unreachable));
        self.make_quietly(file.id).await;
        self.advance(WAIT_FOR_GATEWAY);
        file
    }
}

#[tokio::test]
async fn a_waiting_file_that_may_not_be_sent_any_more_is_forgotten() {
    let env = env().await;
    let file = env.waiting().await;
    env.trash(file.id).await;
    env.tick().await;
    assert_eq!(env.records().await, []);
    assert_eq!(env.run_due().await.len(), 0);
    assert_eq!(env.gateway.requests().len(), 1);
}

#[tokio::test]
async fn nothing_waiting_is_queued_while_the_feature_is_off_or_the_consent_gone() {
    let mut env = env().await;
    env.waiting().await;
    env.world.services.settings.ai.enabled = false;
    env.tick().await;
    assert_eq!(env.run_due().await.len(), 0, "off");
    assert_eq!(env.records().await.len(), 1, "kept for later");
    env.world.services.settings.ai.enabled = true;
    withdraw_consent(env.s(), &env.world.admin_ctx("admin"))
        .await
        .unwrap();
    env.tick().await;
    assert_eq!(env.run_due().await.len(), 0, "withdrawn");
    assert_eq!(env.records().await, []);
}

#[tokio::test]
async fn a_tenant_being_moved_is_left_alone() {
    use crate::fakes::FakeResidency;
    let env = env().await;
    env.waiting().await;
    withdraw_consent(env.s(), &env.world.admin_ctx("admin"))
        .await
        .unwrap();
    let tenant = env.world.tenant();
    env.world
        .uow
        .set_residency(tenant, Some(FakeResidency::Fenced))
        .await;
    env.tick().await;
    assert_eq!(env.records().await.len(), 1);
    env.world.uow.set_residency(tenant, None).await;
    env.tick().await;
    assert_eq!(env.records().await, []);
}

/// The holder reports what waits; a node that lost the lock reports nothing.
#[test]
fn the_waiting_gauge_follows_the_lock() {
    use crate::insights::metrics::WAITING;
    use crate::jobs::SingletonTask as _;

    let recorder = metrics_exporter_prometheus::PrometheusBuilder::new().build_recorder();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap();
    metrics::with_local_recorder(&recorder, || {
        runtime.block_on(async {
            let env = env().await;
            env.waiting().await;
            let sweep = testing::sweep(env.s());
            testing::tick(&sweep).await.unwrap();
            assert!(recorder.handle().render().contains(&format!("{WAITING} 1")));
            sweep.lock_changed(false);
            assert!(recorder.handle().render().contains(&format!("{WAITING} 0")));
        });
    });
}
