//! Enter-time command line expansions (aliases, dot paths, abbreviations) and alias preview.

use std::collections::HashMap;
use std::hash::BuildHasher;
use std::ops::Range;

use crate::config::{AliasExpandConfig, LumosConfig};
use crate::shell::{ArgKind, parse as parse_shell, replace_spans};

/// Result of running Enter-time expansions on a command line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExpandResult {
    pub line: String,
    pub changed: bool,
    pub expanded_alias: bool,
}

fn expandable_alias<'a, S: BuildHasher>(
    word: &str,
    aliases: &'a HashMap<String, String, S>,
    cfg: &AliasExpandConfig,
) -> Option<&'a str> {
    if !cfg.enabled {
        return None;
    }
    if cfg.ignore.iter().any(|ignored| ignored == word) {
        return None;
    }
    let raw = aliases.get(word)?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if cfg.skip_self_wrapping && trimmed.split_whitespace().next() == Some(word) {
        return None;
    }
    Some(trimmed)
}

fn expand_dot_path(word: &str) -> Option<String> {
    let dots = word.bytes().take_while(|&b| b == b'.').count();
    if dots < 3 {
        return None;
    }
    let rest = &word[dots..];
    if !rest.is_empty() && !rest.starts_with('/') {
        return None;
    }
    let ups = dots - 1;
    let mut out = String::with_capacity(ups * 3 + rest.len());
    for idx in 0..ups {
        if idx > 0 {
            out.push('/');
        }
        out.push_str("..");
    }
    out.push_str(rest);
    Some(out)
}

/// Expand aliases (command position), dot paths (`...` -> `../..`), and standalone mid-line
/// abbreviations on `line` according to `config`.
pub fn expand_line<S: BuildHasher>(
    line: &str,
    aliases: &HashMap<String, String, S>,
    config: &LumosConfig,
) -> ExpandResult {
    if line.trim().is_empty() {
        return ExpandResult {
            line: line.to_string(),
            changed: false,
            expanded_alias: false,
        };
    }

    let parsed = parse_shell(line);
    let mut edits: Vec<(Range<usize>, String)> = Vec::new();
    let mut expanded_alias = false;

    for seg in &parsed.segments {
        if let Some(cmd) = &seg.command
            && !seg.bypasses_aliases()
            && let Some(exp) = expandable_alias(&cmd.text, aliases, &config.alias_expand)
        {
            edits.push((cmd.range.clone(), exp.to_string()));
            expanded_alias = true;
        }

        for arg in &seg.args {
            if !matches!(arg.kind, ArgKind::Plain | ArgKind::RedirectTarget) {
                continue;
            }
            let word = &line[arg.range.clone()];
            if word.contains(['\'', '"', '\\']) {
                continue;
            }
            if let Some(exp) = config.abbreviations.get(word) {
                edits.push((arg.range.clone(), exp.clone()));
            } else if config.dot_expand.enabled
                && let Some(exp) = expand_dot_path(word)
            {
                edits.push((arg.range.clone(), exp));
            }
        }
    }

    if edits.is_empty() {
        return ExpandResult {
            line: line.to_string(),
            changed: false,
            expanded_alias: false,
        };
    }

    ExpandResult {
        line: replace_spans(line, edits),
        changed: true,
        expanded_alias,
    }
}

/// Return a display-only dim preview suffix (`" → <expansion>"` or `"→ <expansion>"`) when the
/// line ends on an expandable alias and preview is enabled.
pub fn preview_alias_expand<S: BuildHasher>(
    line: &str,
    aliases: &HashMap<String, String, S>,
    config: &AliasExpandConfig,
) -> Option<String> {
    if !config.enabled || !config.preview || line.trim().is_empty() {
        return None;
    }

    let parsed = parse_shell(line);
    if parsed.comment_range.is_some() || parsed.unclosed_quote {
        return None;
    }
    let seg = parsed.last_segment()?;
    if !seg.args.is_empty() || seg.bypasses_aliases() {
        return None;
    }
    let cmd = seg.command.as_ref()?;
    let exp = expandable_alias(&cmd.text, aliases, config)?;
    let sep = if line.ends_with(char::is_whitespace) {
        "→ "
    } else {
        " → "
    };
    Some(format!("{sep}{exp}"))
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    fn sample_aliases() -> HashMap<String, String> {
        HashMap::from([
            ("k".into(), "kubectl".into()),
            ("kp".into(), "kubectl get pods".into()),
            (
                "frk".into(),
                "flux reconcile kustomization --with-source".into(),
            ),
            ("mkdir".into(), "mkdir -pv".into()),
            ("diff".into(), "diff --color=auto".into()),
            ("assume".into(), "source assume".into()),
            ("la".into(), "ls -lAh".into()),
        ])
    }

    fn sample_config() -> LumosConfig {
        let mut cfg = LumosConfig::default();
        cfg.alias_expand.ignore = vec!["la".into(), "assume".into()];
        cfg.abbreviations = HashMap::from([
            ("L".into(), "| less".into()),
            ("J".into(), "| jq".into()),
            ("G".into(), "| grep".into()),
        ]);
        cfg
    }

    #[test]
    fn expands_command_position_aliases_including_after_operators_and_sudo() {
        let aliases = sample_aliases();
        let cfg = sample_config();

        let res = expand_line("frk my-app", &aliases, &cfg);
        assert_eq!(
            res.line,
            "flux reconcile kustomization --with-source my-app"
        );
        assert!(res.changed);
        assert!(res.expanded_alias);

        let res = expand_line("kp -n kube-system && k get nodes", &aliases, &cfg);
        assert_eq!(
            res.line,
            "kubectl get pods -n kube-system && kubectl get nodes"
        );
        assert!(res.changed);
        assert!(res.expanded_alias);

        let res = expand_line("sudo kp", &aliases, &cfg);
        assert_eq!(res.line, "sudo kubectl get pods");
        assert!(res.changed);
        assert!(res.expanded_alias);

        // Leading env var assignment keeps next word in command position.
        let res = expand_line("KUBECONFIG=foo kp", &aliases, &cfg);
        assert_eq!(res.line, "KUBECONFIG=foo kubectl get pods");
        assert!(res.expanded_alias);
    }

    #[test]
    fn skips_self_wrapping_ignored_escaped_and_argument_position_aliases() {
        let aliases = sample_aliases();
        let cfg = sample_config();

        // Self-wrapping aliases skipped by default.
        let res = expand_line("mkdir foo", &aliases, &cfg);
        assert_eq!(res.line, "mkdir foo");
        assert!(!res.changed);
        assert!(!res.expanded_alias);

        let res = expand_line("diff a b", &aliases, &cfg);
        assert_eq!(res.line, "diff a b");
        assert!(!res.changed);

        // Explicitly ignored aliases skipped.
        let res = expand_line("la /tmp", &aliases, &cfg);
        assert_eq!(res.line, "la /tmp");
        assert!(!res.changed);

        let res = expand_line("assume prod", &aliases, &cfg);
        assert_eq!(res.line, "assume prod");
        assert!(!res.changed);

        // Backslash-escaped alias bypasses expansion.
        let res = expand_line("\\kp -A", &aliases, &cfg);
        assert_eq!(res.line, "\\kp -A");
        assert!(!res.changed);

        // Alias name in argument position is not expanded.
        let res = expand_line("echo kp frk", &aliases, &cfg);
        assert_eq!(res.line, "echo kp frk");
        assert!(!res.changed);
    }

    #[test]
    fn expands_dot_paths_and_leaves_git_ranges_and_quotes_untouched() {
        let aliases = sample_aliases();
        let cfg = sample_config();

        assert_eq!(expand_line("cd ...", &aliases, &cfg).line, "cd ../..");
        assert_eq!(expand_line("cd ....", &aliases, &cfg).line, "cd ../../..");
        assert_eq!(
            expand_line("cp .../foo/bar .", &aliases, &cfg).line,
            "cp ../../foo/bar ."
        );
        assert_eq!(expand_line("ls ..../", &aliases, &cfg).line, "ls ../../../");
        // Two dots unchanged.
        assert!(!expand_line("cd ..", &aliases, &cfg).changed);
        // Git range or non-slash suffix after dots unchanged.
        assert!(!expand_line("git log main...HEAD", &aliases, &cfg).changed);
        assert!(!expand_line("git log ...HEAD", &aliases, &cfg).changed);
        // Quoted dots unchanged.
        assert!(!expand_line("echo '...'", &aliases, &cfg).changed);
        assert!(!expand_line("echo \"....\"", &aliases, &cfg).changed);
        // Command-position dots must not expand when alias_expand is disabled (preserves `alias ...='cd ../..'`).
        let mut no_alias = cfg.clone();
        no_alias.alias_expand.enabled = false;
        assert!(!expand_line("...", &aliases, &no_alias).changed);
        assert!(!expand_line("....", &aliases, &no_alias).changed);
    }

    #[test]
    fn expands_mid_line_abbreviations_only_in_argument_position_and_unquoted() {
        let aliases = sample_aliases();
        let cfg = sample_config();

        let res = expand_line("kp -o json J", &aliases, &cfg);
        assert_eq!(res.line, "kubectl get pods -o json | jq");
        assert!(res.changed);
        assert!(res.expanded_alias);

        let res = expand_line("cat log.txt G error L", &aliases, &cfg);
        assert_eq!(res.line, "cat log.txt | grep error | less");
        assert!(res.changed);
        assert!(!res.expanded_alias);

        // Command position L is not expanded.
        assert!(!expand_line("L", &aliases, &cfg).changed);
        // Quoted L is not expanded.
        assert!(!expand_line("echo 'L' \"J\"", &aliases, &cfg).changed);
    }

    #[test]
    fn respects_disabled_flags_in_config() {
        let aliases = sample_aliases();
        let mut cfg = sample_config();
        cfg.alias_expand.enabled = false;
        cfg.dot_expand.enabled = false;
        cfg.abbreviations.clear();

        let res = expand_line("frk ... L", &aliases, &cfg);
        assert_eq!(res.line, "frk ... L");
        assert!(!res.changed);
    }

    #[test]
    fn preview_alias_expand_shows_dim_hint_for_expandable_alias_only() {
        let aliases = sample_aliases();
        let cfg = sample_config().alias_expand;

        assert_eq!(
            preview_alias_expand("frk", &aliases, &cfg),
            Some(" → flux reconcile kustomization --with-source".to_string())
        );
        assert_eq!(
            preview_alias_expand("frk ", &aliases, &cfg),
            Some("→ flux reconcile kustomization --with-source".to_string())
        );
        assert_eq!(
            preview_alias_expand("sudo kp", &aliases, &cfg),
            Some(" → kubectl get pods".to_string())
        );
        // Once arguments are typed, don't show the alias preview.
        assert_eq!(preview_alias_expand("frk my-app", &aliases, &cfg), None);
        // Self-wrapping and ignored aliases never preview.
        assert_eq!(preview_alias_expand("mkdir", &aliases, &cfg), None);
        assert_eq!(preview_alias_expand("la", &aliases, &cfg), None);
        // Disabled preview returns None.
        let mut disabled = cfg.clone();
        disabled.preview = false;
        assert_eq!(preview_alias_expand("frk", &aliases, &disabled), None);
    }

    #[test]
    fn expands_every_pasted_line_but_never_heredoc_bodies() {
        let aliases = sample_aliases();
        let cfg = sample_config();

        let res = expand_line("k get pods\nk logs web", &aliases, &cfg);
        assert_eq!(res.line, "kubectl get pods\nkubectl logs web");

        let heredoc = "cat <<EOF\nk ... G\nEOF\nk get nodes";
        let res = expand_line(heredoc, &aliases, &cfg);
        assert_eq!(res.line, "cat <<EOF\nk ... G\nEOF\nkubectl get nodes");
    }
}
