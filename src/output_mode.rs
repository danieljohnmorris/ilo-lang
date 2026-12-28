//! Auto-compact JSON output detection for coding-agent environments (Zero v2 pattern).
//!
//! Priority order:
//! 1. Explicit `--compact` / `--no-compact` CLI flags.
//! 2. `ILO_OUTPUT=compact|full` environment variable.
//! 3. `AGENT_ENV_SIGNALS` presence (never triggers on generic `CI` or `TERM`).
//! 4. Default: full (pretty-printed) JSON.

/// Coding-agent environment variables that opt into compact JSON output by default.
/// Generic CI/terminal variables (`CI`, `TERM`, `GITHUB_ACTIONS`) are intentionally excluded.
pub const AGENT_ENV_SIGNALS: &[&str] = &[
    "CLAUDECODE",
    "CODEX_SANDBOX",
    "CURSOR_AGENT",
    "OPENCODE",
    "GEMINI_CLI",
    "AI_AGENT",
    "AIDER",
    "CONTINUE_CLI",
    "CLINE_CLI",
    "ROO_CODE",
    "WINDSURF_AGENT",
    "ANTIGRAVITY_CLI",
    "ILO_AGENT",
];

/// Resolve whether JSON output should be compact (single-line, minimal whitespace)
/// using explicit flags, `ILO_OUTPUT`, and `AGENT_ENV_SIGNALS`.
pub fn resolve_compact_json(explicit_compact: bool, explicit_no_compact: bool) -> bool {
    resolve_compact_json_with(explicit_compact, explicit_no_compact, |k| {
        std::env::var(k).ok()
    })
}

/// Testable variant of [`resolve_compact_json`] accepting a custom env lookup.
pub fn resolve_compact_json_with<F>(
    explicit_compact: bool,
    explicit_no_compact: bool,
    mut getenv: F,
) -> bool
where
    F: FnMut(&str) -> Option<String>,
{
    if explicit_compact {
        return true;
    }
    if explicit_no_compact {
        return false;
    }
    if let Some(val) = getenv("ILO_OUTPUT") {
        match val.trim().to_ascii_lowercase().as_str() {
            "compact" | "min" | "minified" | "1" | "true" => return true,
            "full" | "pretty" | "0" | "false" => return false,
            _ => {}
        }
    }
    AGENT_ENV_SIGNALS
        .iter()
        .any(|k| getenv(k).is_some_and(|v| !v.is_empty() && v != "0"))
}

/// Format a `serde_json::Value` as either compact or pretty-printed JSON.
pub fn format_json(val: &serde_json::Value, compact: bool) -> String {
    if compact {
        serde_json::to_string(val).unwrap_or_else(|_| "{}".to_string())
    } else {
        serde_json::to_string_pretty(val).unwrap_or_else(|_| "{}".to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_flags_win_over_env() {
        assert!(resolve_compact_json_with(true, false, |k| {
            (k == "ILO_OUTPUT").then(|| "full".to_string())
        }));
        assert!(!resolve_compact_json_with(false, true, |k| {
            (k == "CLAUDECODE").then(|| "1".to_string())
        }));
    }

    #[test]
    fn agent_env_signals_trigger_compact_but_ci_term_do_not() {
        assert!(resolve_compact_json_with(false, false, |k| {
            (k == "CLAUDECODE").then(|| "1".to_string())
        }));
        assert!(resolve_compact_json_with(false, false, |k| {
            (k == "GEMINI_CLI").then(|| "1".to_string())
        }));
        assert!(!resolve_compact_json_with(false, false, |k| {
            matches!(k, "CI" | "TERM" | "GITHUB_ACTIONS").then(|| "1".to_string())
        }));
    }
}
