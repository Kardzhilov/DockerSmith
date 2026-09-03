//! Color themes for the TUI. Themes are simple palettes selected by name.

use ratatui::style::Color;

/// A named color palette.
#[derive(Debug, Clone)]
pub struct Theme {
    pub name: &'static str,
    /// Primary accent (selected rows, active tab).
    pub accent: Color,
    /// Secondary accent (headers, labels).
    pub secondary: Color,
    /// Normal foreground text.
    pub fg: Color,
    /// Dimmed/help text.
    pub dim: Color,
    /// "Update available" / warning color.
    pub warn: Color,
    /// "Up to date" / success color.
    pub ok: Color,
    /// Error color.
    pub err: Color,
    /// Border color.
    pub border: Color,
}

impl Theme {
    /// All built-in themes, in cycle order.
    pub fn all() -> &'static [&'static str] {
        &[
            "midnight",
            "solar",
            "gruvbox",
            "solar-light",
            "ansi",
            "mono",
        ]
    }

    /// Look up a theme by name, falling back to `midnight`.
    pub fn by_name(name: &str) -> Theme {
        match name {
            "solar" => Theme::solar(),
            "gruvbox" => Theme::gruvbox(),
            "solar-light" => Theme::solar_light(),
            "ansi" => Theme::ansi(),
            "mono" => Theme::mono(),
            _ => Theme::midnight(),
        }
    }

    /// Return the next theme name in cycle order.
    pub fn next(name: &str) -> &'static str {
        let all = Theme::all();
        let idx = all.iter().position(|n| *n == name).unwrap_or(0);
        all[(idx + 1) % all.len()]
    }

    fn midnight() -> Theme {
        Theme {
            name: "midnight",
            accent: Color::Rgb(122, 162, 247),
            secondary: Color::Rgb(158, 206, 106),
            fg: Color::Rgb(192, 202, 245),
            dim: Color::Rgb(169, 177, 214),
            warn: Color::Rgb(224, 175, 104),
            ok: Color::Rgb(158, 206, 106),
            err: Color::Rgb(247, 118, 142),
            border: Color::Rgb(65, 72, 104),
        }
    }

    fn solar() -> Theme {
        Theme {
            name: "solar",
            accent: Color::Rgb(38, 139, 210),
            secondary: Color::Rgb(133, 153, 0),
            fg: Color::Rgb(131, 148, 150),
            dim: Color::Rgb(147, 161, 161),
            warn: Color::Rgb(181, 137, 0),
            ok: Color::Rgb(133, 153, 0),
            err: Color::Rgb(220, 50, 47),
            border: Color::Rgb(88, 110, 117),
        }
    }

    fn gruvbox() -> Theme {
        Theme {
            name: "gruvbox",
            accent: Color::Rgb(131, 165, 152),
            secondary: Color::Rgb(184, 187, 38),
            fg: Color::Rgb(235, 219, 178),
            dim: Color::Rgb(189, 174, 147),
            warn: Color::Rgb(250, 189, 47),
            ok: Color::Rgb(184, 187, 38),
            err: Color::Rgb(251, 73, 52),
            border: Color::Rgb(80, 73, 69),
        }
    }

    fn mono() -> Theme {
        Theme {
            name: "mono",
            accent: Color::White,
            secondary: Color::Gray,
            fg: Color::Gray,
            dim: Color::Gray,
            warn: Color::White,
            ok: Color::Gray,
            err: Color::White,
            border: Color::DarkGray,
        }
    }

    fn solar_light() -> Theme {
        Theme {
            name: "solar-light",
            accent: Color::Rgb(0, 96, 128),
            secondary: Color::Rgb(72, 92, 0),
            fg: Color::Rgb(52, 73, 79),
            dim: Color::Rgb(88, 110, 117),
            warn: Color::Rgb(133, 90, 0),
            ok: Color::Rgb(72, 92, 0),
            err: Color::Rgb(190, 30, 30),
            border: Color::Rgb(101, 123, 131),
        }
    }

    fn ansi() -> Theme {
        Theme {
            name: "ansi",
            accent: Color::Cyan,
            secondary: Color::Green,
            fg: Color::Reset,
            dim: Color::Gray,
            warn: Color::Yellow,
            ok: Color::Green,
            err: Color::Red,
            border: Color::DarkGray,
        }
    }
}
