//! Recognize the rendered Claude Code and Codex input boxes in Herdr's ANSI snapshot.

#[derive(Default)]
struct Row<'a> {
    plain: String,
    strong: String,
    background: Option<&'a str>,
}

impl<'a> Row<'a> {
    fn parse(line: &'a str) -> Self {
        let mut row = Self::default();
        let mut faint = false;
        let mut spans = line.split('\x1b');
        let first = spans.next().unwrap_or_default();
        row.plain.push_str(first);
        row.strong.push_str(first);
        for span in spans {
            let Some((sgr, text)) = span.strip_prefix('[').and_then(|s| s.split_once('m')) else {
                // Unrecognized escape sequences cannot prove that the row is empty.
                row.strong.push('\x1b');
                continue;
            };
            let mut modes = sgr.split(';');
            while let Some(mode) = modes.next() {
                match mode {
                    "" | "0" | "22" => faint = false,
                    "2" => faint = true,
                    "38" | "48" | "58" => {
                        let color = match modes.next() {
                            Some("2") => modes.nth(2),
                            Some("5") => modes.next(),
                            _ => None,
                        };
                        if mode == "48" && color.is_some() {
                            row.background = Some(sgr);
                        }
                    }
                    "40" | "41" | "42" | "43" | "44" | "45" | "46" | "47" | "100" | "101"
                    | "102" | "103" | "104" | "105" | "106" | "107" => {
                        row.background = Some(sgr);
                    }
                    _ => {}
                }
            }
            row.plain.push_str(text);
            if !faint {
                row.strong.push_str(text);
            }
        }
        row
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Composer {
    Empty,
    Draft,
    Unknown,
}

pub(super) fn classify(kind: &str, screen: &str) -> Composer {
    use Composer::{Draft, Empty, Unknown};

    let rows: Vec<_> = screen.lines().map(Row::parse).collect();
    let is_rule = |row: &Row<'_>| {
        let line = row.plain.trim();
        line.starts_with("──") && line.chars().all(|ch| ch == '─')
    };
    match kind {
        "claude" => {
            // The last divider closes the composer. Wrapped and multiline drafts take extra rows.
            let Some(end) = rows.iter().rposition(is_rule) else {
                return Unknown;
            };
            let Some(start) = rows[..end].iter().rposition(is_rule) else {
                return Unknown;
            };
            let input = &rows[start + 1];
            if start + 1 == end || !input.plain.trim_start().starts_with(['❯', '>']) {
                return Unknown;
            }
            if start + 2 == end && matches!(input.strong.trim(), "❯" | ">") {
                Empty
            } else {
                Draft
            }
        }
        "codex" => {
            let Some(i) = rows
                .iter()
                .rposition(|row| row.plain.trim_start().starts_with('›'))
            else {
                return Unknown;
            };
            let input = &rows[i];
            let blank_edge = |row: &Row<'_>| {
                row.plain.trim().is_empty()
                    && row.background.is_some()
                    && row.background == input.background
            };
            if i == 0 || !blank_edge(&rows[i - 1]) || !rows[i + 1..].iter().any(blank_edge) {
                return Unknown;
            }
            if !rows.get(i + 1).is_some_and(blank_edge)
                || rows
                    .get(i + 2)
                    .is_some_and(|row| row.background == input.background)
                || input.strong.trim() != "›"
            {
                return Draft;
            }
            match input.plain.trim() {
                "›" | "› Ask Codex to do anything" => Empty,
                _ => Unknown,
            }
        }
        _ => Unknown,
    }
}

#[cfg(test)]
mod tests {
    use super::{Composer::*, classify};

    #[test]
    fn claude_accepts_empty_and_faint_suggestions() {
        assert_eq!(
            classify(
                "claude",
                "────\n❯\u{a0}\x1b[2mTry \"fix lint\"\x1b[0m\n────"
            ),
            Empty
        );
        assert_eq!(classify("claude", "────\n❯\n────\n  status"), Empty);
        for screen in [
            "────\n❯ Try \"fix lint\"\n────",
            "────\n❯\u{a0}문구가 더\n────",
            "────\n❯\n  text on the next row\n────",
            "────\n❯ \x1b[38;2;2;0;0mcolored draft\n────",
        ] {
            assert_eq!(classify("claude", screen), Draft);
        }
        assert_eq!(classify("claude", "❯ 1. Yes"), Unknown);
        assert_eq!(classify("claude", "────\n$ New prompt\n────"), Unknown);
    }

    #[test]
    fn codex_requires_empty_styled_composer() {
        let edge = "\x1b[48;2;65;69;76m \x1b[0m";
        let painted = "\x1b[48;2;65;69;76m";
        let screen = |text: &str| format!("{edge}\n{painted}› {text}\n{edge}");
        assert_eq!(
            classify("codex", &screen("\x1b[2mAsk Codex to do anything\x1b[0m")),
            Empty
        );
        assert_eq!(classify("codex", &screen("")), Empty);
        assert_eq!(
            classify("codex", &screen("Ask Codex to do anything")),
            Draft
        );
        assert_eq!(classify("codex", &screen("문구가 더")), Draft);
        assert_eq!(classify("codex", &screen("\n continuation")), Draft);
        assert_eq!(classify("codex", "› 1. Trust and continue"), Unknown);
        assert_eq!(classify("codex", "›\nAgent Command Center"), Unknown);
        assert_eq!(classify("unknown", &screen("")), Unknown);
        assert_eq!(classify("codex", "Transcript with no composer"), Unknown);
        assert_eq!(
            classify("codex", &screen("\x1b[2mType your next message\x1b[0m")),
            Unknown
        );
    }
}
