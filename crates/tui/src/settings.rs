//! `~/.config/rustdrive/tui.toml` (decisions K15, K16): the theme and reduced motion, the only
//! settings the console saves. `Ctrl+t` saves the theme; other lines of the file are kept as
//! they are.
//!
//! ```toml
//! theme = "high-contrast"   # dark, light or high-contrast
//! reduced_motion = true
//! ```
//!
//! Only these two keys are read, as `key = value` lines; anything else is ignored, so a
//! hand-edited file never stops the TUI from starting.

use std::io;
use std::path::{Path, PathBuf};

use crate::theme::Theme;

/// The file name under `$XDG_CONFIG_HOME/rustdrive` (else `~/.config/rustdrive`).
pub const FILE: &str = "tui.toml";

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Settings {
    pub theme: Option<Theme>,
    pub reduced_motion: Option<bool>,
}

impl Settings {
    /// Reads `text`; unknown keys and malformed lines are skipped.
    pub fn parse(text: &str) -> Self {
        let mut settings = Self::default();
        for (key, value) in text.lines().filter_map(entry) {
            match key {
                "theme" => settings.theme = Theme::parse(value).or(settings.theme),
                "reduced_motion" => settings.reduced_motion = value.parse().ok(),
                _ => {}
            }
        }
        settings
    }

    /// The file at `path`; empty when it does not exist or cannot be read.
    pub fn load(path: &Path) -> Self {
        std::fs::read_to_string(path)
            .map(|text| Self::parse(&text))
            .unwrap_or_default()
    }

    /// `existing` with the theme line set (added when missing), every other line kept.
    pub fn with_theme(existing: &str, theme: Theme) -> String {
        let line = format!("theme = \"{}\"", theme.name());
        let mut found = false;
        let mut lines: Vec<String> = existing
            .lines()
            .map(|l| match entry(l) {
                Some(("theme", _)) => {
                    found = true;
                    line.clone()
                }
                _ => l.to_owned(),
            })
            .collect();
        if !found {
            lines.push(line);
        }
        lines.join("\n") + "\n"
    }

    /// Saves `theme` to the file at `path`, creating its directory.
    pub fn save_theme(path: &Path, theme: Theme) -> io::Result<()> {
        let existing = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(error) if error.kind() == io::ErrorKind::NotFound => String::new(),
            Err(error) => return Err(error),
        };
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(path, Self::with_theme(&existing, theme))
    }
}

/// `key = value` with the value's quotes and a trailing comment removed.
fn entry(line: &str) -> Option<(&str, &str)> {
    let line = line.split('#').next()?.trim();
    let (key, value) = line.split_once('=')?;
    Some((key.trim(), value.trim().trim_matches('"')))
}

/// Where `tui.toml` lives: `$XDG_CONFIG_HOME/rustdrive/tui.toml`, else under `~/.config`.
pub fn path(env: impl Fn(&str) -> Option<String>) -> Option<PathBuf> {
    let base = env("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|dir| dir.is_absolute())
        .or_else(|| env("HOME").map(|home| PathBuf::from(home).join(".config")))?;
    Some(base.join("rustdrive").join(FILE))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_theme_and_reduced_motion_and_skips_the_rest() {
        let text = "# console\ntheme = \"light\" # mine\nreduced_motion = true\nfont = 3\nbad";
        assert_eq!(
            Settings::parse(text),
            Settings {
                theme: Some(Theme::Light),
                reduced_motion: Some(true),
            }
        );
        assert_eq!(Settings::parse("theme = \"neon\""), Settings::default());
    }

    #[test]
    fn saving_the_theme_keeps_the_other_lines() {
        let saved = Settings::with_theme("reduced_motion = true\ntheme = \"dark\"\n", Theme::Light);
        assert_eq!(saved, "reduced_motion = true\ntheme = \"light\"\n");
        assert_eq!(
            Settings::with_theme("", Theme::HighContrast),
            "theme = \"high-contrast\"\n"
        );
    }

    #[test]
    fn the_file_round_trips_through_the_disk() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let file = dir.path().join("rustdrive").join(FILE);
        assert_eq!(Settings::load(&file), Settings::default());
        Settings::save_theme(&file, Theme::HighContrast).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(Settings::load(&file).theme, Some(Theme::HighContrast));
    }

    #[test]
    fn the_file_is_under_the_config_directory() {
        let env = |vars: &'static [(&str, &str)]| {
            move |name: &str| {
                vars.iter()
                    .find(|(k, _)| *k == name)
                    .map(|(_, v)| (*v).to_owned())
            }
        };
        assert_eq!(
            path(env(&[("XDG_CONFIG_HOME", "/cfg"), ("HOME", "/home/u")])),
            Some(PathBuf::from("/cfg/rustdrive/tui.toml"))
        );
        assert_eq!(
            path(env(&[("XDG_CONFIG_HOME", "rel"), ("HOME", "/home/u")])),
            Some(PathBuf::from("/home/u/.config/rustdrive/tui.toml"))
        );
        assert_eq!(path(env(&[])), None);
    }
}
