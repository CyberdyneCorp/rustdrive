//! The interactive terminal UI, `rustdrive tui`, on Termite (decision D10).
//!
//! Elm-style (decision D-4c.1): a [`State`], a [`Msg`] enum, [`update`] returning the [`Cmd`]s
//! it needs, and [`view`] as a pure function of the state. Commands reach the server only
//! through [`remote::Remote`] and run on Termite workers ([`runtime`]). Termite types appear only
//! in the `view` functions and the runtime adapter, so a Termite upgrade stays there.
//!
//! See `docs/tui.md` for the screens, the pinned Termite revision and its license.

pub mod app;
pub mod caps;
pub mod cmd;
pub mod keys;
pub mod motion;
pub mod msg;
pub mod nav;
pub mod refresh;
pub mod remote;
pub mod runtime;
pub mod screens;
pub mod settings;
pub mod state;
pub mod theme;
pub mod toast;
pub mod ui;
pub mod update;
pub mod view;

pub use app::{StartAt, TuiArgs, launch, run};
pub use cmd::Cmd;
pub use msg::Msg;
pub use state::State;
pub use update::update;
pub use view::view;
