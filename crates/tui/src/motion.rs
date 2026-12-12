//! Motion and the reduced-motion setting (decision K16).
//!
//! Section switches slide the page in over [`SLIDE`]; the sections' tab track follows the active
//! tab; toasts slide in. Nothing loops but a busy indicator. With reduced motion none of these
//! run: every change appears in the next frame. Reduced motion comes from `--reduced-motion`,
//! `reduced_motion = true` in `tui.toml`, `RUSTDRIVE_REDUCED_MOTION`, or a terminal known to
//! redraw slowly (`TERM=dumb` or `linux`).

use std::time::Duration;

/// How long a section or sub-tab switch slides.
pub const SLIDE: Duration = Duration::from_millis(120);
/// How far, in cells, the page starts to the right of its place.
pub const SLIDE_CELLS: i32 = 6;
/// How long a toast slides in.
pub const TOAST_SLIDE: Duration = Duration::from_millis(160);
/// The longest transition: ticks run fast for this long after one starts.
pub const LONGEST: Duration = Duration::from_millis(200);

/// The environment variable that turns reduced motion on (any value but `0` or empty).
pub const ENV: &str = "RUSTDRIVE_REDUCED_MOTION";

/// Whether motion is reduced: any one of `flag` (`--reduced-motion`), `saved` (`tui.toml`),
/// `RUSTDRIVE_REDUCED_MOTION`, or `TERM` naming a terminal without fast redraws turns it on.
pub fn reduced(flag: bool, saved: Option<bool>, env: impl Fn(&str) -> Option<String>) -> bool {
    let requested = env(ENV).is_some_and(|v| !matches!(v.trim(), "" | "0" | "false"));
    let slow_terminal = env("TERM").is_some_and(|term| matches!(term.as_str(), "dumb" | "linux"));
    flag || saved == Some(true) || requested || slow_terminal
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env<'a>(vars: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |name| {
            vars.iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| (*value).to_owned())
        }
    }

    #[test]
    fn the_flag_the_setting_the_variable_and_slow_terminals_reduce_motion() {
        let none = env(&[]);
        assert!(!reduced(false, None, &none));
        assert!(reduced(true, None, &none));
        assert!(reduced(false, Some(true), &none));
        assert!(reduced(false, None, env(&[(ENV, "1")])));
        assert!(!reduced(false, None, env(&[(ENV, "0")])));
        assert!(reduced(false, None, env(&[("TERM", "dumb")])));
        assert!(reduced(false, None, env(&[("TERM", "linux")])));
        assert!(!reduced(false, None, env(&[("TERM", "xterm-256color")])));
        // Any one source turns it on: a saved `false` overrides none of the others.
        assert!(reduced(false, Some(false), env(&[("TERM", "dumb")])));
        assert!(reduced(false, Some(false), env(&[(ENV, "1")])));
        assert!(reduced(true, Some(false), &none));
        assert!(!reduced(false, Some(false), &none));
    }
}
