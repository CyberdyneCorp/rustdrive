//! The console's three themes (decision K15): dark and light, with the web app's tokens
//! (`web/src/app.css`, visual-refresh V1) so the TUI and the web app look like one product, and
//! high contrast: pure black and white with a yellow accent and no dim text.
//!
//! A theme is a [`Palette`] of RGB tokens. Views read it for inline spans, and [`stylesheet`]
//! turns it into the Termite stylesheet every view shares, so both always agree. State is also
//! shown with glyphs (`●`, `✓`, `!`), never by color alone. Under `NO_COLOR` Termite's
//! monochrome policy drops the colors and keeps the emphasis.

use std::fmt;

use termite::{Color, Style, Theme as TermiteStyles, ThemeAppearance, ThemePalette};

/// One of the console's themes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum Theme {
    #[default]
    Dark,
    Light,
    HighContrast,
}

impl Theme {
    pub const ALL: [Self; 3] = [Self::Dark, Self::Light, Self::HighContrast];

    /// The name in `tui.toml`, `--theme` and the status bar.
    pub fn name(self) -> &'static str {
        match self {
            Self::Dark => "dark",
            Self::Light => "light",
            Self::HighContrast => "high-contrast",
        }
    }

    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|theme| theme.name() == name.trim())
    }

    /// The next theme of `Ctrl+t`.
    #[must_use]
    pub fn next(self) -> Self {
        match self {
            Self::Dark => Self::Light,
            Self::Light => Self::HighContrast,
            Self::HighContrast => Self::Dark,
        }
    }

    /// The theme a terminal's `COLORFGBG` hint (`"15;0"`: foreground, then background, as ANSI
    /// color numbers) suggests: light on a light background (7, or 9 to 15), else dark.
    /// `None` when the hint is missing or malformed.
    pub fn from_colorfgbg(value: Option<&str>) -> Option<Self> {
        let background: u8 = value?.rsplit(';').next()?.trim().parse().ok()?;
        Some(if matches!(background, 7 | 9..=15) {
            Self::Light
        } else {
            Self::Dark
        })
    }

    /// The name Termite registers this palette under (`dark` and `light` are Termite's own).
    fn termite_name(self) -> &'static str {
        match self {
            Self::Dark => "rustdrive_dark",
            Self::Light => "rustdrive_light",
            Self::HighContrast => "rustdrive_contrast",
        }
    }
}

impl fmt::Display for Theme {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// An sRGB color.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Rgb(pub u8, pub u8, pub u8);

impl Rgb {
    const fn hex(value: u32) -> Self {
        let [_, red, green, blue] = value.to_be_bytes();
        Self(red, green, blue)
    }

    /// `#rrggbb`, for stylesheets and markup.
    pub fn css(self) -> String {
        format!("#{:02x}{:02x}{:02x}", self.0, self.1, self.2)
    }

    pub fn color(self) -> Color {
        Color::Rgb(self.0, self.1, self.2)
    }

    /// WCAG relative luminance.
    fn luminance(self) -> f64 {
        let channel = |value: u8| {
            let value = f64::from(value) / 255.0;
            if value <= 0.039_28 {
                value / 12.92
            } else {
                ((value + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * channel(self.0) + 0.7152 * channel(self.1) + 0.0722 * channel(self.2)
    }

    /// The WCAG contrast ratio of two colors, from 1 to 21.
    pub fn contrast(self, other: Self) -> f64 {
        let (a, b) = (self.luminance(), other.luminance());
        let (light, dark) = if a > b { (a, b) } else { (b, a) };
        (light + 0.05) / (dark + 0.05)
    }
}

/// The tokens every view uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Palette {
    /// The window behind everything.
    pub background: Rgb,
    /// Panels and tiles.
    pub surface: Rgb,
    /// The top bar, the sidebar and the footer.
    pub chrome: Rgb,
    pub border: Rgb,
    /// The focused or highlighted border.
    pub border_strong: Rgb,
    pub text: Rgb,
    /// Secondary text. Never dimmer than AA contrast allows.
    pub muted: Rgb,
    pub accent: Rgb,
    /// Text on an accent background.
    pub on_accent: Rgb,
    /// The selected row or entry.
    pub selected: Rgb,
    pub success: Rgb,
    pub warning: Rgb,
    pub danger: Rgb,
    pub info: Rgb,
}

/// Every theme's tokens. Dark and light are `web/src/app.css`'s.
#[expect(
    clippy::unreadable_literal,
    reason = "colors read as #rrggbb, as in web/src/app.css"
)]
pub fn palette(theme: Theme) -> Palette {
    match theme {
        Theme::Dark => Palette {
            background: Rgb::hex(0x0e1016),
            surface: Rgb::hex(0x161922),
            chrome: Rgb::hex(0x12141c),
            border: Rgb::hex(0x2b3040),
            border_strong: Rgb::hex(0x8f97fb),
            text: Rgb::hex(0xe6e8ef),
            muted: Rgb::hex(0x9ba2b4),
            accent: Rgb::hex(0x8f97fb),
            on_accent: Rgb::hex(0x0e1016),
            selected: Rgb::hex(0x232750),
            success: Rgb::hex(0x57d38a),
            warning: Rgb::hex(0xf5b54a),
            danger: Rgb::hex(0xf47b7b),
            info: Rgb::hex(0x6ea2ff),
        },
        Theme::Light => Palette {
            background: Rgb::hex(0xf5f6fa),
            surface: Rgb::hex(0xffffff),
            chrome: Rgb::hex(0xeceef4),
            border: Rgb::hex(0xc9cfdb),
            border_strong: Rgb::hex(0x4f46e5),
            text: Rgb::hex(0x1a1e29),
            muted: Rgb::hex(0x535a6e),
            accent: Rgb::hex(0x4f46e5),
            on_accent: Rgb::hex(0xffffff),
            selected: Rgb::hex(0xe1e4ff),
            success: Rgb::hex(0x157a3a),
            warning: Rgb::hex(0x8f4507),
            danger: Rgb::hex(0xc42b2b),
            info: Rgb::hex(0x1d4ed8),
        },
        Theme::HighContrast => Palette {
            background: Rgb::hex(0x000000),
            surface: Rgb::hex(0x000000),
            chrome: Rgb::hex(0x000000),
            border: Rgb::hex(0xffffff),
            border_strong: Rgb::hex(0xffff00),
            text: Rgb::hex(0xffffff),
            muted: Rgb::hex(0xffffff),
            accent: Rgb::hex(0xffff00),
            on_accent: Rgb::hex(0x000000),
            selected: Rgb::hex(0x3a3a00),
            success: Rgb::hex(0x00ff7f),
            warning: Rgb::hex(0xffff00),
            danger: Rgb::hex(0xff7070),
            info: Rgb::hex(0x00ffff),
        },
    }
}

/// The stylesheet of the console under `theme`: the root layout, the shell's chrome, and the
/// classes screens use (`.warning`, `.error`, `.muted`, `.accent`, `.panel`, ...).
pub fn stylesheet(theme: Theme) -> String {
    let p = palette(theme);
    let c = |rgb: Rgb| rgb.css();
    let (bg, surface, chrome, border, strong) = (
        c(p.background),
        c(p.surface),
        c(p.chrome),
        c(p.border),
        c(p.border_strong),
    );
    let (text, muted, accent, on_accent, selected) = (
        c(p.text),
        c(p.muted),
        c(p.accent),
        c(p.on_accent),
        c(p.selected),
    );
    let (success, warning, danger, info) = (c(p.success), c(p.warning), c(p.danger), c(p.info));
    format!(
        "
    #root {{ background: {bg}; color: {text}; }}
    #topbar {{ height: 1; background: {chrome}; color: {text}; padding: 0 1; }}
    #brand {{ width: auto; color: {accent}; bold: true; }}
    #who {{ width: 1fr; text-align: right; color: {muted}; }}
    #sections {{ height: 1fr; color: {muted}; }}
    #body {{ height: 1fr; }}
    #page-column {{ width: 1fr; height: 1fr; }}
    #page {{ width: 1fr; height: 1fr; padding: 0 1; }}
    #home {{ height: 1fr; }}
    .fill {{ height: 1fr; }}
    #sidebar {{ width: 20; background: {chrome}; padding: 1 1; border-right: solid {border}; }}
    .side-title {{ color: {muted}; bold: true; margin-bottom: 1; }}
    .side-entry {{ color: {text}; padding: 0 1; }}
    .side-active {{ color: {on_accent}; background: {accent}; bold: true; padding: 0 1; }}
    .side-disabled {{ color: {muted}; padding: 0 1; }}
    #subtabs {{ height: 1; color: {muted}; }}
    .subtab {{ width: auto; color: {muted}; padding: 0 1; }}
    .subtab-active {{ width: auto; color: {on_accent}; background: {accent}; bold: true; padding: 0 1; }}
    #notice {{ height: 1; padding: 0 1; }}
    #hints {{ height: 1; background: {chrome}; padding: 0 1; }}
    .warning {{ color: {warning}; }}
    .error {{ color: {danger}; bold: true; }}
    .success {{ color: {success}; }}
    .info {{ color: {info}; }}
    .muted {{ color: {muted}; }}
    .accent {{ color: {accent}; bold: true; }}
    .selected {{ background: {selected}; }}
    .panel {{
        border: round {border}; border-title-color: {text}; border-title-style: bold;
        border-subtitle-color: {muted}; padding: 0 1; background: {surface};
    }}
    .panel-alert {{ border: round {warning}; border-title-color: {warning}; }}
    .panel-focus {{ border: round {strong}; }}
    .tile-row {{ height: 6; }}
    .tile {{ width: 1fr; }}
    .home-middle {{ height: 1fr; }}
    .home-recent {{ height: 1fr; }}
    .home-storage {{ height: 6; }}
    .home-alerts {{ height: auto; }}
    .spark-label {{ width: 5; }}
    .locked {{ border: round {warning}; padding: 1 2; margin: 1 2; height: auto; }}
    #help {{ border: round {strong}; border-title-color: {accent}; border-title-style: bold; padding: 0 1; background: {surface}; }}
    .help-column {{ width: 1fr; padding: 0 1; }}
    .help-title {{ color: {accent}; bold: true; }}
    .toast {{ border: round {border}; background: {surface}; padding: 0 1; }}
    .toast-info {{ border: round {info}; }}
    .toast-success {{ border: round {success}; }}
    .toast-warning {{ border: round {warning}; }}
    .toast-error {{ border: round {danger}; }}
    #login {{ align-horizontal: center; padding: 2 4; }}
    #login-card {{ border: round {strong}; border-title-color: {accent}; border-title-style: bold; padding: 1 3; width: 72; height: auto; background: {surface}; }}
    "
    )
}

/// The Termite palette of `theme`, so widgets that use Termite's default styles (tables,
/// tabs, fields) match the stylesheet.
pub fn termite_palette(theme: Theme) -> (&'static str, ThemePalette) {
    let p = palette(theme);
    let appearance = match theme {
        Theme::Light => ThemeAppearance::Light,
        Theme::Dark | Theme::HighContrast => ThemeAppearance::Dark,
    };
    let mut termite = ThemePalette::built_in(appearance);
    for (name, rgb) in [
        ("background", p.background),
        ("surface", p.surface),
        ("panel", p.chrome),
        ("boost", p.selected),
        ("foreground", p.text),
        ("primary", p.accent),
        ("secondary", p.info),
        ("accent", p.accent),
        ("success", p.success),
        ("warning", p.warning),
        ("error", p.danger),
        ("muted", p.muted),
    ] {
        termite.tokens.insert(name.to_owned(), rgb.color());
    }
    let text = Style {
        foreground: p.text.color(),
        background: p.background.color(),
        bold: false,
    };
    termite.styles = TermiteStyles {
        text,
        button: Style {
            background: p.chrome.color(),
            ..text
        },
        focused_button: Style {
            foreground: p.on_accent.color(),
            background: p.accent.color(),
            bold: true,
        },
        disabled_button: Style {
            foreground: p.muted.color(),
            ..text
        },
    };
    (theme.termite_name(), termite)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// WCAG AA for normal text.
    const AA: f64 = 4.5;

    #[test]
    fn text_and_accent_tokens_meet_aa_on_every_background() {
        for theme in Theme::ALL {
            let p = palette(theme);
            let readable = [
                ("text", p.text),
                ("muted", p.muted),
                ("accent", p.accent),
                ("success", p.success),
                ("warning", p.warning),
                ("danger", p.danger),
                ("info", p.info),
            ];
            for (background_name, background) in [
                ("background", p.background),
                ("surface", p.surface),
                ("chrome", p.chrome),
            ] {
                for (name, color) in readable {
                    let ratio = color.contrast(background);
                    assert!(
                        ratio >= AA,
                        "{theme}: {name} on {background_name} is {ratio:.2}:1"
                    );
                }
            }
            let selected = p.text.contrast(p.selected);
            assert!(selected >= AA, "{theme}: text on selected is {selected:.2}");
            let on_accent = p.on_accent.contrast(p.accent);
            assert!(on_accent >= AA, "{theme}: on-accent is {on_accent:.2}");
        }
    }

    #[test]
    fn high_contrast_has_no_dim_text() {
        let p = palette(Theme::HighContrast);
        assert_eq!(p.muted, p.text);
        assert!(p.text.contrast(p.background) >= 20.0);
    }

    #[test]
    fn colorfgbg_picks_light_only_on_a_light_background() {
        assert_eq!(Theme::from_colorfgbg(Some("15;0")), Some(Theme::Dark));
        assert_eq!(Theme::from_colorfgbg(Some("0;15")), Some(Theme::Light));
        assert_eq!(
            Theme::from_colorfgbg(Some("0;default;7")),
            Some(Theme::Light)
        );
        assert_eq!(Theme::from_colorfgbg(Some("12;8")), Some(Theme::Dark));
        assert_eq!(Theme::from_colorfgbg(Some("nonsense")), None);
        assert_eq!(Theme::from_colorfgbg(None), None);
    }

    #[test]
    fn ctrl_t_cycles_through_every_theme_and_names_round_trip() {
        let mut theme = Theme::Dark;
        let mut seen = Vec::new();
        for _ in 0..3 {
            seen.push(theme);
            theme = theme.next();
        }
        assert_eq!(theme, Theme::Dark);
        assert_eq!(seen, Theme::ALL);
        for theme in Theme::ALL {
            assert_eq!(Theme::parse(theme.name()), Some(theme));
        }
        assert_eq!(Theme::parse("solarized"), None);
    }

    #[test]
    fn every_stylesheet_and_palette_is_accepted_by_termite() {
        let mut session =
            termite::Session::headless(termite::Size::new(20, 4), termite::Theme::default())
                .unwrap_or_else(|e| panic!("{e}"));
        for theme in Theme::ALL {
            session
                .set_stylesheet(&stylesheet(theme))
                .unwrap_or_else(|e| panic!("{theme}: {e}"));
            let (name, palette) = termite_palette(theme);
            session
                .register_theme(name, palette)
                .unwrap_or_else(|e| panic!("{theme}: {e}"));
            session
                .switch_theme(name)
                .unwrap_or_else(|e| panic!("{theme}: {e}"));
        }
    }
}
