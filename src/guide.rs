//! `horch guide`: orchestration guidance compiled into the binary, so it always matches this version.

use crate::{Args, die};
use std::process::exit;

const GUIDE: &str = include_str!("../guide/orchestration.md");
const STUB: &str = include_str!("../guide/stub.md");
/// Every file in guide/references; test/guards.sh checks that none is missing.
const REFERENCES: &[(&str, &str)] = &[
    (
        "sub-teams",
        include_str!("../guide/references/sub-teams.md"),
    ),
    ("plugins", include_str!("../guide/references/plugins.md")),
    ("accounts", include_str!("../guide/references/accounts.md")),
    ("machines", include_str!("../guide/references/machines.md")),
    ("cleanup", include_str!("../guide/references/cleanup.md")),
];
/// scripts/install.sh overwrites an installed SKILL.md only while this exact line is in it.
const MARKER: &str = "<!-- Installed by horch from `horch guide --stub`. Delete this line to keep your own edits. -->";

/// The guide's frontmatter (with its `---` lines) and its body.
fn split_guide() -> (&'static str, &'static str) {
    let end = GUIDE[4..]
        .find("\n---\n")
        .map(|i| i + 4 + "\n---\n".len())
        .expect("guide/orchestration.md starts with frontmatter");
    GUIDE.split_at(end)
}

fn reference(name: &str) -> Option<&'static str> {
    REFERENCES.iter().find(|(n, _)| *n == name).map(|(_, t)| *t)
}

fn names() -> String {
    REFERENCES
        .iter()
        .map(|(n, _)| *n)
        .collect::<Vec<_>>()
        .join("\n")
}

/// horch guide [--reference NAME | --references | --full | --stub]
pub fn cmd_guide(mut a: Args) {
    let (front, body) = split_guide();
    let out = if let Some(name) = a.opt("--reference") {
        reference(&name)
            .unwrap_or_else(|| {
                eprintln!("horch: no reference '{name}'. Available:\n{}", names());
                exit(1)
            })
            .to_string()
    } else if a.flag("--references") {
        names() + "\n"
    } else if a.flag("--full") {
        REFERENCES
            .iter()
            .fold(body.trim_start().to_string(), |s, (n, t)| {
                format!("{s}\n<!-- reference: {n} -->\n\n{t}")
            })
    } else if a.flag("--stub") {
        format!("{front}{MARKER}\n\n{STUB}")
    } else {
        body.trim_start().to_string()
    };
    if !a.0.is_empty() {
        die("usage: horch guide [--reference NAME | --references | --full | --stub]");
    }
    crate::retro::event("guide", serde_json::json!({"bytes": out.len()}));
    print!("{out}");
}
