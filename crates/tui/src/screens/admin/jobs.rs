//! Admin → Jobs (K9): the job queue by state and kind, refreshed every 5 s while visible. `R`
//! requeues a dead job after a confirmation, `Enter` shows a job's last error in full, `f` steps
//! through the state filter and `F` sets the kind filter.

use std::time::Duration;

use termite::Node;
use uuid::Uuid;

use super::kit::dialog::{Dialog, Field, Intent, Line};
use super::kit::fmt::{self, when};
use super::kit::list::{Cell, Column, List, Moved, Row, column};
use super::kit::load::Load;
use super::kit::poll::Poll;
use super::kit::style::{Lines, Tone, badge};
use super::kit::{ROWS, Shared, failure, top};
use super::{Action, Alert, Cmd as AdminCmd, Panel, Screen, needs, screen_key, wait};
use crate::cmd::Cmd as RootCmd;
use crate::keys::{Action as RootAction, Binding, Key};
use crate::remote::admin::types::{Job, JobQuery, JobState, Page};
use crate::remote::{Remote, RemoteError, RemoteResult};
use crate::screens::ScreenId;

/// How often the visible screen refreshes.
pub const INTERVAL: Duration = Duration::from_secs(5);

const HERE: &[ScreenId] = &[Screen::Jobs.id()];

pub const BINDINGS: &[Binding] = &[
    screen_key(
        Action::Requeue,
        "Requeue a dead job",
        &[&[Key::Char('R')]],
        HERE,
        needs::JOBS,
    ),
    screen_key(
        Action::Open,
        "Show the job's last error",
        &[&[Key::Enter]],
        HERE,
        needs::JOBS,
    ),
    screen_key(
        Action::StateFilter,
        "Next state filter",
        &[&[Key::Char('f')]],
        HERE,
        needs::JOBS,
    ),
    screen_key(
        Action::KindFilter,
        "Filter by kind",
        &[&[Key::Char('F')]],
        HERE,
        needs::JOBS,
    ),
    screen_key(
        Action::ShowDeadJobs,
        "Show dead jobs",
        &[],
        HERE,
        needs::JOBS,
    ),
];

const COLUMNS: &[Column] = &[
    column("Kind", 16),
    column("State", 11),
    column("Tries", 6),
    column("Run at", 12),
    column("Updated", 12),
    column("Last error", 64),
];

impl Row for Job {
    fn cells(&self) -> Vec<Cell> {
        vec![
            Cell::text(&self.kind),
            Cell::toned(badge(self.state.name(), tone(self.state)), tone(self.state)),
            Cell::number(
                format!("{}/{}", self.attempts, self.max_attempts),
                self.attempts,
            ),
            Cell::muted(fmt::stamp(self.run_at)),
            Cell::muted(fmt::stamp(self.updated_at)),
            Cell::toned(
                self.last_error.clone().unwrap_or_default(),
                if self.state == JobState::Dead {
                    Tone::Bad
                } else {
                    Tone::Muted
                },
            ),
        ]
    }

    fn id(&self) -> String {
        self.id.to_string()
    }
}

fn tone(state: JobState) -> Tone {
    match state {
        JobState::Queued => Tone::Warn,
        JobState::Running => Tone::Accent,
        JobState::Succeeded => Tone::Ok,
        JobState::Dead => Tone::Bad,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct State {
    pub list: List<Job>,
    pub load: Load,
    pub poll: Poll,
    /// The server-side filters.
    pub filter: JobQuery,
}

impl Default for State {
    fn default() -> Self {
        Self {
            list: List::new(COLUMNS),
            load: Load::default(),
            poll: Poll::default(),
            filter: JobQuery::default(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Msg {
    Loaded {
        request: u64,
        more: bool,
        result: RemoteResult<Page<Job>>,
    },
    Requeued {
        job: Uuid,
        result: RemoteResult<Job>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Cmd {
    Load {
        request: u64,
        query: JobQuery,
        more: bool,
    },
    Requeue {
        job: Uuid,
    },
}

fn cmd(cmd: Cmd) -> RootCmd {
    RootCmd::Admin(AdminCmd::Jobs(cmd))
}

impl State {
    /// Loads the first page (or the next one), unless a load is in flight.
    fn load(&mut self, more: bool) -> Vec<RootCmd> {
        let request = self.load.begin();
        self.query(request, more)
    }

    /// A new filter: the first page again, once the request in flight (if any) answers.
    fn refilter(&mut self) -> Vec<RootCmd> {
        self.list.cursor = 0;
        let request = self.load.restart();
        self.query(request, false)
    }

    fn query(&self, request: Option<u64>, more: bool) -> Vec<RootCmd> {
        let Some(request) = request else {
            return Vec::new();
        };
        let query = JobQuery {
            page: if more { self.list.next.clone() } else { None },
            ..self.filter.clone()
        };
        vec![cmd(Cmd::Load {
            request,
            query,
            more,
        })]
    }

    fn requeue(&self, shared: &mut Shared) -> Vec<RootCmd> {
        let Some(job) = self.list.selected() else {
            return Vec::new();
        };
        if job.state != JobState::Dead {
            shared.flash(Screen::Jobs, Tone::Warn, "Only dead jobs can be requeued.");
            return Vec::new();
        }
        let body = vec![
            Line::plain(format!(
                "Run the {} job {} again?",
                job.kind,
                fmt::short(&job.id)
            )),
            Line::new(
                format!("It failed all {} attempts.", job.max_attempts),
                Tone::Muted,
            ),
            Line::new(job.last_error.clone().unwrap_or_default(), Tone::Bad),
        ];
        shared.open(Dialog::confirm(
            Screen::Jobs,
            "Requeue a dead job",
            Intent::Requeue(job.id),
            body,
        ))
    }

    fn detail(&self, shared: &mut Shared) -> Vec<RootCmd> {
        let Some(job) = self.list.selected() else {
            return Vec::new();
        };
        let error = job.last_error.as_deref().unwrap_or("No error recorded.");
        let body = vec![
            Line::plain(format!("Job      {}", job.id)),
            Line::plain(format!("Kind     {}", job.kind)),
            Line::new(
                format!("State    {}", badge(job.state.name(), tone(job.state))),
                tone(job.state),
            ),
            Line::plain(format!("Attempts {}/{}", job.attempts, job.max_attempts)),
            Line::plain(format!("Run at   {}", when(job.run_at))),
            Line::plain(format!("Updated  {}", when(job.updated_at))),
            Line::plain(""),
            Line::new("Last error", Tone::Muted),
            Line::new(error, Tone::Bad),
        ];
        shared.open(Dialog::detail(Screen::Jobs, "Job", body, None))
    }

    fn next_state(&mut self) -> Vec<RootCmd> {
        self.filter.state = match self.filter.state {
            None => Some(JobState::Dead),
            Some(JobState::Dead) => Some(JobState::Queued),
            Some(JobState::Queued) => Some(JobState::Running),
            Some(JobState::Running) => Some(JobState::Succeeded),
            Some(JobState::Succeeded) => None,
        };
        self.refilter()
    }

    fn loaded(&mut self, more: bool, result: RemoteResult<Page<Job>>) -> Vec<RootCmd> {
        let mut cmds = match result {
            Ok(page) => {
                if more {
                    self.list.append(page.rows, page.next);
                } else {
                    self.list.replace(page.rows, page.next);
                }
                self.load.succeeded();
                self.poll.succeeded();
                self.poll.pages(more);
                Vec::new()
            }
            Err(error) => {
                self.load.failed(&error);
                self.poll.failed(&error);
                failure(Screen::Jobs, error)
            }
        };
        cmds.extend(wait(Screen::Jobs, &mut self.poll, INTERVAL));
        cmds
    }

    fn requeued(
        &mut self,
        shared: &mut Shared,
        job: Uuid,
        result: RemoteResult<Job>,
    ) -> Vec<RootCmd> {
        let intent = Intent::Requeue(job);
        if let Err(RemoteError::Forbidden { .. }) = &result {
            // Permission withdrawn: stop refreshing until the user retries.
            self.poll.stopped = true;
        }
        let kind = result.as_ref().map(|j| j.kind.clone()).unwrap_or_default();
        let cmds = shared.settle(Screen::Jobs, &intent, &result, || {
            format!("Requeued the {kind} job {}.", fmt::short(&job))
        });
        if let Ok(updated) = result {
            self.list.update(&job.to_string(), updated);
        }
        cmds
    }

    /// Home's alert: dead jobs among those loaded.
    pub fn alerts(&self) -> Vec<Alert> {
        let dead = self
            .list
            .rows()
            .iter()
            .filter(|j| j.state == JobState::Dead)
            .count();
        if dead == 0 {
            return Vec::new();
        }
        let more = if self.list.next.is_some() { "+" } else { "" };
        vec![Alert {
            source: Screen::Jobs,
            text: format!("{dead}{more} dead jobs"),
            open: open_dead(),
        }]
    }
}

/// The root actions that open Jobs filtered to dead jobs (Home's alert link).
pub fn open_dead() -> Vec<RootAction> {
    vec![
        RootAction::Show(Screen::Jobs.id()),
        RootAction::Admin(Action::ShowDeadJobs),
    ]
}

pub fn update(state: &mut State, shared: &mut Shared, msg: Msg) -> Vec<RootCmd> {
    match msg {
        Msg::Loaded {
            request,
            more,
            result,
        } if state.load.accept(request) => {
            if state.load.superseded() {
                return state.load(false);
            }
            state.loaded(more, result)
        }
        Msg::Loaded { .. } => Vec::new(),
        Msg::Requeued { job, result } => state.requeued(shared, job, result),
    }
}

impl Panel for State {
    fn shown(&mut self, _shared: &mut Shared) -> Vec<RootCmd> {
        self.poll.restart();
        self.load(false)
    }

    fn on_action(&mut self, shared: &mut Shared, action: RootAction) -> Vec<RootCmd> {
        let RootAction::Admin(action) = action else {
            return match self.list.on_action(action) {
                Moved::LoadMore => self.load(true),
                Moved::Moved | Moved::Ignored => Vec::new(),
            };
        };
        match action {
            Action::Reload => {
                self.poll.restart();
                let request = self.load.restart();
                let mut cmds = self.query(request, false);
                cmds.push(RootCmd::Login(crate::screens::login::Cmd::Identify));
                cmds
            }
            Action::Requeue => self.requeue(shared),
            Action::Open => self.detail(shared),
            Action::StateFilter => self.next_state(),
            Action::KindFilter => shared.open(Dialog::form(
                Screen::Jobs,
                "Filter jobs by kind",
                Intent::JobKind,
                vec![
                    Field::text("Kind", self.filter.kind.clone().unwrap_or_default())
                        .hint("such as thumbnail or webhook.deliver; empty: every kind"),
                ],
            )),
            Action::ShowDeadJobs => {
                self.filter = JobQuery {
                    state: Some(JobState::Dead),
                    ..JobQuery::default()
                };
                self.refilter()
            }
            _ => Vec::new(),
        }
    }

    fn submit(&mut self, shared: &mut Shared, intent: Intent, values: Vec<String>) -> Vec<RootCmd> {
        match intent {
            Intent::Requeue(job) => vec![cmd(Cmd::Requeue { job })],
            Intent::JobKind => {
                let kind = values.into_iter().next().filter(|k| !k.is_empty());
                self.filter.kind = kind;
                let mut cmds = shared.close();
                cmds.extend(self.refilter());
                cmds
            }
            _ => Vec::new(),
        }
    }

    fn resumed(&mut self) -> Vec<RootCmd> {
        match self.poll.resume() {
            Some(_) => self.load(false),
            None => Vec::new(),
        }
    }

    fn poll(&mut self, generation: u64) -> Vec<RootCmd> {
        if self.poll.due(generation) {
            self.load(false)
        } else {
            Vec::new()
        }
    }

    fn interrupted(&mut self) {
        self.load.interrupted();
    }

    fn forget(&mut self) {
        let mut fresh = Self::default();
        fresh.load.request = self.load.request + 1;
        fresh.poll.generation = self.poll.generation + 1;
        *self = fresh;
    }

    fn view(&self, shared: &Shared) -> Node {
        let mut out = Lines::new(Screen::Jobs.key_base());
        let state = self.filter.state.map_or("all", JobState::name);
        let kind = self.filter.kind.as_deref().unwrap_or("any");
        let refresh = if self.poll.stopped {
            "refresh stopped (press r to retry)".to_owned()
        } else if self.poll.paused {
            "refresh paused: older pages loaded (r refreshes)".to_owned()
        } else {
            format!("refreshes every {} s", INTERVAL.as_secs())
        };
        top(
            &mut out,
            shared,
            Screen::Jobs,
            &format!("state: {state} · kind: {kind} · {refresh}"),
            &self.load,
        );
        if self.load.loaded && self.list.is_empty() {
            out.text("No jobs match.", Tone::Muted);
        }
        out.node(|key| self.list.view(key, ROWS, true));
        out.text(self.list.status(), Tone::Muted);
        out.column()
    }
}

pub async fn run(cmd: Cmd, remote: &dyn Remote) -> Msg {
    match cmd {
        Cmd::Load {
            request,
            query,
            more,
        } => Msg::Loaded {
            request,
            more,
            result: remote.list_jobs(query).await,
        },
        Cmd::Requeue { job } => Msg::Requeued {
            job,
            result: remote.requeue_job(job).await,
        },
    }
}
