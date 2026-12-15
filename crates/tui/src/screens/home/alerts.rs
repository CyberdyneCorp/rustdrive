//! Home's alerts: derived from what the tiles and screens loaded, never invented (K5).

use super::{State, TileId};
use crate::keys::Action;
use crate::nav::Section;
use crate::remote::admin::types::RotationState;
use crate::screens::{ScreenId, queue};
use crate::state::Level;

/// One alert: where it comes from, what it says, and the screen it opens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Alert {
    pub level: Level,
    pub source: &'static str,
    pub text: String,
    pub opens: Action,
    /// What the opened screen is then asked to do, such as filtering Jobs to dead jobs.
    pub then: Option<Action>,
}

fn alert(level: Level, source: &'static str, text: String, opens: Action) -> Alert {
    Alert {
        level,
        source,
        text,
        opens,
        then: None,
    }
}

/// The alerts of what has been loaded, most severe first.
pub fn alerts(state: &crate::State) -> Vec<Alert> {
    let mut alerts = Vec::new();
    let failed = state
        .queue
        .items
        .iter()
        .filter(|i| matches!(i.status, queue::Status::Failed(_)))
        .count();
    if failed > 0 {
        let text = format!("{failed} transfer{} failed", plural(failed as u64));
        alerts.push(alert(
            Level::Error,
            "Transfers",
            text,
            Action::Show(ScreenId::Queue),
        ));
    }
    let home = &state.home;
    if let Some(jobs) = &home.jobs.data
        && jobs.dead > 0
    {
        let more = if jobs.dead_more { "+" } else { "" };
        let text = format!("{}{more} dead job{}", jobs.dead, plural(jobs.dead));
        let mut dead = alert(Level::Error, "Jobs", text, admin_tab("Jobs"));
        dead.then = Some(Action::Admin(crate::screens::admin::Action::ShowDeadJobs));
        alerts.push(dead);
    }
    if let Some(rotation) = home.keys.data.as_ref().and_then(|k| k.rotation.as_ref())
        && rotation.state == RotationState::Failed
    {
        let text = format!(
            "key rotation v{} → v{} failed",
            rotation.from_version, rotation.to_version
        );
        alerts.push(alert(Level::Error, "Keys", text, admin_tab("Keys")));
    }
    if let Some(report) = &state.audit.report
        && !report.ok
    {
        let text = match report.first_failed_seq {
            Some(seq) => format!("audit verification failed at entry {seq}"),
            None => "audit verification failed".to_owned(),
        };
        alerts.push(alert(Level::Error, "Audit", text, Action::AuditVerify));
    }
    install_alerts(home, &mut alerts);
    if state.activity.missed {
        alerts.push(alert(
            Level::Warning,
            "Feed",
            "some activity was missed: the feed's cursor had expired".into(),
            Action::Section(Section::Activity),
        ));
    }
    tile_alerts(home, &mut alerts);
    alerts.sort_by_key(|a| a.level != Level::Error);
    alerts
}

/// Opens the Admin sub-tab titled `title` (the Jobs screen lists dead jobs first). Without
/// such a tab in this build, the Admin section's key, which says why it cannot open.
fn admin_tab(title: &str) -> Action {
    crate::screens::admin::TABS
        .iter()
        .find(|tab| tab.title == title)
        .map_or(Action::Section(Section::Admin), |tab| {
            Action::Show(tab.screen)
        })
}

fn install_alerts(home: &State, alerts: &mut Vec<Alert>) {
    let Some(overview) = &home.install.data else {
        return;
    };
    let opens = Action::Section(Section::Operator);
    let unready = overview.shards.unready;
    if unready > 0 {
        let text = format!("{unready} shard{} not ready", plural(unready));
        alerts.push(alert(Level::Warning, "Install", text, opens));
    }
    for failed in &overview.shards_failed {
        let text = format!("shard {} did not answer ({})", failed.shard, failed.reason);
        alerts.push(alert(Level::Warning, "Install", text, opens));
    }
}

/// A tile whose refresh fails says so here too, and `Enter` retries it.
fn tile_alerts(home: &State, alerts: &mut Vec<Alert>) {
    let errors = [
        (TileId::Recent, &home.recent.error),
        (TileId::Usage, &home.usage.error),
        (TileId::Jobs, &home.jobs.error),
        (TileId::Keys, &home.keys.error),
        (TileId::Install, &home.install.error),
    ];
    for (tile, error) in errors {
        let Some(error) = error else { continue };
        let text = format!("{}: {error}", tile.title());
        alerts.push(alert(
            Level::Warning,
            tile.title(),
            text,
            Action::RefreshNow,
        ));
    }
}

fn plural(n: u64) -> &'static str {
    if n == 1 { "" } else { "s" }
}
