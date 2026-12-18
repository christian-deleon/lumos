//! Schema metadata, default reference rendering, diffing, and non-destructive sync for `config.toml`.

use std::collections::{HashMap, HashSet};
use std::fmt::{self, Write as _};

use crate::keybindings::KeyAction;

/// Specification for a single configurable option in `config.toml`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConfigOption {
    /// Section header name (e.g. `Some("features")`), or `None` for top-level keys.
    pub section: Option<&'static str>,
    /// Canonical TOML key name.
    pub key: &'static str,
    /// Legacy/alias key names that also satisfy this option when present in a user's file.
    pub aliases: &'static [&'static str],
    /// Default TOML literal (e.g. `"false"`, `"25000"`, `"\"auto\""`, `"[]"`).
    pub default_toml: &'static str,
    /// Short human-readable description shown in comments and `lumos config diff`.
    pub description: &'static str,
}

/// Error returned when a user's `config.toml` cannot be parsed as valid TOML.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigSyncError(pub String);

impl fmt::Display for ConfigSyncError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ConfigSyncError {}

/// Outcome of syncing missing options into a `config.toml` string.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigSyncResult {
    /// Resulting TOML content (unchanged when `added` is empty).
    pub content: String,
    /// Options that were missing and newly inserted as commented lines.
    pub added: Vec<&'static ConfigOption>,
}

/// All structured configuration options in canonical display order.
pub const CONFIG_SCHEMA: &[ConfigOption] = &[
    ConfigOption {
        section: None,
        key: "theme",
        aliases: &[],
        default_toml: "\"auto\"",
        description: "Palette source: \"auto\" (follow Omarchy), \"omarchy\", or \"ansi\"",
    },
    ConfigOption {
        section: Some("features"),
        key: "highlight",
        aliases: &[],
        default_toml: "true",
        description: "Live syntax highlighting",
    },
    ConfigOption {
        section: Some("features"),
        key: "suggest",
        aliases: &[],
        default_toml: "true",
        description: "Inline ghost autosuggestions",
    },
    ConfigOption {
        section: Some("features"),
        key: "predict_next",
        aliases: &[],
        default_toml: "true",
        description: "History-based next-command prediction on empty prompts",
    },
    ConfigOption {
        section: Some("features"),
        key: "fuzzy_suggest",
        aliases: &[],
        default_toml: "true",
        description: "Inline fuzzy command replacements",
    },
    ConfigOption {
        section: Some("features"),
        key: "frecency",
        aliases: &[],
        default_toml: "true",
        description: "Directory-scoped frecency ranking",
    },
    ConfigOption {
        section: Some("features"),
        key: "tab_picker",
        aliases: &["fzf_tab"],
        default_toml: "true",
        description: "Native inline fuzzy picker for multi-candidate Tab completion",
    },
    ConfigOption {
        section: Some("features"),
        key: "subcommand_tree",
        aliases: &[],
        default_toml: "true",
        description: "Shift+Tab subcommand-tree picker and cached subcommand hints",
    },
    ConfigOption {
        section: Some("features"),
        key: "auto_probe",
        aliases: &[],
        default_toml: "false",
        description: "Background --help probing of typed $PATH commands (opt-in)",
    },
    ConfigOption {
        section: Some("features"),
        key: "history_search",
        aliases: &[],
        default_toml: "true",
        description: "Prefix-filtered Up/Down history navigation",
    },
    ConfigOption {
        section: Some("features"),
        key: "history_picker",
        aliases: &[],
        default_toml: "true",
        description: "Native Ctrl+R fuzzy history/catalog picker",
    },
    ConfigOption {
        section: Some("features"),
        key: "sudo_toggle",
        aliases: &[],
        default_toml: "true",
        description: "Alt+S toggle leading sudo",
    },
    ConfigOption {
        section: Some("features"),
        key: "alias_remind",
        aliases: &[],
        default_toml: "true",
        description: "Print alias tip when a command matches an existing alias",
    },
    ConfigOption {
        section: Some("features"),
        key: "typo_fix",
        aliases: &[],
        default_toml: "true",
        description: "Offline command/subcommand typo suggestions (inline preview, post-failure hint, Alt+X)",
    },
    ConfigOption {
        section: Some("features"),
        key: "smart_enter",
        aliases: &[],
        default_toml: "false",
        description: "Enter adds a new line while the command is unfinished (Ctrl+J always runs it)",
    },
    ConfigOption {
        section: Some("keybindings"),
        key: KeyAction::AcceptSuggestion.toml_key(),
        aliases: &[],
        default_toml: KeyAction::AcceptSuggestion.default_toml(),
        description: KeyAction::AcceptSuggestion.description(),
    },
    ConfigOption {
        section: Some("keybindings"),
        key: KeyAction::AcceptWord.toml_key(),
        aliases: &[],
        default_toml: KeyAction::AcceptWord.default_toml(),
        description: KeyAction::AcceptWord.description(),
    },
    ConfigOption {
        section: Some("keybindings"),
        key: KeyAction::FuzzyNext.toml_key(),
        aliases: &[],
        default_toml: KeyAction::FuzzyNext.default_toml(),
        description: KeyAction::FuzzyNext.description(),
    },
    ConfigOption {
        section: Some("keybindings"),
        key: KeyAction::FuzzyPrev.toml_key(),
        aliases: &[],
        default_toml: KeyAction::FuzzyPrev.default_toml(),
        description: KeyAction::FuzzyPrev.description(),
    },
    ConfigOption {
        section: Some("keybindings"),
        key: KeyAction::HistoryUp.toml_key(),
        aliases: &[],
        default_toml: KeyAction::HistoryUp.default_toml(),
        description: KeyAction::HistoryUp.description(),
    },
    ConfigOption {
        section: Some("keybindings"),
        key: KeyAction::HistoryDown.toml_key(),
        aliases: &[],
        default_toml: KeyAction::HistoryDown.default_toml(),
        description: KeyAction::HistoryDown.description(),
    },
    ConfigOption {
        section: Some("keybindings"),
        key: KeyAction::HistoryPicker.toml_key(),
        aliases: &[],
        default_toml: KeyAction::HistoryPicker.default_toml(),
        description: KeyAction::HistoryPicker.description(),
    },
    ConfigOption {
        section: Some("keybindings"),
        key: KeyAction::SubcommandTree.toml_key(),
        aliases: &[],
        default_toml: KeyAction::SubcommandTree.default_toml(),
        description: KeyAction::SubcommandTree.description(),
    },
    ConfigOption {
        section: Some("keybindings"),
        key: KeyAction::ToggleSudo.toml_key(),
        aliases: &[],
        default_toml: KeyAction::ToggleSudo.default_toml(),
        description: KeyAction::ToggleSudo.description(),
    },
    ConfigOption {
        section: Some("keybindings"),
        key: KeyAction::ExpandLine.toml_key(),
        aliases: &[],
        default_toml: KeyAction::ExpandLine.default_toml(),
        description: KeyAction::ExpandLine.description(),
    },
    ConfigOption {
        section: Some("keybindings"),
        key: KeyAction::TypoFix.toml_key(),
        aliases: &[],
        default_toml: KeyAction::TypoFix.default_toml(),
        description: KeyAction::TypoFix.description(),
    },
    ConfigOption {
        section: Some("keybindings"),
        key: KeyAction::InsertNewline.toml_key(),
        aliases: &[],
        default_toml: KeyAction::InsertNewline.default_toml(),
        description: KeyAction::InsertNewline.description(),
    },
    ConfigOption {
        section: Some("keybindings"),
        key: KeyAction::LineStart.toml_key(),
        aliases: &[],
        default_toml: KeyAction::LineStart.default_toml(),
        description: KeyAction::LineStart.description(),
    },
    ConfigOption {
        section: Some("keybindings"),
        key: KeyAction::LineEnd.toml_key(),
        aliases: &[],
        default_toml: KeyAction::LineEnd.default_toml(),
        description: KeyAction::LineEnd.description(),
    },
    ConfigOption {
        section: Some("keybindings"),
        key: KeyAction::Indent.toml_key(),
        aliases: &[],
        default_toml: KeyAction::Indent.default_toml(),
        description: KeyAction::Indent.description(),
    },
    ConfigOption {
        section: Some("keybindings"),
        key: KeyAction::RunNow.toml_key(),
        aliases: &[],
        default_toml: KeyAction::RunNow.default_toml(),
        description: KeyAction::RunNow.description(),
    },
    ConfigOption {
        section: Some("history"),
        key: "enabled",
        aliases: &[],
        default_toml: "true",
        description: "Enable structured history store (lumos.db)",
    },
    ConfigOption {
        section: Some("history"),
        key: "max_entries",
        aliases: &[],
        default_toml: "100000",
        description: "Maximum execution events retained in lumos.db",
    },
    ConfigOption {
        section: Some("history"),
        key: "scrub_secrets",
        aliases: &[],
        default_toml: "true",
        description: "Skip storing commands containing secrets or tokens",
    },
    ConfigOption {
        section: Some("history"),
        key: "drop_not_found",
        aliases: &[],
        default_toml: "true",
        description: "Automatically remove exit-127 typos from history and stats",
    },
    ConfigOption {
        section: Some("history"),
        key: "expand_historical",
        aliases: &[],
        default_toml: "true",
        description: "Expand aliases in imported/historical entries",
    },
    ConfigOption {
        section: Some("history"),
        key: "dedup_bash_histfile",
        aliases: &[],
        default_toml: "false",
        description: "Automatically deduplicate ~/.bash_history on startup (opt-in)",
    },
    ConfigOption {
        section: Some("history"),
        key: "prefer_session",
        aliases: &[],
        default_toml: "true",
        description: "Prefer current-session history before shared history on Up-arrow",
    },
    ConfigOption {
        section: Some("history"),
        key: "ignore",
        aliases: &[],
        default_toml: "[]",
        description: "Extra glob patterns to exclude from history",
    },
    ConfigOption {
        section: Some("suggest"),
        key: "failure_ranking",
        aliases: &[],
        default_toml: "true",
        description: "Penalize commands with high historical non-zero exit rates in suggestions and Ctrl+R, and hide never-successful misspellings of working subcommands from ghost text",
    },
    ConfigOption {
        section: Some("suggest"),
        key: "gate_destructive",
        aliases: &[],
        default_toml: "true",
        description: "Require higher confidence and target prefix for destructive commands",
    },
    ConfigOption {
        section: Some("suggest"),
        key: "destructive_min_chars",
        aliases: &[],
        default_toml: "2",
        description: "Minimum target/operand characters required after a destructive trigger",
    },
    ConfigOption {
        section: Some("suggest"),
        key: "destructive_extra",
        aliases: &[],
        default_toml: "[]",
        description: "Extra commands or \"cmd sub\" prefixes treated as destructive",
    },
    ConfigOption {
        section: Some("suggest"),
        key: "destructive_ignore",
        aliases: &[],
        default_toml: "[]",
        description: "Commands or \"cmd sub\" prefixes exempted from destructive gating",
    },
    ConfigOption {
        section: Some("alias_expand"),
        key: "enabled",
        aliases: &[],
        default_toml: "true",
        description: "Expand aliases on Enter / Alt+E",
    },
    ConfigOption {
        section: Some("alias_expand"),
        key: "preview",
        aliases: &[],
        default_toml: "true",
        description: "Show dim inline expansion preview on expandable aliases",
    },
    ConfigOption {
        section: Some("alias_expand"),
        key: "skip_self_wrapping",
        aliases: &[],
        default_toml: "true",
        description: "Skip expanding aliases that wrap the same command name",
    },
    ConfigOption {
        section: Some("alias_expand"),
        key: "ignore",
        aliases: &[],
        default_toml: "[]",
        description: "Alias names to never auto-expand",
    },
    ConfigOption {
        section: Some("dot_expand"),
        key: "enabled",
        aliases: &[],
        default_toml: "true",
        description: "Expand ... / .... into ../.. / ../../..",
    },
];

/// Render a full, commented reference `config.toml` documenting every option and default.
pub fn render_default_config() -> String {
    let mut out = String::from(
        "# Lumos configuration (~/.config/lumos/config.toml)\n\
         # Uncomment any option to override its default. Environment variables (LUMOS_*)\n\
         # always take precedence over file values.\n\n",
    );

    let mut current_section: Option<&str> = None;
    let mut wrote_any_line = false;
    for opt in CONFIG_SCHEMA {
        if opt.section != current_section {
            if wrote_any_line {
                out.push('\n');
            }
            if let Some(sec) = opt.section {
                let _ = writeln!(out, "[{sec}]");
            }
            current_section = opt.section;
        }
        let _ = writeln!(
            out,
            "# {} = {}  # {}",
            opt.key, opt.default_toml, opt.description
        );
        wrote_any_line = true;
    }

    out.push_str(
        "\n# [abbreviations]\n\
         # L = \"| less\"\n\
         # J = \"| jq\"\n\
         \n\
         # [colors]\n\
         # Override individual token styles (hex \"#RRGGBB\", named \"bold cyan\", or SGR \"1;36\").\n\
         # Unset entries inherit from the active theme (Omarchy colors.toml or ANSI defaults).\n\
         # command = \"green\"\n\
         # ghost = \"gray\"\n",
    );
    out
}

/// Return every schema option missing from `raw` (neither active nor commented out in its section).
pub fn find_missing_options(raw: &str) -> Result<Vec<&'static ConfigOption>, ConfigSyncError> {
    let table: toml::Table =
        toml::from_str(raw).map_err(|e| ConfigSyncError(format!("invalid TOML: {e}")))?;
    let scanned = scan_toml_layout(raw);

    let mut missing = Vec::new();
    for opt in CONFIG_SCHEMA {
        if !option_is_present(&table, &scanned.commented_keys, opt) {
            missing.push(opt);
        }
    }
    Ok(missing)
}

/// Format a human-readable diff report for `missing` options.
pub fn format_config_diff(missing: &[&'static ConfigOption]) -> String {
    let mut out = String::new();
    let mut current_section: Option<Option<&str>> = None;
    for opt in missing {
        if current_section != Some(opt.section) {
            if current_section.is_some() {
                out.push('\n');
            }
            match opt.section {
                Some(sec) => {
                    let _ = writeln!(out, "[{sec}]");
                }
                None => {
                    out.push_str("# (top-level)\n");
                }
            }
            current_section = Some(opt.section);
        }
        let _ = writeln!(
            out,
            "  {} = {}  # {}",
            opt.key, opt.default_toml, opt.description
        );
    }
    out
}

/// Insert any missing schema options into `raw` as commented lines, preserving existing content.
pub fn sync_config_toml(raw: &str) -> Result<ConfigSyncResult, ConfigSyncError> {
    let missing = find_missing_options(raw)?;
    if missing.is_empty() {
        return Ok(ConfigSyncResult {
            content: raw.to_string(),
            added: Vec::new(),
        });
    }

    let scanned = scan_toml_layout(raw);
    let mut lines: Vec<String> = raw.lines().map(ToString::to_string).collect();

    let mut by_section: Vec<(Option<&'static str>, Vec<&'static ConfigOption>)> = Vec::new();
    for &opt in &missing {
        if let Some((_, list)) = by_section.iter_mut().find(|(s, _)| *s == opt.section) {
            list.push(opt);
        } else {
            by_section.push((opt.section, vec![opt]));
        }
    }

    // Collect in-place insertions keyed by target line index, then apply from bottom to top
    // so earlier indices remain valid.
    let mut insertions: Vec<(usize, Vec<String>)> = Vec::new();
    let mut prepend_top_level: Vec<String> = Vec::new();
    let mut append_sections: Vec<(Option<&'static str>, Vec<&'static ConfigOption>)> = Vec::new();

    for (section, opts) in by_section {
        match section {
            None => {
                let formatted: Vec<String> = opts.iter().map(|o| format_commented_opt(o)).collect();
                if let Some(&last_idx) = scanned.section_last_nonblank.get(&None) {
                    insertions.push((last_idx + 1, formatted));
                } else {
                    prepend_top_level = formatted;
                }
            }
            Some(sec) => {
                if let Some(&last_idx) = scanned.section_last_nonblank.get(&Some(sec.to_string())) {
                    let formatted: Vec<String> =
                        opts.iter().map(|o| format_commented_opt(o)).collect();
                    insertions.push((last_idx + 1, formatted));
                } else {
                    append_sections.push((Some(sec), opts));
                }
            }
        }
    }

    insertions.sort_by_key(|a| std::cmp::Reverse(a.0));
    for (idx, new_lines) in insertions {
        let pos = idx.min(lines.len());
        lines.splice(pos..pos, new_lines);
    }

    if !prepend_top_level.is_empty() {
        if !lines.is_empty() && !lines[0].trim().is_empty() {
            prepend_top_level.push(String::new());
        }
        lines.splice(0..0, prepend_top_level);
    }

    for (sec_opt, opts) in append_sections {
        if let Some(sec) = sec_opt {
            if !lines.is_empty() && !lines.last().is_some_and(|l| l.trim().is_empty()) {
                lines.push(String::new());
            }
            lines.push(format!("[{sec}]"));
            for opt in opts {
                lines.push(format_commented_opt(opt));
            }
        }
    }

    let mut content = lines.join("\n");
    if !content.is_empty() {
        content.push('\n');
    }

    Ok(ConfigSyncResult {
        content,
        added: missing,
    })
}

fn format_commented_opt(opt: &ConfigOption) -> String {
    format!(
        "# {} = {}  # {}",
        opt.key, opt.default_toml, opt.description
    )
}

fn option_is_present(
    table: &toml::Table,
    commented: &HashSet<(Option<String>, String)>,
    opt: &ConfigOption,
) -> bool {
    let names = std::iter::once(opt.key).chain(opt.aliases.iter().copied());
    for name in names {
        let active = match opt.section {
            None => table.contains_key(name),
            Some(sec) => table
                .get(sec)
                .and_then(toml::Value::as_table)
                .is_some_and(|sub| sub.contains_key(name)),
        };
        if active {
            return true;
        }
        let sec_key = opt.section.map(ToString::to_string);
        if commented.contains(&(sec_key, name.to_string())) {
            return true;
        }
    }
    false
}

struct ScannedLayout {
    commented_keys: HashSet<(Option<String>, String)>,
    /// Last non-blank line index belonging to each section (`None` for top-level).
    section_last_nonblank: HashMap<Option<String>, usize>,
}

fn scan_toml_layout(raw: &str) -> ScannedLayout {
    let mut commented_keys = HashSet::new();
    let mut section_last_nonblank = HashMap::new();
    let mut current_section: Option<String> = None;
    let mut in_multiline: Option<&'static str> = None;

    for (idx, line) in raw.lines().enumerate() {
        if let Some(delim) = in_multiline {
            if line.contains(delim) {
                in_multiline = None;
            }
            if !line.trim().is_empty() {
                section_last_nonblank.insert(current_section.clone(), idx);
            }
            continue;
        }

        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }

        if let Some(header) = parse_section_header(trimmed) {
            current_section = Some(header.to_string());
            section_last_nonblank.insert(current_section.clone(), idx);
            continue;
        }

        if let Some(commented_key) = parse_commented_key(trimmed) {
            commented_keys.insert((current_section.clone(), commented_key.to_string()));
        } else {
            in_multiline = detect_unclosed_multiline_delim(trimmed);
        }

        section_last_nonblank.insert(current_section.clone(), idx);
    }

    ScannedLayout {
        commented_keys,
        section_last_nonblank,
    }
}

fn parse_section_header(trimmed: &str) -> Option<&str> {
    if !trimmed.starts_with('[') || trimmed.starts_with("[[") {
        return None;
    }
    let rest = &trimmed[1..];
    let end = rest.find(']')?;
    let after = rest[end + 1..].trim();
    if !after.is_empty() && !after.starts_with('#') {
        return None;
    }
    let name = rest[..end].trim();
    if name.is_empty() { None } else { Some(name) }
}

fn parse_commented_key(trimmed: &str) -> Option<&str> {
    let body = trimmed.strip_prefix('#')?.trim_start();
    let (lhs, _) = body.split_once('=')?;
    let key = lhs.trim_end();
    if !key.is_empty()
        && key
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        Some(key)
    } else {
        None
    }
}

fn detect_unclosed_multiline_delim(line: &str) -> Option<&'static str> {
    for delim in ["\"\"\"", "'''"] {
        let count = line.matches(delim).count();
        if count % 2 == 1 {
            return Some(delim);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;
    use crate::config::{LumosConfig, parse_config};

    #[test]
    fn default_config_renders_all_schema_keys_and_uncommented_matches_defaults() {
        let rendered = render_default_config();
        // Every schema key must appear in the reference template.
        for opt in CONFIG_SCHEMA {
            assert!(
                rendered.contains(&format!("# {} = {}", opt.key, opt.default_toml)),
                "missing {} = {} in default config:\n{rendered}",
                opt.key,
                opt.default_toml
            );
        }
        // Uncommenting all `# key = value` lines from the template must parse to LumosConfig::default().
        let mut uncommented = String::new();
        for line in rendered.lines() {
            if let Some(rest) = line.strip_prefix("# ")
                && let Some((lhs, _)) = rest.split_once(" = ")
                && lhs
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
            {
                uncommented.push_str(rest);
                uncommented.push('\n');
            } else {
                uncommented.push_str(line);
                uncommented.push('\n');
            }
        }
        let parsed: LumosConfig = toml::from_str(&uncommented).expect("valid TOML");
        assert_eq!(parsed, LumosConfig::default());
    }

    #[test]
    fn find_missing_options_detects_active_commented_and_aliased_keys() {
        let raw = r"
[features]
highlight = true
fzf_tab = true
# auto_probe = false
";
        let missing = find_missing_options(raw).expect("valid toml");
        let keys: Vec<(Option<&str>, &str)> = missing.iter().map(|o| (o.section, o.key)).collect();

        assert!(!keys.contains(&(Some("features"), "highlight")));
        assert!(
            !keys.contains(&(Some("features"), "tab_picker")),
            "legacy fzf_tab alias should satisfy tab_picker"
        );
        assert!(
            !keys.contains(&(Some("features"), "auto_probe")),
            "commented-out key in matching section should count as present"
        );
        assert!(keys.contains(&(None, "theme")));
        assert!(keys.contains(&(Some("features"), "suggest")));
        assert!(keys.contains(&(Some("history"), "dedup_bash_histfile")));
    }

    #[test]
    fn find_missing_options_rejects_invalid_toml() {
        let err = find_missing_options("[features\nbroken =").expect_err("invalid toml");
        assert_ne!(err.0, "");
    }

    #[test]
    fn sync_config_toml_inserts_commented_keys_in_place_and_is_idempotent() {
        let raw = "\
[features]
highlight = true
suggest = true
fuzzy_suggest = true
frecency = true
tab_picker = true
subcommand_tree = true
history_search = true
history_picker = true
sudo_toggle = true
alias_remind = true

[alias_expand]
enabled = true
preview = true
skip_self_wrapping = true
ignore = [\"ls\"]

[dot_expand]
enabled = true

[abbreviations]
L = \"| less\"
";

        let first = sync_config_toml(raw).expect("sync succeeds");
        assert!(
            first
                .added
                .iter()
                .any(|o| o.section == Some("features") && o.key == "auto_probe")
        );
        assert!(
            first
                .added
                .iter()
                .any(|o| o.section.is_none() && o.key == "theme")
        );
        assert!(
            first
                .added
                .iter()
                .any(|o| o.section == Some("history") && o.key == "dedup_bash_histfile")
        );
        assert!(first.content.contains("# auto_probe = false"));
        assert!(first.content.contains("[keybindings]\n"));
        assert!(
            first
                .content
                .contains("# accept_suggestion = [\"Right\", \"End\", \"Ctrl+F\"]")
        );
        assert!(first.content.contains("# toggle_sudo = \"Alt+S\""));
        assert!(first.content.contains("[history]\n"));
        assert!(first.content.contains("# dedup_bash_histfile = false"));
        // Existing user values and abbreviations must be preserved untouched.
        assert!(first.content.contains("ignore = [\"ls\"]"));
        assert!(first.content.contains("L = \"| less\""));
        // Parsed config must remain identical to original because newly added keys are commented out.
        assert_eq!(parse_config(&first.content), parse_config(raw));

        // Second sync must be a no-op.
        let second = sync_config_toml(&first.content).expect("second sync");
        assert_eq!(second.added.len(), 0);
        assert_eq!(second.content, first.content);
    }

    #[test]
    fn format_config_diff_groups_missing_options_by_section() {
        let raw = "[features]\nhighlight = true\n";
        let missing = find_missing_options(raw).expect("valid");
        let report = format_config_diff(&missing);
        assert!(report.contains("theme = \"auto\""));
        assert!(report.contains("[features]"));
        assert!(report.contains("auto_probe = false"));
        assert!(report.contains("[history]"));
        assert!(report.contains("dedup_bash_histfile = false"));
    }
}
