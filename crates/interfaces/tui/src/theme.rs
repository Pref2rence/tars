//! Adaptive color theme tokens and geometric glyph constants for `tars-tui`.

use ratatui::style::Color;
use tars_config::TuiTheme;

/// User-selectable or config-driven color theme mode.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum ThemeMode {
    /// Follow terminal background polarity detected at startup (falls back to dark).
    #[default]
    Auto,
    /// Built-in dark color palette.
    Dark,
    /// Built-in light color palette tuned for high contrast on white/cream backgrounds.
    Light,
    /// Built-in high-contrast color palette.
    HighContrast,
}

impl ThemeMode {
    /// Convert a shared `[tui] theme` configuration value into [`ThemeMode`].
    pub(crate) fn from_config(theme: TuiTheme) -> Self {
        match theme {
            TuiTheme::Auto => Self::Auto,
            TuiTheme::Dark => Self::Dark,
            TuiTheme::Light => Self::Light,
            TuiTheme::HighContrast => Self::HighContrast,
        }
    }

    /// Parse a `/theme` argument (`auto`, `dark`, `light`, or `high-contrast`).
    pub(crate) fn parse(raw: &str) -> Option<Self> {
        TuiTheme::parse(raw).map(Self::from_config)
    }

    /// Canonical kebab-case identifier for this theme mode.
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Dark => "dark",
            Self::Light => "light",
            Self::HighContrast => "high-contrast",
        }
    }

    /// Concrete resolved palette name (`dark`, `light`, or `high-contrast`).
    pub(crate) const fn resolved_label(self, detected_dark: bool) -> &'static str {
        match self {
            Self::Auto => {
                if detected_dark {
                    "dark"
                } else {
                    "light"
                }
            }
            Self::Dark => "dark",
            Self::Light => "light",
            Self::HighContrast => "high-contrast",
        }
    }
}

impl std::fmt::Display for ThemeMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::str::FromStr for ThemeMode {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s).ok_or_else(|| {
            format!("unknown theme: '{s}' (expected 'auto', 'dark', 'light', or 'high-contrast')")
        })
    }
}

/// Semantic color palette threaded through every TUI surface, markdown, and transcript renderer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Theme {
    pub(crate) accent: Color,
    pub(crate) muted: Color,
    pub(crate) ok: Color,
    pub(crate) err: Color,
    pub(crate) warn: Color,
    pub(crate) amber: Color,
    pub(crate) primary: Color,
    /// Filled background for quiet blocks (user turns, later approval cards).
    pub(crate) surface: Color,
    /// Foreground ink inside [`Self::surface`] blocks so contrast stays self-consistent.
    pub(crate) surface_fg: Color,
    pub(crate) full_access: Color,
    pub(crate) diff_add: Color,
    pub(crate) diff_del: Color,
    pub(crate) diff_hunk: Color,
    pub(crate) syntax_keyword: Color,
    pub(crate) syntax_type: Color,
    pub(crate) syntax_string: Color,
    pub(crate) syntax_number: Color,
    pub(crate) find_active_fg: Color,
    pub(crate) find_active_bg: Color,
    pub(crate) find_match_fg: Color,
    pub(crate) find_match_bg: Color,
    /// Inline code (`Event::Code`) foreground ink without background fill so light/dark terminals stay crisp.
    pub(crate) inline_code: Color,
    /// Stronger/deeper accent for `!!` attach-to-next-turn user shell mode vs single-`!` local shell (`warn`).
    pub(crate) shell_attach: Color,
}

impl Default for Theme {
    fn default() -> Self {
        Self::dark()
    }
}

impl Theme {
    /// Built-in dark terminal palette.
    pub(crate) const fn dark() -> Self {
        Self {
            accent: Color::Cyan,
            muted: Color::Indexed(245),
            ok: Color::Green,
            err: Color::Red,
            warn: Color::Yellow,
            amber: Color::Indexed(214),
            primary: Color::Reset,
            surface: Color::Indexed(235),
            surface_fg: Color::Indexed(253),
            full_access: Color::LightRed,
            diff_add: Color::Green,
            diff_del: Color::Red,
            diff_hunk: Color::Cyan,
            syntax_keyword: Color::Magenta,
            syntax_type: Color::Cyan,
            syntax_string: Color::Green,
            syntax_number: Color::Yellow,
            find_active_fg: Color::Cyan,
            find_active_bg: Color::Reset,
            find_match_fg: Color::Yellow,
            find_match_bg: Color::DarkGray,
            inline_code: Color::Indexed(172),
            shell_attach: Color::Indexed(166),
        }
    }

    /// Built-in light terminal palette with high-contrast ink colors (never pale yellow/cyan).
    pub(crate) const fn light() -> Self {
        Self {
            accent: Color::Indexed(24),
            muted: Color::Indexed(242),
            ok: Color::Indexed(28),
            err: Color::Indexed(160),
            warn: Color::Indexed(130),
            amber: Color::Indexed(130),
            primary: Color::Reset,
            surface: Color::Indexed(255),
            surface_fg: Color::Indexed(235),
            full_access: Color::Indexed(160),
            diff_add: Color::Indexed(28),
            diff_del: Color::Indexed(160),
            diff_hunk: Color::Indexed(24),
            syntax_keyword: Color::Indexed(127),
            syntax_type: Color::Indexed(30),
            syntax_string: Color::Indexed(28),
            syntax_number: Color::Indexed(130),
            find_active_fg: Color::White,
            find_active_bg: Color::Indexed(24),
            find_match_fg: Color::Black,
            find_match_bg: Color::Indexed(222),
            inline_code: Color::Indexed(130),
            shell_attach: Color::Indexed(124),
        }
    }

    /// Built-in high-contrast terminal palette.
    pub(crate) const fn high_contrast() -> Self {
        Self {
            accent: Color::LightCyan,
            muted: Color::Gray,
            ok: Color::LightGreen,
            err: Color::LightRed,
            warn: Color::LightYellow,
            amber: Color::Indexed(214),
            primary: Color::Reset,
            surface: Color::Indexed(236),
            surface_fg: Color::White,
            full_access: Color::LightRed,
            diff_add: Color::LightGreen,
            diff_del: Color::LightRed,
            diff_hunk: Color::LightCyan,
            syntax_keyword: Color::LightMagenta,
            syntax_type: Color::LightCyan,
            syntax_string: Color::LightGreen,
            syntax_number: Color::LightYellow,
            find_active_fg: Color::Black,
            find_active_bg: Color::LightCyan,
            find_match_fg: Color::Black,
            find_match_bg: Color::Yellow,
            inline_code: Color::LightYellow,
            shell_attach: Color::LightRed,
        }
    }

    /// Resolve a [`Theme`] for `mode` given `detected_dark` terminal polarity.
    pub(crate) const fn for_mode(mode: ThemeMode, detected_dark: bool) -> Self {
        match mode {
            ThemeMode::Auto => {
                if detected_dark {
                    Self::dark()
                } else {
                    Self::light()
                }
            }
            ThemeMode::Dark => Self::dark(),
            ThemeMode::Light => Self::light(),
            ThemeMode::HighContrast => Self::high_contrast(),
        }
    }

    /// Style applied to `/find` matches over a base transcript span style.
    pub(crate) fn find_highlight_style(
        &self,
        base: ratatui::style::Style,
        is_active: bool,
    ) -> ratatui::style::Style {
        use ratatui::style::Modifier;
        if is_active {
            if self.find_active_bg == Color::Reset {
                base.fg(self.find_active_fg)
                    .add_modifier(Modifier::REVERSED | Modifier::BOLD)
            } else {
                base.fg(self.find_active_fg)
                    .bg(self.find_active_bg)
                    .add_modifier(Modifier::BOLD)
            }
        } else {
            base.fg(self.find_match_fg)
                .bg(self.find_match_bg)
                .add_modifier(Modifier::UNDERLINED)
        }
    }
}

/// Geometric glyph for thinking / reasoning state (used in activity bar and preview).
pub(crate) const THINKING_GLYPH: &str = "◇";
/// Geometric glyph for succeeded tool cards in the committed transcript.
pub(crate) const TOOL_OK_GLYPH: &str = "▸";
/// Geometric glyph for succeeded live tools in `ToolView`.
pub(crate) const TOOL_DONE_GLYPH: &str = "▸";
/// Geometric glyph for failed or denied tools.
pub(crate) const TOOL_ERR_GLYPH: &str = "✗";
/// Geometric glyph for unknown-outcome or not-executed tools.
pub(crate) const TOOL_WARN_GLYPH: &str = "?";
/// Geometric glyph for unpaired tool declarations awaiting result or repair.
pub(crate) const TOOL_UNPAIRED_GLYPH: &str = "○";
/// Left-rail prefix for indented tool details and inline diffs.
pub(crate) const RAIL_PREFIX: &str = "  │ ";
/// Braille spinner frames for active live tools.
pub(crate) const SPINNER_FRAMES: &[&str] = &["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
