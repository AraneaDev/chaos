//! Which colours and signs this terminal gets.

use super::kit::colours::{self, Colours};
use ratatui::style::{Color, Modifier, Style};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Dark,
    Light,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Depth {
    Full,
    Indexed,
    Basic,
    /// `NO_COLOR` is set.
    None,
}

/// What a colour is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Text,
    Quiet,
    QuietSelected,
    Accent,
    Second,
    Good,
    Look,
    Wrong,
    Line,
    AddedText,
    RemovedText,
}

/// What a ground is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ground {
    Panel,
    Selected,
    Raised,
    Sunken,
    Stripe,
    Added,
    Removed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Look {
    pub mode: Mode,
    pub depth: Depth,
    /// Without the kanji, and with bars, signs and edges of ASCII.
    pub ascii: bool,
}

/// The light set of the kit in 256 colours, which the kit does not have itself.
const LIGHT256: Colours = Colours {
    text: Color::Indexed(232),
    quiet: Color::Indexed(240),
    quiet_selected: Color::Indexed(240),
    accent: Color::Indexed(22),
    second: Color::Indexed(57),
    good: Color::Indexed(22),
    look: Color::Indexed(58),
    wrong: Color::Indexed(124),
    panel: Color::Indexed(255),
    selected: Color::Indexed(194),
    raised: Color::Indexed(254),
    sunken: Color::Indexed(254),
    stripe: Color::Indexed(255),
    line: Color::Indexed(250),
    added: Color::Indexed(194),
    removed: Color::Indexed(224),
    added_text: Color::Indexed(232),
    removed_text: Color::Indexed(232),
};

/// For a light ground with 16 colours. The bright ones, green, yellow and grey cannot be read
/// there, and the signs keep the states apart.
const LIGHT_BASIC: Colours = Colours {
    quiet: Color::Reset,
    accent: Color::Blue,
    second: Color::Blue,
    good: Color::Blue,
    look: Color::Magenta,
    wrong: Color::Red,
    ..colours::BASIC
};

/// What the environment and the command line say.
#[derive(Debug, Clone, Copy, Default)]
pub struct Asked {
    pub light: bool,
    pub ascii: bool,
}

impl Look {
    pub fn of(asked: Asked, var: impl Fn(&str) -> Option<String>) -> Look {
        let is_set = |name| var(name).is_some_and(|value| !value.is_empty());
        let term = var("TERM").unwrap_or_default();
        let colorterm = var("COLORTERM").unwrap_or_default().to_lowercase();
        let depth = if is_set("NO_COLOR") {
            Depth::None
        } else if is_set("WT_SESSION") || colorterm == "truecolor" || colorterm == "24bit" {
            // Windows Terminal shows every colour and does not say so.
            Depth::Full
        } else if term.contains("256color") {
            Depth::Indexed
        } else {
            Depth::Basic
        };
        // `15;0`: the last number is the ground, and 7 and 9 to 15 are light.
        let ground = var("COLORFGBG").and_then(|value| value.rsplit(';').next()?.parse().ok());
        let is_light = asked.light || matches!(ground, Some(7u8 | 9..=15));
        let locale = ["LC_ALL", "LC_CTYPE", "LANG"]
            .into_iter()
            .find(|name| is_set(name));
        let locale = locale.and_then(&var).unwrap_or_default().to_lowercase();
        let is_utf8 = locale.contains("utf-8") || locale.contains("utf8");
        // A Mac sets no locale for a program that does not run in its own terminal.
        let ascii = asked.ascii || !(is_utf8 || cfg!(target_os = "macos") && locale.is_empty());
        Look {
            mode: if is_light { Mode::Light } else { Mode::Dark },
            depth,
            ascii,
        }
    }

    pub fn other_mode(self) -> Look {
        let mode = match self.mode {
            Mode::Dark => Mode::Light,
            Mode::Light => Mode::Dark,
        };
        Look { mode, ..self }
    }

    fn colours(&self) -> &'static Colours {
        match (self.depth, self.mode) {
            (Depth::Full, Mode::Dark) => &colours::DARK,
            (Depth::Full, Mode::Light) => &colours::LIGHT,
            (Depth::Indexed, Mode::Dark) => &colours::DARK256,
            (Depth::Indexed, Mode::Light) => &LIGHT256,
            (_, Mode::Dark) => &colours::BASIC,
            (_, Mode::Light) => &LIGHT_BASIC,
        }
    }

    /// Whether there are colours to spare for grounds. Without them lines keep things apart.
    pub fn has_grounds(&self) -> bool {
        self.depth != Depth::None && self.colours().panel != Color::Reset
    }

    pub fn style(&self, role: Role, bold: bool) -> Style {
        let style = match bold {
            true => Style::new().add_modifier(Modifier::BOLD),
            false => Style::new(),
        };
        if self.depth == Depth::None {
            return style;
        }
        let c = self.colours();
        style.fg(match role {
            Role::Text => c.text,
            Role::Quiet => c.quiet,
            Role::QuietSelected => c.quiet_selected,
            Role::Accent => c.accent,
            Role::Second => c.second,
            Role::Good => c.good,
            Role::Look => c.look,
            Role::Wrong => c.wrong,
            Role::Line => c.line,
            Role::AddedText => c.added_text,
            Role::RemovedText => c.removed_text,
        })
    }

    pub fn ground(&self, ground: Ground) -> Color {
        if !self.has_grounds() {
            return Color::Reset;
        }
        let c = self.colours();
        match ground {
            Ground::Panel => c.panel,
            Ground::Selected => c.selected,
            Ground::Raised => c.raised,
            Ground::Sunken => c.sunken,
            Ground::Stripe => c.stripe,
            Ground::Added => c.added,
            Ground::Removed => c.removed,
        }
    }

    /// The character as this terminal can show it.
    pub fn character(&self, c: char) -> char {
        if !self.ascii || c.is_ascii() {
            return c;
        }
        match c {
            '▌' | '│' => '|',
            '━' => '=',
            '─' | '·' => '-',
            '●' => '*',
            '▲' => '!',
            '✕' => 'x',
            '▸' | '›' => '>',
            '×' => 'x',
            '○' => 'o',
            '←' => '<',
            '→' => '>',
            '█' => '#',
            '▀' => '"',
            '▄' => '_',
            '↑' => '^',
            '↓' => 'v',
            '…' => '~',
            _ => '?',
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn look(vars: &[(&str, &str)]) -> Look {
        let var = |name: &str| {
            let all = [("LANG", "en_US.UTF-8")];
            let mut all = vars.iter().chain(&all);
            let found = all.find(|(n, _)| *n == name);
            found.map(|(_, value)| (*value).to_string())
        };
        Look::of(Asked::default(), var)
    }

    #[test]
    fn the_colours_follow_the_environment() {
        let depth = |vars: &[(&str, &str)]| look(vars).depth;
        assert_eq!(depth(&[("COLORTERM", "TrueColor")]), Depth::Full);
        assert_eq!(
            depth(&[("WT_SESSION", "x"), ("TERM", "xterm")]),
            Depth::Full
        );
        assert_eq!(depth(&[("TERM", "tmux-256color")]), Depth::Indexed);
        assert_eq!(depth(&[("TERM", "xterm")]), Depth::Basic);
        let without = [("NO_COLOR", "1"), ("COLORTERM", "truecolor")];
        assert_eq!(depth(&without), Depth::None);
        assert_eq!(
            depth(&[("NO_COLOR", ""), ("COLORTERM", "24bit")]),
            Depth::Full
        );
    }

    #[test]
    fn a_light_ground_is_seen_when_the_terminal_tells() {
        assert_eq!(look(&[("COLORFGBG", "0;15")]).mode, Mode::Light);
        assert_eq!(look(&[("COLORFGBG", "15;default;0")]).mode, Mode::Dark);
        assert_eq!(look(&[]).mode, Mode::Dark);
        assert_eq!(look(&[]).other_mode().mode, Mode::Light);
    }

    #[test]
    fn a_locale_without_utf_8_gets_ascii() {
        assert!(!look(&[]).ascii);
        assert!(look(&[("LC_ALL", "C")]).ascii);
        assert!(!look(&[("LC_ALL", ""), ("LC_CTYPE", "C.utf8")]).ascii);
        let ascii = look(&[("LC_ALL", "POSIX")]);
        assert_eq!(
            ['▌', 'a', '乱'].map(|c| ascii.character(c)),
            ['|', 'a', '?']
        );
    }

    #[test]
    fn without_colours_there_are_no_grounds() {
        assert!(look(&[("COLORTERM", "truecolor")]).has_grounds());
        assert!(!look(&[("TERM", "xterm")]).has_grounds());
        let none = look(&[("NO_COLOR", "1")]);
        assert_eq!(none.style(Role::Wrong, false), Style::new());
        assert_eq!(none.ground(Ground::Panel), Color::Reset);
    }
}
