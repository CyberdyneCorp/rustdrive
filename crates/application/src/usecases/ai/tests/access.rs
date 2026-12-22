//! The access of the person who asked, checked again before each request (AI3): over the
//! phase-1 rule and over `RebacAuthz`'s decisions.

use rustdrive_domain::{Access, Drive, DriveRole, ShareRole};

use super::testing::{Meanwhile, SlowGateway};
use super::*;
use crate::fakes::TestAuthz;
use crate::ports::job_queue::JobState;
use crate::usecases::tree::testing::grant;

/// Alice's shared drive, where Edith is a member and so writes.
struct Team {
    env: Arc<Env>,
    drive: Drive,
    root: Node,
}

/// How Edith loses write access.
#[derive(Debug, Clone, Copy)]
enum Loss {
    Removed,
    ReadOnly,
}

/// Every loss under every authorization backend.
const CASES: [(TestAuthz, Loss); 4] = [
    (TestAuthz::Phase1, Loss::Removed),
    (TestAuthz::Phase1, Loss::ReadOnly),
    (TestAuthz::Rebac, Loss::Removed),
    (TestAuthz::Rebac, Loss::ReadOnly),
];

async fn team(backend: TestAuthz) -> Team {
    let env = env_in(FakeWorld::with_authz(backend)).await;
    let (drive, root) = env.world.shared_drive("Team", "alice").await;
    env.world
        .add_member(drive.id, "edith", DriveRole::Member)
        .await;
    Team {
        env: Arc::new(env),
        drive,
        root,
    }
}

impl Team {
    /// A file Edith asked for.
    async fn asked(&self, name: &str, data: &[u8]) -> Node {
        let file = self.env.upload_in(self.root.id, name, data).await;
        self.edith_asks(&file).await;
        file
    }

    async fn edith_asks(&self, file: &Node) {
        let answer = self.env.ask_as("edith", file.id).await.unwrap();
        assert!(matches!(answer, InsightsAnswer::Pending), "{answer:?}");
    }

    /// The gateway is down for the next request, then the file's wait is over.
    async fn outage(&self) {
        self.env.gateway.script(Err(GatewayError::Unreachable));
        assert_eq!(self.env.run_due().await, [Finished::Succeeded]);
        self.env.advance(WAIT_FOR_GATEWAY);
    }

    async fn lose(&self, loss: Loss) {
        lose(&self.env.world, self.drive.id, loss).await;
    }

    async fn every_job_succeeded(&self) -> bool {
        let jobs = self.env.jobs().await;
        jobs.iter().all(|job| job.state == JobState::Succeeded)
    }
}

async fn lose(world: &FakeWorld, drive: rustdrive_domain::DriveId, loss: Loss) {
    match loss {
        Loss::Removed => {
            let state = world.uow.shared_state();
            let member = (drive, SubjectId::new("edith"));
            state.lock().await.drives.members.remove(&member);
        }
        Loss::ReadOnly => world.authz.grant_drive("edith", drive, Access::Read),
    }
}

#[tokio::test]
async fn an_ordinary_editor_gets_insights() {
    for backend in [TestAuthz::Phase1, TestAuthz::Rebac] {
        let team = team(backend).await;
        let file = team.asked("scan.png", PNG).await;
        assert_eq!(team.env.run_due().await, [Finished::Succeeded]);
        assert_eq!(team.env.sent().await, 2, "{backend:?}");
        team.env.view(file.id).await;
    }
}

/// `RebacAuthz` decides on the graph alone, so the job needs no role of the person who asked: a
/// grant on the one file is enough.
#[tokio::test]
async fn an_editor_of_one_file_gets_insights_from_the_graph() {
    let env = env_in(FakeWorld::with_authz(TestAuthz::Rebac)).await;
    let file = env.upload("a.txt", TEXT).await;
    grant(&env.world, &file, ShareRole::Editor, "gwen").await;
    let asked = env.ask_as("gwen", file.id).await;
    assert!(matches!(asked, Ok(InsightsAnswer::Pending)), "{asked:?}");
    assert_eq!(env.run_due().await, [Finished::Succeeded]);
    env.view(file.id).await;
}

#[tokio::test]
async fn nothing_is_sent_for_somebody_who_lost_access_before_the_job_ran() {
    for (backend, loss) in CASES {
        let team = team(backend).await;
        team.asked("a.txt", TEXT).await;
        team.lose(loss).await;
        assert_eq!(team.env.run_due().await, [Finished::Succeeded]);
        assert_eq!(team.env.gateway.requests().len(), 0, "{backend:?} {loss:?}");
        assert_eq!(team.env.sent().await, 0, "{backend:?} {loss:?}");
        assert_eq!(team.env.records().await, [], "{backend:?} {loss:?}");
    }
}

/// An outage, or the feature switched off, may keep a file waiting for months: `ai.sweep` queues
/// it, the job refuses it, and it is not pending for ever. Somebody with access may ask again.
#[tokio::test]
async fn a_file_that_waited_is_not_sent_for_somebody_who_lost_access_meanwhile() {
    for (backend, loss) in CASES {
        let team = team(backend).await;
        let env = &team.env;
        let file = team.asked("a.txt", TEXT).await;
        team.outage().await;
        let before = (env.gateway.requests().len(), env.sent().await);
        assert_eq!(before, (1, 1));
        team.lose(loss).await;
        env.advance(Duration::from_hours(24 * 60));
        env.tick().await;
        let finished = env.run_due().await;
        assert_eq!(finished, [Finished::Succeeded], "queued by the sweep");
        let after = (env.gateway.requests().len(), env.sent().await);
        assert_eq!(after, before, "{backend:?} {loss:?}");
        assert_eq!(env.records().await, [], "{backend:?} {loss:?}");
        assert!(team.every_job_succeeded().await);
        env.tick().await;
        assert_eq!(env.run_due().await.len(), 0, "forgotten");
        assert_eq!(code(env.read(file.id).await), ErrorCode::NoInsights);
        env.make(file.id).await;
    }
}

/// While the first of a picture's two requests is answered.
#[tokio::test]
async fn access_lost_between_two_requests_stops_the_second() {
    for (backend, loss) in CASES {
        let team = team(backend).await;
        team.asked("scan.png", PNG).await;
        let (env, drive) = (team.env.clone(), team.drive.id);
        let meanwhile: Meanwhile = Box::pin(async move { lose(&env.world, drive, loss).await });
        let gateway = SlowGateway::new(0, meanwhile);
        let received = gateway.inner.clone();
        let job = ai_job(team.env.s(), Arc::new(gateway));
        let finished = run_ai_jobs(team.env.s(), &job).await;
        assert_eq!(finished, [Finished::Succeeded]);
        assert_eq!(received.requests().len(), 1, "{backend:?} {loss:?}");
        assert_eq!(team.env.sent().await, 1, "{backend:?} {loss:?}");
        assert_eq!(team.env.records().await, [], "{backend:?} {loss:?}");
    }
}

/// The graph is down for an hour: the file waits as for the gateway, is sent to nobody, never
/// fails for good, and is described once the graph answers.
#[tokio::test]
async fn an_undetermined_answer_sends_nothing_and_the_file_waits() {
    let team = team(TestAuthz::Rebac).await;
    let env = &team.env;
    let file = team.asked("a.txt", TEXT).await;
    env.world.graph.set_unavailable(true);
    for _ in 0..60 {
        env.run_due().await;
        let outcome = env.outcome().await;
        assert!(
            matches!(outcome, InsightOutcome::Waiting { .. }),
            "{outcome:?}"
        );
        env.advance(Duration::from_mins(1));
        env.tick().await;
    }
    assert_eq!(env.gateway.requests().len(), 0);
    assert_eq!(env.sent().await, 0);
    env.world.graph.set_unavailable(false);
    env.advance(WAIT_FOR_GATEWAY);
    env.tick().await;
    env.run_due().await;
    env.view(file.id).await;
    assert!(team.every_job_succeeded().await, "no dead letter");
}

/// Edith asked again for what already waited for Alice: Edith's loss is not Alice's.
#[tokio::test]
async fn a_file_that_waits_for_somebody_else_keeps_waiting() {
    let team = team(TestAuthz::Phase1).await;
    let env = &team.env;
    let file = env.upload_in(team.root.id, "a.txt", TEXT).await;
    env.queue(file.id).await;
    team.outage().await;
    team.edith_asks(&file).await;
    team.lose(Loss::Removed).await;
    assert_eq!(env.run_due().await, [Finished::Succeeded]);
    assert_eq!(env.gateway.requests().len(), 1, "not for Edith");
    assert_eq!(env.records().await.len(), 1);
    env.tick().await;
    assert_eq!(env.run_due().await, [Finished::Succeeded]);
    env.view(file.id).await;
}
