//! The model and reasoning effort a worker runs on.
//!
//! The person owns the mapping: `init --model KIND=MODEL[@EFFORT]` sets a run's default for an
//! agent kind, sub-runs inherit it, and `start --model/--effort` sets one task's. horch knows no
//! model names. It knows only how each agent kind takes a model and an effort on its command line.

use super::*;

/// A model and an effort; an absent part is the agent's own default.
#[derive(Serialize, Deserialize, Clone, Default, PartialEq, Eq, Debug)]
pub struct Choice {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
}

impl Choice {
    pub fn is_default(&self) -> bool {
        self.model.is_none() && self.effort.is_none()
    }

    /// As `init --model` takes it after `KIND=`: "MODEL", "MODEL@EFFORT" or "@EFFORT".
    pub fn spec(&self) -> String {
        let effort = self
            .effort
            .as_deref()
            .map(|e| format!("@{e}"))
            .unwrap_or_default();
        format!("{}{effort}", self.model.as_deref().unwrap_or_default())
    }

    /// "model M, effort E" with the parts that are set; "" for the agent's defaults.
    pub fn describe(&self) -> String {
        let parts: Vec<String> = [("model", &self.model), ("effort", &self.effort)]
            .iter()
            .filter_map(|(what, v)| v.as_ref().map(|v| format!("{what} {v}")))
            .collect();
        parts.join(", ")
    }
}

/// The agent kind's own flags for `c`. Errs for a kind horch has no flags for, rather than guess.
pub fn agent_args(kind: &str, c: &Choice) -> Result<Vec<String>, String> {
    if c.is_default() {
        return Ok(vec![]);
    }
    let (model, effort): (&str, fn(&str) -> [String; 2]) = match kind {
        "claude" => ("--model", |e| ["--effort".into(), e.into()]),
        "codex" => ("-m", |e| {
            ["-c".into(), format!("model_reasoning_effort={e}")]
        }),
        _ => {
            return Err(format!(
                "horch does not know how {kind} takes a model or effort (it knows claude and codex); \
                 start {kind} without --model and --effort, or give that run default only to claude or codex"
            ));
        }
    };
    let mut args = vec![];
    if let Some(m) = &c.model {
        args.extend([model.to_string(), m.clone()]);
    }
    if let Some(e) = &c.effort {
        args.extend(effort(e));
    }
    Ok(args)
}

/// Does horch know how `kind` takes a model? Only then can the person's choice reach its workers.
pub fn takes_model(kind: &str) -> bool {
    let probe = Choice {
        model: Some("m".into()),
        effort: None,
    };
    agent_args(kind, &probe).is_ok()
}

/// A model or effort as given on the command line: one word an agent's flag can take.
pub fn word(what: &str, s: &str) -> Result<String, String> {
    let ok = !s.is_empty()
        && !s.starts_with('-')
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || "._:/[]-".contains(c));
    if ok {
        Ok(s.to_string())
    } else {
        Err(format!(
            "{what} '{s}' is not a name an agent takes: letters, digits and . _ : / [ ] -, not starting with -"
        ))
    }
}

/// `KIND=MODEL[@EFFORT]`, as `init --model` and `preflight --model` take it.
pub fn parse_default(s: &str) -> Result<(String, Choice), String> {
    let usage = || {
        format!("--model takes KIND=MODEL or KIND=MODEL@EFFORT, as in claude=<model>; got '{s}'")
    };
    let (kind, rest) = s.split_once('=').ok_or_else(usage)?;
    let (model, effort) = match rest.split_once('@') {
        Some((m, e)) => (m, Some(e)),
        None => (rest, None),
    };
    if kind.is_empty() || model.is_empty() {
        return Err(usage());
    }
    let c = Choice {
        model: Some(word("model", model)?),
        effort: effort.map(|e| word("effort", e)).transpose()?,
    };
    agent_args(kind, &c)?;
    Ok((kind.to_string(), c))
}

/// Every `--model` option of a command, one per agent kind.
pub fn defaults(given: Vec<String>) -> Result<BTreeMap<String, Choice>, String> {
    let mut out = BTreeMap::new();
    for g in given {
        let (kind, c) = parse_default(&g)?;
        if out.insert(kind.clone(), c).is_some() {
            return Err(format!("--model gives {kind} twice"));
        }
    }
    Ok(out)
}

/// The run's defaults as one line: "claude=M@E; codex=M".
pub fn line(defaults: &BTreeMap<String, Choice>) -> String {
    defaults
        .iter()
        .map(|(k, c)| format!("{k}={}", c.spec()))
        .collect::<Vec<_>>()
        .join("; ")
}

/// What a task starts on: `--model` replaces the kind's run default, effort included; `--effort`
/// alone keeps the default's model.
pub fn for_task(
    defaults: &BTreeMap<String, Choice>,
    kind: &str,
    model: Option<String>,
    effort: Option<String>,
) -> Choice {
    let default = defaults.get(kind).cloned().unwrap_or_default();
    match model {
        Some(m) => Choice {
            model: Some(m),
            effort,
        },
        None => Choice {
            model: default.model,
            effort: effort.or(default.effort),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn c(model: Option<&str>, effort: Option<&str>) -> Choice {
        Choice {
            model: model.map(String::from),
            effort: effort.map(String::from),
        }
    }

    #[test]
    fn flags_per_kind() {
        assert_eq!(
            agent_args("claude", &c(Some("m1"), Some("high"))).unwrap(),
            ["--model", "m1", "--effort", "high"]
        );
        assert_eq!(
            agent_args("codex", &c(Some("m2"), Some("low"))).unwrap(),
            ["-m", "m2", "-c", "model_reasoning_effort=low"]
        );
        assert_eq!(
            agent_args("codex", &c(None, Some("low"))).unwrap(),
            ["-c", "model_reasoning_effort=low"]
        );
        assert!(agent_args("gemini", &c(None, None)).unwrap().is_empty());
        assert!(agent_args("gemini", &c(Some("m"), None)).is_err());
    }

    #[test]
    fn defaults_and_overrides() {
        let d = defaults(vec!["claude=m1@high".into(), "codex=m2".into()]).unwrap();
        assert_eq!(line(&d), "claude=m1@high; codex=m2");
        assert_eq!(
            for_task(&d, "claude", None, None),
            c(Some("m1"), Some("high"))
        );
        assert_eq!(
            for_task(&d, "claude", None, Some("low".into())),
            c(Some("m1"), Some("low"))
        );
        assert_eq!(
            for_task(&d, "claude", Some("m3".into()), None),
            c(Some("m3"), None)
        );
        assert_eq!(for_task(&d, "gemini", None, None), c(None, None));
        for bad in [
            "claude",
            "claude=",
            "=m",
            "claude=m@",
            "claude=-m",
            "claude=a b",
            "pi=m",
        ] {
            assert!(defaults(vec![bad.into()]).is_err(), "{bad}");
        }
        assert!(defaults(vec!["claude=a".into(), "claude=b".into()]).is_err());
    }
}
