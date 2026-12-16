//! `usage`: the caller's and the organization's storage figures (`GET /v1/usage`, quotas Q19):
//! used and pending bytes against the cap or limit, with the level. A Termite panel on a
//! terminal, the API's JSON with `--json`.

use rustdrive_client::types::usage::Usage;

use crate::exit::Failure;
use crate::output::Io;
use crate::pretty::{self, Span, Tone, human_size};
use crate::session::Context;

pub async fn run(ctx: Context<'_>, io: &mut Io<'_>) -> Result<(), Failure> {
    let remote = ctx.connect().await?;
    let usage = remote.client.get_usage().await?;
    ctx.output.show(io, &usage, render, styled)
}

/// One scope's figures, as both renderings print them.
struct Figure {
    used: u64,
    pending: u64,
    limit: Option<u64>,
    level: u8,
}

impl Figure {
    fn caller(usage: &Usage) -> Self {
        Self {
            used: usage.caller.used_bytes,
            pending: usage.caller.pending_bytes,
            limit: usage.caller.cap_bytes,
            level: usage.caller.level,
        }
    }

    fn tenant(usage: &Usage) -> Self {
        Self {
            used: usage.tenant.used_bytes,
            pending: usage.tenant.pending_bytes,
            limit: usage.tenant.limit_bytes,
            level: usage.tenant.level,
        }
    }

    /// `4.0 GiB of 10.0 GiB (40 %), 1.0 GiB pending`; without a limit `4.0 GiB, no limit`.
    fn text(&self) -> String {
        let used = human_size(self.used);
        let base = match self.limit {
            Some(limit) => format!(
                "{used} of {} ({} %)",
                human_size(limit),
                percent(self.used, limit)
            ),
            None => format!("{used}, no limit"),
        };
        match self.pending {
            0 => base,
            pending => format!("{base}, {} pending", human_size(pending)),
        }
    }

    /// Plain below the first warning level, yellow at a warning level, red at the limit.
    fn tone(&self) -> Tone {
        match self.level {
            0 => Tone::Plain,
            100.. => Tone::Bad,
            _ => Tone::Warn,
        }
    }
}

/// `used` as a whole percentage of `limit`, rounded down; over 100 past the limit.
fn percent(used: u64, limit: u64) -> u128 {
    match limit {
        0 => 100,
        limit => u128::from(used) * 100 / u128::from(limit),
    }
}

fn plan(usage: &Usage) -> &str {
    usage.tenant.plan.as_deref().unwrap_or("-")
}

fn enforced(usage: &Usage) -> &'static str {
    if usage.enforced { "yes" } else { "no" }
}

fn render(usage: &Usage) -> String {
    format!(
        "you:          {}\norganization: {}\nplan:         {}\nenforced:     {}",
        Figure::caller(usage).text(),
        Figure::tenant(usage).text(),
        plan(usage),
        enforced(usage)
    )
}

/// A panel: each figure in the color of its level, the plan dim.
fn styled(usage: &Usage) -> Option<String> {
    let figure = |figure: Figure| Span::new(figure.text(), figure.tone());
    pretty::panel(
        "storage usage",
        &[
            ("you", figure(Figure::caller(usage))),
            ("organization", figure(Figure::tenant(usage))),
            ("plan", Span::muted(plan(usage))),
            ("enforced", Span::plain(enforced(usage))),
        ],
    )
}

#[cfg(test)]
mod tests {
    use rustdrive_client::types::usage::{CallerUsage, TenantUsage};

    use super::*;

    const GIB: u64 = 1 << 30;

    fn usage(cap: Option<u64>, caller_level: u8, tenant_level: u8) -> Usage {
        Usage {
            tenant: TenantUsage {
                used_bytes: 30 * GIB,
                pending_bytes: 0,
                limit_bytes: Some(100 * GIB),
                level: tenant_level,
                plan: Some("pro".into()),
            },
            caller: CallerUsage {
                used_bytes: 4 * GIB,
                pending_bytes: GIB,
                cap_bytes: cap,
                level: caller_level,
            },
            enforced: true,
        }
    }

    #[test]
    fn plain_text_shows_both_scopes_against_their_limits() {
        assert_eq!(
            render(&usage(Some(10 * GIB), 0, 0)),
            "you:          4.0 GiB of 10.0 GiB (40 %), 1.0 GiB pending\n\
             organization: 30.0 GiB of 100.0 GiB (30 %)\n\
             plan:         pro\n\
             enforced:     yes"
        );
    }

    #[test]
    fn without_a_limit_only_the_used_bytes_show() {
        let mut unlimited = usage(None, 0, 0);
        unlimited.tenant.limit_bytes = None;
        unlimited.tenant.plan = None;
        unlimited.enforced = false;
        assert_eq!(
            render(&unlimited),
            "you:          4.0 GiB, no limit, 1.0 GiB pending\n\
             organization: 30.0 GiB, no limit\n\
             plan:         -\n\
             enforced:     no"
        );
    }

    #[test]
    fn on_a_terminal_it_is_a_panel_colored_by_level() {
        let text = styled(&usage(Some(10 * GIB), 80, 100)).unwrap();
        assert_eq!(
            crate::pretty::strip(&text),
            "╭ storage usage ────────────────────────────────────────────╮\n\
             │ you           4.0 GiB of 10.0 GiB (40 %), 1.0 GiB pending │\n\
             │ organization  30.0 GiB of 100.0 GiB (30 %)                │\n\
             │ plan          pro                                         │\n\
             │ enforced      yes                                         │\n\
             ╰───────────────────────────────────────────────────────────╯"
        );
        let visible = crate::pretty::visible(&text);
        assert!(
            visible.contains("[1;33]4.0 GiB of 10.0 GiB (40 %), 1.0 GiB pending[/]"),
            "{visible}"
        );
        assert!(
            visible.contains("[1;31]30.0 GiB of 100.0 GiB (30 %)[/]"),
            "{visible}"
        );
        assert!(visible.contains("[2]pro[/]"), "{visible}");
    }

    #[test]
    fn percentages_round_down_and_pass_100_over_the_limit() {
        assert_eq!(percent(96, 100), 96);
        assert_eq!(percent(2, 3), 66);
        assert_eq!(percent(150, 100), 150);
        assert_eq!(percent(1, 0), 100);
        assert_eq!(percent(u64::MAX, 1), u128::from(u64::MAX) * 100);
    }
}
