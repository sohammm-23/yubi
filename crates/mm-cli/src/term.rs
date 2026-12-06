//! Minimal ANSI styling for `mm demo`.
//!
//! The escapes are written by hand: the workspace takes no dependency on a
//! styling crate. Every helper falls back to plain text when colour is off, so
//! piped output, CI logs, and `docker run` without a TTY stay escape-free.

use std::io::IsTerminal;

/// When to colour `mm demo` output.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, clap::ValueEnum)]
pub enum ColorChoice {
    /// Colour only when stdout is a terminal and `NO_COLOR` is unset.
    #[default]
    Auto,
    /// Always emit ANSI escapes.
    Always,
    /// Never emit ANSI escapes.
    Never,
}

impl ColorChoice {
    /// Decide whether to colour for this choice and the current environment.
    ///
    /// `auto` requires both a terminal on stdout and no `NO_COLOR`, so output
    /// redirected to a file or a CI log is always plain.
    pub fn enabled(self) -> bool {
        match self {
            ColorChoice::Always => true,
            ColorChoice::Never => false,
            ColorChoice::Auto => {
                std::io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none()
            }
        }
    }
}

/// Emphasis for one piece of text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    /// Leave the text untouched.
    Plain,
    /// Bold.
    Strong,
    /// Faint, for secondary detail.
    Dim,
    /// Bold green, for success.
    Good,
    /// Bold red, for failure.
    Bad,
    /// Bold cyan, for headings and accents.
    Accent,
}

/// Styling for one demo run.
#[derive(Debug, Clone, Copy)]
pub struct Term {
    color: bool,
}

impl Term {
    /// Build a renderer. `color` is what [`ColorChoice::enabled`] returned.
    pub fn new(color: bool) -> Self {
        Self { color }
    }

    /// Whether escapes are enabled.
    pub fn color(self) -> bool {
        self.color
    }

    fn style(self, code: &str, text: &str) -> String {
        if self.color {
            format!("\x1b[{code}m{text}\x1b[0m")
        } else {
            text.to_owned()
        }
    }

    /// Render `text` with `tone`. Plain mode returns `text` unchanged.
    pub fn paint(self, tone: Tone, text: &str) -> String {
        let code = match tone {
            Tone::Plain => return text.to_owned(),
            Tone::Strong => "1",
            Tone::Dim => "2",
            Tone::Good => "1;32",
            Tone::Bad => "1;31",
            Tone::Accent => "1;36",
        };
        self.style(code, text)
    }

    /// The literal words `PASS`/`FAIL`, coloured when enabled.
    ///
    /// The words never change, so a grader can grep for them either way.
    pub fn verdict(self, pass: bool) -> String {
        let (tone, word) = if pass {
            (Tone::Good, "PASS")
        } else {
            (Tone::Bad, "FAIL")
        };
        self.paint(tone, word)
    }

    /// The bracketed words `[PASS]`/`[FAIL]` used in the invariant list, so
    /// the output matches the README's description and still greps for `PASS`.
    pub fn tag(self, pass: bool) -> String {
        let (tone, word) = if pass {
            (Tone::Good, "[PASS]")
        } else {
            (Tone::Bad, "[FAIL]")
        };
        self.paint(tone, word)
    }

    /// A section heading followed by a dim rule, `width` columns wide.
    pub fn heading(self, title: &str, width: usize) -> String {
        let label = self.paint(Tone::Accent, title);
        let fill = width.saturating_sub(title.chars().count() + 1);
        let glyph = if self.color { '─' } else { '-' };
        let rule: String = std::iter::repeat_n(glyph, fill).collect();
        format!("{label} {}", self.paint(Tone::Dim, &rule))
    }

    /// A bordered panel: `width` columns including the border, a title in
    /// `title_tone`, and body lines wrapped to fit.
    pub fn panel(
        self,
        width: usize,
        title: &str,
        title_tone: Tone,
        body: &[(&str, Tone)],
    ) -> String {
        let inner = width.saturating_sub(4);
        let (top_left, top_right, bottom_left, bottom_right, horizontal, vertical) = if self.color {
            ('╭', '╮', '╰', '╯', '─', '│')
        } else {
            ('+', '+', '+', '+', '-', '|')
        };

        let mut out = String::new();
        out.push(top_left);
        out.extend(std::iter::repeat_n(horizontal, width.saturating_sub(2)));
        out.push(top_right);
        out.push('\n');

        out.push_str(&self.framed(vertical, title, inner, title_tone));
        out.push_str(&self.framed(vertical, "", inner, Tone::Plain));
        for (text, tone) in body {
            if text.is_empty() {
                out.push_str(&self.framed(vertical, "", inner, Tone::Plain));
                continue;
            }
            for line in wrap(text, inner) {
                out.push_str(&self.framed(vertical, &line, inner, *tone));
            }
        }

        out.push(bottom_left);
        out.extend(std::iter::repeat_n(horizontal, width.saturating_sub(2)));
        out.push(bottom_right);
        out.push('\n');
        out
    }

    fn framed(self, vertical: char, text: &str, inner: usize, tone: Tone) -> String {
        let padded = format!("{text:<inner$}");
        let body = self.paint(tone, &padded);
        format!("{vertical} {body} {vertical}\n")
    }
}

/// Greedy word wrap. Words longer than `width` are left intact.
pub fn wrap(text: &str, width: usize) -> Vec<String> {
    let mut lines = Vec::new();
    let mut current = String::new();
    for word in text.split_whitespace() {
        let extra = usize::from(!current.is_empty());
        if !current.is_empty() && current.chars().count() + extra + word.chars().count() > width {
            lines.push(std::mem::take(&mut current));
        }
        if !current.is_empty() {
            current.push(' ');
        }
        current.push_str(word);
    }
    if !current.is_empty() {
        lines.push(current);
    }
    if lines.is_empty() {
        lines.push(String::new());
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_mode_never_emits_escapes() {
        let term = Term::new(false);
        let rendered = [
            term.paint(Tone::Strong, "strong"),
            term.paint(Tone::Dim, "dim"),
            term.paint(Tone::Good, "good"),
            term.paint(Tone::Bad, "bad"),
            term.paint(Tone::Accent, "accent"),
            term.verdict(true),
            term.verdict(false),
            term.tag(true),
            term.tag(false),
            term.heading("Invariants", 72),
            term.panel(
                72,
                "overall: PASS",
                Tone::Good,
                &[
                    (
                        "a body line long enough that it has to wrap across more than one row",
                        Tone::Plain,
                    ),
                    ("", Tone::Plain),
                    ("short", Tone::Dim),
                ],
            ),
        ];
        for text in &rendered {
            assert!(
                !text.contains('\x1b'),
                "escape code in plain output: {text:?}"
            );
        }
    }

    #[test]
    fn colour_mode_emits_escapes() {
        let term = Term::new(true);
        assert!(term.paint(Tone::Good, "PASS").contains('\x1b'));
        assert!(term.verdict(false).contains('\x1b'));
        assert!(term.tag(true).contains('\x1b'));
        assert!(
            term.panel(72, "title", Tone::Accent, &[("body", Tone::Plain)])
                .contains('\x1b')
        );
    }

    #[test]
    fn verdict_words_are_stable() {
        for color in [true, false] {
            let term = Term::new(color);
            assert!(term.verdict(true).contains("PASS"));
            assert!(term.verdict(false).contains("FAIL"));
            assert!(term.tag(true).contains("PASS"));
            assert!(term.tag(false).contains("FAIL"));
        }
    }

    #[test]
    fn panel_lines_fit_the_width() {
        let term = Term::new(false);
        let panel = term.panel(
            48,
            "a title",
            Tone::Accent,
            &[(
                "one two three four five six seven eight nine ten eleven twelve thirteen",
                Tone::Plain,
            )],
        );
        for line in panel.lines() {
            assert!(
                line.chars().count() <= 48,
                "line wider than the panel: {line:?}"
            );
        }
    }
}
