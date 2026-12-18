//! Multi-tier inline ghost autosuggestions (frecency history, commands, subcommands, paths),
//! inline fuzzy replacements, and prefix-filtered Up/Down history navigation.

mod fuzzy_suggest;
mod predict;
mod prefix_search;
mod tiers;

use std::collections::{HashMap, HashSet};
use std::path::Path;

use crate::config::SuggestConfig;
use crate::stats::{OutcomeStats, StatEntry, StatsStore, adjusted_frecency};
use crate::tree::TreeIndex;

pub use fuzzy_suggest::{FuzzySuggestContext, suggest_fuzzy};
pub use predict::{PredictContext, TransitionSample, TransitionSamples, predict_next_command};
pub use prefix_search::PrefixSearch;
use tiers::{
    CursorRole, active_segment, classify_position, match_command, match_history_frecency,
    match_nested_subcommand, match_path, match_subcommand, resolve_alias_cmd,
};

/// In-memory per-scope command usage stats for ranking ghost-text candidates by
/// current git repository, then current directory, then global history.
#[derive(Debug, Default, Clone, Copy)]
pub struct SuggestScopeStats<'a> {
    pub git_repo: Option<&'a HashMap<String, StatEntry>>,
    pub directory: Option<&'a HashMap<String, StatEntry>>,
    pub git_repo_outcomes: Option<&'a HashMap<String, OutcomeStats>>,
    pub directory_outcomes: Option<&'a HashMap<String, OutcomeStats>>,
}

/// Inputs needed to compute the best inline ghost suggestion for the current buffer.
pub struct SuggestContext<'a> {
    pub line: &'a str,
    pub cursor_byte: usize,
    pub history: &'a [&'a str],
    pub stats: Option<&'a StatsStore>,
    pub outcomes: Option<&'a HashMap<String, OutcomeStats>>,
    /// Never-succeeded lines with a working one-edit subcommand twin; skipped by history tiers.
    pub typo_shadowed: Option<&'a HashSet<String>>,
    pub trees: Option<&'a TreeIndex>,
    pub now: u64,
    pub commands: &'a HashSet<String>,
    pub aliases: &'a HashMap<String, String>,
    pub cwd: Option<&'a Path>,
    pub home: Option<&'a str>,
    pub scope_stats: Option<SuggestScopeStats<'a>>,
    pub suggest_cfg: Option<&'a SuggestConfig>,
}

pub(super) fn is_majority_failing(outcome: Option<OutcomeStats>) -> bool {
    outcome.is_some_and(|o| o.failures > o.good_runs())
}

pub(super) fn passes_destructive_history_gate(
    candidate: &str,
    typed: &str,
    outcome: Option<OutcomeStats>,
    fallback_count: u64,
    aliases: &HashMap<String, String>,
    cfg: &SuggestConfig,
) -> bool {
    if !cfg.gate_destructive {
        return true;
    }
    let Some(level) = crate::safety::classify_command(candidate, aliases, cfg) else {
        return true;
    };
    if !crate::safety::allows_destructive_prefix(typed, candidate, aliases, cfg) {
        return false;
    }
    let (good_runs, failures) = match outcome {
        Some(out) if out.total > 0 => (out.good_runs(), out.failures),
        _ => (fallback_count, 0),
    };
    let min_good = match level {
        crate::safety::DestructiveLevel::Destroy => 2,
        crate::safety::DestructiveLevel::Mutate => 1,
    };
    good_runs >= min_good && failures <= good_runs
}

/// Byte offset where the text that suggestions complete begins, or `None` when `point` is not at
/// the end of its line. A single-line buffer is completed whole; in a multi-line buffer only the
/// command begun on the cursor's line is, so history matches what is typed on that line.
#[must_use]
pub fn suggestion_start(buf: &str, point: usize) -> Option<usize> {
    if !buf.is_char_boundary(point) || !(point == buf.len() || buf[point..].starts_with('\n')) {
        return None;
    }
    if !buf.contains('\n') {
        return Some(0);
    }
    let before = &buf[..point];
    let line_start = before.rfind('\n').map_or(0, |nl| nl + 1);
    let parsed = crate::shell::parse(before);
    if parsed.unclosed_quote {
        return None;
    }
    let seg = parsed.last_segment().filter(|seg| {
        seg.command.is_some()
            || seg.keyword.is_some()
            || !seg.wrappers.is_empty()
            || !seg.env_assignments.is_empty()
    })?;
    let raw = &before[seg.range.start..];
    let start = seg.range.start + (raw.len() - raw.trim_start().len());
    (start >= line_start && start < point).then_some(start)
}

/// Compute the ghost suffix for `ctx.line` using a 4-tier fallback:
/// 1. Scope- and frecency-ranked history / stats match (git repo -> directory -> global).
/// 2. Installed command / alias / function / builtin name match (ranked by frecency).
/// 3. Subcommand match (learned + local `justfile`/`Makefile` + built-in catalog, ranked by frecency).
/// 4. Local filesystem path match.
pub fn suggest_ghost(ctx: &SuggestContext<'_>) -> Option<String> {
    if ctx.line.is_empty() || ctx.cursor_byte != ctx.line.len() {
        return None;
    }
    let default_cfg = SuggestConfig::default();
    let suggest_cfg = ctx.suggest_cfg.unwrap_or(&default_cfg);
    let effective_outcomes = ctx.outcomes.or_else(|| ctx.stats.map(StatsStore::outcomes));

    if let Some(suffix) = match_history_frecency(
        ctx.line,
        ctx.history,
        ctx.stats,
        effective_outcomes,
        ctx.typo_shadowed
            .or_else(|| ctx.stats.map(StatsStore::typo_shadowed)),
        ctx.aliases,
        ctx.scope_stats,
        ctx.now,
        suggest_cfg,
        ctx.cwd,
        ctx.home,
    ) {
        return Some(suffix);
    }

    let segment = active_segment(ctx.line);
    if segment.is_empty() {
        return None;
    }

    let segment_is_destructive = suggest_cfg.gate_destructive
        && crate::safety::classify_command(segment, ctx.aliases, suggest_cfg).is_some();
    let path_allowed = |prefix: &str| {
        !segment_is_destructive || prefix.chars().count() >= suggest_cfg.destructive_min_chars
    };

    match classify_position(segment) {
        CursorRole::Command(prefix) => {
            if let Some(suffix) =
                match_command(prefix, ctx.commands, ctx.stats, ctx.now, suggest_cfg)
            {
                return Some(suffix);
            }
            if (prefix.contains('/') || prefix.starts_with('.') || prefix.starts_with('~'))
                && path_allowed(prefix)
            {
                return match_path(prefix, false, ctx.cwd, ctx.home);
            }
            None
        }
        CursorRole::Subcommand { cmd, sub_prefix } => {
            if !sub_prefix.starts_with('-') && !sub_prefix.contains('/') {
                let resolved = resolve_alias_cmd(cmd, ctx.aliases);
                if let Some(suffix) = match_subcommand(
                    &resolved,
                    sub_prefix,
                    ctx.trees,
                    ctx.stats,
                    ctx.now,
                    ctx.cwd,
                    suggest_cfg,
                ) {
                    return Some(suffix);
                }
            }
            if !sub_prefix.starts_with('-') && path_allowed(sub_prefix) {
                let dirs_only = cmd == "cd" || cmd == "pushd";
                return match_path(sub_prefix, dirs_only, ctx.cwd, ctx.home);
            }
            None
        }
        CursorRole::NestedSubcommand {
            cmd,
            sub,
            sub2_prefix,
        } => {
            if !sub2_prefix.starts_with('-') && !sub2_prefix.contains('/') {
                let resolved = resolve_alias_cmd(cmd, ctx.aliases);
                if let Some(suffix) = match_nested_subcommand(
                    &resolved,
                    sub,
                    sub2_prefix,
                    ctx.trees,
                    ctx.stats,
                    ctx.now,
                    suggest_cfg,
                ) {
                    return Some(suffix);
                }
            }
            if !sub2_prefix.starts_with('-') && path_allowed(sub2_prefix) {
                let dirs_only = cmd == "cd" || cmd == "pushd";
                return match_path(sub2_prefix, dirs_only, ctx.cwd, ctx.home);
            }
            None
        }
        CursorRole::Argument { cmd, arg_prefix } => {
            if arg_prefix.starts_with('-') || !path_allowed(arg_prefix) {
                return None;
            }
            let dirs_only = cmd == "cd" || cmd == "pushd";
            match_path(arg_prefix, dirs_only, ctx.cwd, ctx.home)
        }
        CursorRole::None => None,
    }
}

/// Find the most recent history ghost suffix for `line` when `cursor_byte == line.len()`.
pub fn ghost_suffix<'a>(line: &str, cursor_byte: usize, history: &'a [&'a str]) -> Option<&'a str> {
    if line.is_empty() || cursor_byte != line.len() {
        return None;
    }
    history
        .iter()
        .rev()
        .find(|entry| entry.len() > line.len() && entry.starts_with(line))
        .map(|entry| &entry[line.len()..])
}

/// Expand a leading alias token followed by whitespace (e.g. `"kp -"` -> `"kubectl get pods -"`),
/// preserving any leading `sudo ` wrapper and exact trailing characters.
pub(super) fn expand_leading_alias_prefix(
    line: &str,
    aliases: &HashMap<String, String>,
) -> Option<String> {
    if aliases.is_empty() {
        return None;
    }
    let bytes = line.as_bytes();
    let mut pos = 0usize;
    while pos < bytes.len() && matches!(bytes[pos], b' ' | b'\t') {
        pos += 1;
    }
    if pos >= bytes.len() {
        return None;
    }

    if let Some(after_sudo) = line[pos..].strip_prefix("sudo")
        && after_sudo.starts_with([' ', '\t'])
    {
        pos += 4;
        while pos < bytes.len() && matches!(bytes[pos], b' ' | b'\t') {
            pos += 1;
        }
    }

    let word_start = pos;
    while pos < bytes.len() && !matches!(bytes[pos], b' ' | b'\t') {
        pos += 1;
    }
    // Require whitespace after the alias token so partial command prefixes aren't mis-expanded.
    if pos >= bytes.len() {
        return None;
    }

    let word = &line[word_start..pos];
    let expansion = aliases.get(word)?.trim();
    if expansion.is_empty() || expansion == word {
        return None;
    }
    let mut out = String::with_capacity(line.len() + expansion.len());
    out.push_str(&line[..word_start]);
    out.push_str(expansion);
    out.push_str(&line[pos..]);
    Some(out)
}

/// Extract the prefix of `ghost` accepted by a single "accept next word" action
/// (`Alt+Right` / `Alt+F` / `Ctrl+Right`): leading whitespace/delimiters plus one word.
pub fn next_suggestion_word(ghost: &str) -> &str {
    if ghost.is_empty() {
        return "";
    }
    let mut chars = ghost.char_indices().peekable();
    while let Some(&(_, ch)) = chars.peek() {
        if ch.is_whitespace() {
            chars.next();
        } else {
            break;
        }
    }
    if chars.peek().is_none() {
        return ghost;
    }
    let mut end = ghost.len();
    while let Some(&(idx, ch)) = chars.peek() {
        if ch.is_whitespace() {
            end = idx;
            break;
        }
        if ch == '/' {
            chars.next();
            end = chars.peek().map_or(ghost.len(), |&(next_idx, _)| next_idx);
            break;
        }
        chars.next();
    }
    &ghost[..end]
}

#[cfg(test)]
mod tests {
    use std::fs;

    use pretty_assertions::assert_eq;
    use tempfile::tempdir;

    use super::*;

    #[test]
    fn suggestions_complete_the_command_typed_on_the_cursor_line_of_a_multiline_buffer() {
        let at_end = |buf: &str| suggestion_start(buf, buf.len());
        let idx = |buf: &str, needle: &str| buf.rfind(needle).expect("needle");

        assert_eq!(at_end("git st"), Some(0));
        assert_eq!(at_end("cd /tmp; git st"), Some(0));
        assert_eq!(suggestion_start("git st", 3), None);

        let buf = "for i in 1 2; do\n  kub";
        assert_eq!(at_end(buf), Some(idx(buf, "kub")));
        let buf = "if true; then\n  cd /tmp && git st";
        assert_eq!(at_end(buf), Some(idx(buf, "git st")));
        let buf = "for x in a; do\n  kub\ndone";
        assert_eq!(
            suggestion_start(buf, idx(buf, "\ndone")),
            Some(idx(buf, "kub"))
        );
        assert_eq!(suggestion_start(buf, idx(buf, "ub\n")), None);

        // The command began on an earlier line, so the text on this line is not a command start.
        assert_eq!(at_end("echo one \\\n  two"), None);
        assert_eq!(at_end("echo 'a\nb"), None);
        assert_eq!(at_end("cat <<EOF\nhel"), None);
        assert_eq!(at_end("for x in a; do\n  "), None);
    }

    fn cmd_set(names: &[&str]) -> HashSet<String> {
        names.iter().map(|s| (*s).to_string()).collect()
    }

    fn ghost_for<'a>(
        line: &'a str,
        history: &'a [&'a str],
        stats: Option<&'a StatsStore>,
        cwd: Option<&'a Path>,
        home: Option<&'a str>,
        scope_stats: Option<SuggestScopeStats<'a>>,
    ) -> Option<String> {
        let commands = HashSet::new();
        let aliases = HashMap::new();
        suggest_ghost(&SuggestContext {
            line,
            cursor_byte: line.len(),
            history,
            stats,
            trees: None,
            outcomes: None,
            typo_shadowed: None,
            suggest_cfg: None,
            now: 1_700_000_000,
            commands: &commands,
            aliases: &aliases,
            cwd,
            home,
            scope_stats,
        })
    }

    #[test]
    fn ghost_picks_most_recent_longer_prefix_match_at_eol() {
        let history = [
            "kubectl get pods -A",
            "git status",
            "kubectl get nodes -o wide",
            "kubectl get",
        ];
        assert_eq!(ghost_suffix("kubectl g", 9, &history), Some("et"));
        assert_eq!(
            ghost_suffix("kubectl get ", 12, &history),
            Some("nodes -o wide")
        );
    }

    #[test]
    fn ghost_suppressed_when_empty_or_cursor_mid_line() {
        let history = ["git status --short"];
        assert_eq!(ghost_suffix("", 0, &history), None);
        assert_eq!(ghost_suffix("git", 2, &history), None);
        assert_eq!(ghost_suffix("git status --short", 18, &history), None);
    }

    #[test]
    fn suggest_ghost_falls_back_to_installed_commands_and_ranks_by_frecency() {
        let now = 1_700_000_000;
        let commands = cmd_set(&["kubectl", "kubectx", "kubens", "kubectl-convert"]);
        let aliases = HashMap::new();

        let ctx = SuggestContext {
            line: "kube",
            cursor_byte: 4,
            history: &[],
            stats: None,
            trees: None,
            outcomes: None,
            typo_shadowed: None,
            suggest_cfg: None,
            now,
            commands: &commands,
            aliases: &aliases,
            cwd: None,
            home: None,
            scope_stats: None,
        };
        assert_eq!(suggest_ghost(&ctx).as_deref(), Some("ns"));

        let mut stats = StatsStore::new();
        for _ in 0..10 {
            stats.record("kubectl get pods", now - 100);
        }
        let ctx_ranked = SuggestContext {
            line: "kube",
            cursor_byte: 4,
            history: &[],
            stats: Some(&stats),
            trees: None,
            outcomes: None,
            typo_shadowed: None,
            suggest_cfg: None,
            now,
            commands: &commands,
            aliases: &aliases,
            cwd: None,
            home: None,
            scope_stats: None,
        };
        assert_eq!(suggest_ghost(&ctx_ranked).as_deref(), Some("ctl get pods"));

        let ctx_sudo = SuggestContext {
            line: "sudo kube",
            cursor_byte: 9,
            history: &[],
            stats: Some(&stats),
            trees: None,
            outcomes: None,
            typo_shadowed: None,
            suggest_cfg: None,
            now,
            commands: &commands,
            aliases: &aliases,
            cwd: None,
            home: None,
            scope_stats: None,
        };
        assert_eq!(suggest_ghost(&ctx_sudo).as_deref(), Some("ctl"));
    }

    #[test]
    fn suggest_ghost_ranks_history_by_frecency_over_one_off_recent() {
        let now = 1_700_000_000;
        let mut stats = StatsStore::new();
        for i in 0..20 {
            stats.record("git status", now - 3_600 - i);
        }
        stats.record("git stash", now - 10);

        let history = ["git status", "git stash"];
        let commands = HashSet::new();
        let aliases = HashMap::new();

        let ctx = SuggestContext {
            line: "git st",
            cursor_byte: 6,
            history: &history,
            stats: Some(&stats),
            trees: None,
            outcomes: None,
            typo_shadowed: None,
            suggest_cfg: None,
            now,
            commands: &commands,
            aliases: &aliases,
            cwd: None,
            home: None,
            scope_stats: None,
        };
        assert_eq!(suggest_ghost(&ctx).as_deref(), Some("atus"));
    }

    fn record_stale_over_live(stats: &mut StatsStore, stale: &str, live: &str, now: u64) {
        for i in 0..20 {
            stats.record(stale, now - i);
        }
        stats.record(live, now - 86_400);
    }

    #[test]
    fn suggest_ghost_skips_missing_path_for_the_next_history_line() {
        use crate::stats::StatEntry;

        let now = 1_700_000_000;
        let dir = tempdir().expect("tempdir");
        let live = dir.path().join("live.rs");
        fs::write(&live, "").expect("live.rs");
        let gone_line = format!("vim {}", dir.path().join("gone.rs").to_str().expect("utf8"));
        let live_line = format!("vim {}", live.to_str().expect("utf8"));
        let mut stats = StatsStore::new();
        record_stale_over_live(&mut stats, &gone_line, &live_line, now);
        let history = [gone_line.as_str(), live_line.as_str()];
        let directory = HashMap::from([(
            gone_line.clone(),
            StatEntry {
                count: 40,
                last_seen: now,
            },
        )]);
        assert_eq!(
            ghost_for(
                "vim ",
                &history,
                Some(&stats),
                Some(dir.path()),
                None,
                Some(SuggestScopeStats {
                    git_repo: None,
                    directory: Some(&directory),
                    git_repo_outcomes: None,
                    directory_outcomes: None,
                }),
            )
            .as_deref(),
            Some(live.to_str().expect("utf8"))
        );

        let mut rel_stats = StatsStore::new();
        record_stale_over_live(&mut rel_stats, "vim ./gone.rs", "vim ./live.rs", now);
        assert_eq!(
            ghost_for(
                "vim ",
                &["vim ./gone.rs", "vim ./live.rs"],
                Some(&rel_stats),
                Some(dir.path()),
                None,
                None,
            )
            .as_deref(),
            Some("./live.rs")
        );
    }

    #[test]
    fn suggest_ghost_skips_missing_quoted_cd_and_tilde_paths() {
        let now = 1_700_000_000;
        let dir = tempdir().expect("tempdir");
        fs::create_dir(dir.path().join("keep")).expect("keep");
        let live_file = dir.path().join("live file.rs");
        fs::write(&live_file, "").expect("live file");
        let home = dir.path().join("home");
        fs::create_dir(&home).expect("home");
        fs::write(home.join("live.txt"), "").expect("~/live.txt");

        let quoted_gone = format!(
            "vim '{}'",
            dir.path().join("gone file.rs").to_str().expect("utf8")
        );
        let quoted_live = format!("vim '{}'", live_file.to_str().expect("utf8"));
        let quoted_suffix = quoted_live["vim ".len()..].to_string();
        let mut quoted_stats = StatsStore::new();
        record_stale_over_live(&mut quoted_stats, &quoted_gone, &quoted_live, now);
        let quoted_history = [quoted_gone.as_str(), quoted_live.as_str()];
        assert_eq!(
            ghost_for(
                "vim ",
                &quoted_history,
                Some(&quoted_stats),
                Some(dir.path()),
                None,
                None,
            )
            .as_deref(),
            Some(quoted_suffix.as_str())
        );

        let mut cd_stats = StatsStore::new();
        record_stale_over_live(&mut cd_stats, "cd old", "cd keep", now);
        record_stale_over_live(&mut cd_stats, "pushd old", "pushd keep", now);
        assert_eq!(
            ghost_for(
                "cd ",
                &["cd old", "cd keep"],
                Some(&cd_stats),
                Some(dir.path()),
                None,
                None,
            )
            .as_deref(),
            Some("keep")
        );
        assert_eq!(
            ghost_for(
                "pushd ",
                &["pushd old", "pushd keep"],
                Some(&cd_stats),
                Some(dir.path()),
                None,
                None,
            )
            .as_deref(),
            Some("keep")
        );

        let home_s = home.to_str().expect("utf8");
        let mut tilde_stats = StatsStore::new();
        record_stale_over_live(&mut tilde_stats, "vim ~/gone.txt", "vim ~/live.txt", now);
        assert_eq!(
            ghost_for(
                "vim ",
                &["vim ~/gone.txt", "vim ~/live.txt"],
                Some(&tilde_stats),
                None,
                Some(home_s),
                None,
            )
            .as_deref(),
            Some("~/live.txt")
        );

        let mkdir_line = format!(
            "mkdir {}",
            dir.path().join("brand-new").to_str().expect("utf8")
        );
        assert_eq!(
            ghost_for(
                "mkdir ",
                &[mkdir_line.as_str()],
                None,
                Some(dir.path()),
                None,
                None
            ),
            None
        );
    }

    #[test]
    fn suggest_ghost_keeps_history_that_does_not_name_a_checked_path() {
        let dir = tempdir().expect("tempdir");
        let redir = format!(
            "echo hi > {}",
            dir.path().join("brand-new.txt").to_str().expect("utf8")
        );
        assert_eq!(
            ghost_for("ls ", &["ls *.log"], None, Some(dir.path()), None, None).as_deref(),
            Some("*.log")
        );
        assert_eq!(
            ghost_for(
                "curl ",
                &["curl https://example.com/missing-page"],
                None,
                Some(dir.path()),
                None,
                None,
            )
            .as_deref(),
            Some("https://example.com/missing-page")
        );
        assert_eq!(
            ghost_for(
                "echo ",
                &[redir.as_str()],
                None,
                Some(dir.path()),
                None,
                None
            )
            .as_deref(),
            Some(redir.strip_prefix("echo ").expect("prefix"))
        );
        assert_eq!(
            ghost_for(
                "vim ",
                &["vim /mnt/c/Users/gone.txt"],
                None,
                Some(dir.path()),
                None,
                None,
            )
            .as_deref(),
            Some("/mnt/c/Users/gone.txt")
        );
        assert_eq!(
            ghost_for(
                "vim ",
                &["vim ~other/missing.txt"],
                None,
                Some(dir.path()),
                Some(dir.path().to_str().expect("utf8")),
                None,
            )
            .as_deref(),
            Some("~other/missing.txt")
        );
        assert_eq!(
            ghost_for("cd ", &["cd -"], None, Some(dir.path()), None, None).as_deref(),
            Some("-")
        );
        assert_eq!(
            ghost_for("pushd ", &["pushd +1"], None, Some(dir.path()), None, None).as_deref(),
            Some("+1")
        );
    }

    #[test]
    fn suggest_ghost_completes_subcommands_including_aliases_and_frecency() {
        let now = 1_700_000_000;
        let commands = cmd_set(&["kubectl", "k"]);
        let mut aliases = HashMap::new();
        aliases.insert("k".to_string(), "kubectl".to_string());
        let trees = TreeIndex::from_command_paths([
            "kubectl get",
            "kubectl get pods",
            "kubectl describe",
            "kubectl delete",
            "flux resume kustomization",
        ]);

        let ctx = SuggestContext {
            line: "kubectl g",
            cursor_byte: 9,
            history: &[],
            stats: None,
            trees: Some(&trees),
            outcomes: None,
            typo_shadowed: None,
            suggest_cfg: None,
            now,
            commands: &commands,
            aliases: &aliases,
            cwd: None,
            home: None,
            scope_stats: None,
        };
        assert_eq!(suggest_ghost(&ctx).as_deref(), Some("et"));

        let ctx_alias = SuggestContext {
            line: "k d",
            cursor_byte: 3,
            history: &[],
            stats: None,
            trees: Some(&trees),
            outcomes: None,
            typo_shadowed: None,
            suggest_cfg: None,
            now,
            commands: &commands,
            aliases: &aliases,
            cwd: None,
            home: None,
            scope_stats: None,
        };
        assert_eq!(suggest_ghost(&ctx_alias).as_deref(), Some("escribe"));

        let mut stats = StatsStore::new();
        for _ in 0..5 {
            stats.record("kubectl describe pod foo", now - 60);
        }
        let ctx_freq = SuggestContext {
            line: "k d",
            cursor_byte: 3,
            history: &[],
            stats: Some(&stats),
            trees: Some(&trees),
            outcomes: None,
            typo_shadowed: None,
            suggest_cfg: None,
            now,
            commands: &commands,
            aliases: &aliases,
            cwd: None,
            home: None,
            scope_stats: None,
        };
        assert_eq!(suggest_ghost(&ctx_freq).as_deref(), Some("escribe pod foo"));

        let ctx_flux = SuggestContext {
            line: "flux resume kus",
            cursor_byte: 15,
            history: &[],
            stats: None,
            trees: Some(&trees),
            outcomes: None,
            typo_shadowed: None,
            suggest_cfg: None,
            now,
            commands: &commands,
            aliases: &aliases,
            cwd: None,
            home: None,
            scope_stats: None,
        };
        assert_eq!(suggest_ghost(&ctx_flux).as_deref(), Some("tomization"));

        let ctx_k_pods = SuggestContext {
            line: "k get po",
            cursor_byte: 8,
            history: &[],
            stats: None,
            trees: Some(&trees),
            outcomes: None,
            typo_shadowed: None,
            suggest_cfg: None,
            now,
            commands: &commands,
            aliases: &aliases,
            cwd: None,
            home: None,
            scope_stats: None,
        };
        assert_eq!(suggest_ghost(&ctx_k_pods).as_deref(), Some("ds"));
    }

    #[test]
    fn suggest_ghost_discovers_local_justfile_recipes_and_paths() {
        let dir = tempdir().expect("tempdir");
        fs::write(dir.path().join("justfile"), "deploy:\n    echo ok\n").expect("write");
        fs::create_dir(dir.path().join("manifests")).expect("mkdir");
        fs::write(dir.path().join("main.rs"), "").expect("write");

        let now = 1_700_000_000;
        let commands = cmd_set(&["just", "cd", "cat"]);
        let aliases = HashMap::new();

        let ctx_just = SuggestContext {
            line: "just dep",
            cursor_byte: 8,
            history: &[],
            stats: None,
            trees: None,
            outcomes: None,
            typo_shadowed: None,
            suggest_cfg: None,
            now,
            commands: &commands,
            aliases: &aliases,
            cwd: Some(dir.path()),
            home: None,
            scope_stats: None,
        };
        assert_eq!(suggest_ghost(&ctx_just).as_deref(), Some("loy"));

        let ctx_cd = SuggestContext {
            line: "cd ma",
            cursor_byte: 5,
            history: &[],
            stats: None,
            trees: None,
            outcomes: None,
            typo_shadowed: None,
            suggest_cfg: None,
            now,
            commands: &commands,
            aliases: &aliases,
            cwd: Some(dir.path()),
            home: None,
            scope_stats: None,
        };
        assert_eq!(suggest_ghost(&ctx_cd).as_deref(), Some("nifests/"));

        let ctx_cat = SuggestContext {
            line: "cat ma",
            cursor_byte: 6,
            history: &[],
            stats: None,
            trees: None,
            outcomes: None,
            typo_shadowed: None,
            suggest_cfg: None,
            now,
            commands: &commands,
            aliases: &aliases,
            cwd: Some(dir.path()),
            home: None,
            scope_stats: None,
        };
        assert_eq!(suggest_ghost(&ctx_cat).as_deref(), Some("in.rs"));
    }

    #[test]
    fn next_word_consumes_leading_spaces_and_one_token() {
        assert_eq!(
            next_suggestion_word(" --namespace kube-system"),
            " --namespace"
        );
        assert_eq!(next_suggestion_word("status --short"), "status");
        assert_eq!(next_suggestion_word("path/to/file.rs arg2"), "path/");
        assert_eq!(next_suggestion_word("   "), "   ");
    }

    #[test]
    fn alias_aware_ghost_fuzzy_and_prefix_search_match_expanded_history() {
        let aliases = HashMap::from([
            ("kp".to_string(), "kubectl get pods".to_string()),
            ("k".to_string(), "kubectl".to_string()),
        ]);
        let commands = HashSet::from(["kubectl".to_string(), "kp".to_string(), "k".to_string()]);
        let history = &["kubectl get pods -n kube-system", "git status"];

        let ghost = suggest_ghost(&SuggestContext {
            line: "kp -",
            cursor_byte: 4,
            history,
            stats: None,
            trees: None,
            outcomes: None,
            typo_shadowed: None,
            suggest_cfg: None,
            now: 1_000,
            commands: &commands,
            aliases: &aliases,
            cwd: None,
            home: None,
            scope_stats: None,
        });
        assert_eq!(ghost.as_deref(), Some("n kube-system"));

        let mut nav = PrefixSearch::new();
        assert_eq!(
            nav.step_up_with_aliases("kp -n", history, &aliases)
                .as_deref(),
            Some("kubectl get pods -n kube-system")
        );

        let fuzzy = suggest_fuzzy(&FuzzySuggestContext {
            line: "kp kube",
            cursor_byte: 7,
            history,
            stats: None,
            trees: None,
            outcomes: None,
            suggest_cfg: None,
            now: 1_000,
            commands: &commands,
            aliases: &aliases,
            catalog: &[],
            cwd: None,
            first_word_valid: false,
            limit: 5,
        });
        assert_eq!(
            fuzzy.first().map(String::as_str),
            Some("kubectl get pods -n kube-system")
        );
    }

    #[test]
    fn suggest_ghost_quotes_shell_metacharacters_and_newlines_in_filenames() {
        let dir = tempdir().expect("tempdir");
        fs::write(dir.path().join("notes; touch pwned"), "").expect("write semi");
        fs::write(dir.path().join("inv\npwnhelper"), "").expect("write nl");

        let commands = cmd_set(&["cat"]);
        let aliases = HashMap::new();

        let semi_ghost = suggest_ghost(&SuggestContext {
            line: "cat no",
            cursor_byte: 6,
            history: &[],
            stats: None,
            trees: None,
            outcomes: None,
            typo_shadowed: None,
            suggest_cfg: None,
            now: 1_000,
            commands: &commands,
            aliases: &aliases,
            cwd: Some(dir.path()),
            home: None,
            scope_stats: None,
        });
        assert_eq!(semi_ghost.as_deref(), Some(r"tes\;\ touch\ pwned"));

        let nl_ghost = suggest_ghost(&SuggestContext {
            line: "cat in",
            cursor_byte: 6,
            history: &[],
            stats: None,
            trees: None,
            outcomes: None,
            typo_shadowed: None,
            suggest_cfg: None,
            now: 1_000,
            commands: &commands,
            aliases: &aliases,
            cwd: Some(dir.path()),
            home: None,
            scope_stats: None,
        });
        assert_eq!(nl_ghost.as_deref(), Some("v$'\\n'pwnhelper"));
    }

    #[test]
    fn suggest_ghost_prefers_git_repo_then_directory_then_global() {
        use crate::stats::StatEntry;

        let now = 1_700_000_000;
        let mut stats = StatsStore::new();
        for i in 0..20 {
            stats.record("cargo test -p global-app", now - 60 - i);
        }
        stats.record("cargo test -p dir-only", now - 3_600);
        stats.record("cargo test -p repo-app", now - 7_200);

        let history = [
            "cargo test -p repo-app",
            "cargo test -p dir-only",
            "cargo test -p global-app",
        ];
        let commands = HashSet::new();
        let aliases = HashMap::new();

        let git_repo = HashMap::from([(
            "cargo test -p repo-app".to_string(),
            StatEntry {
                count: 1,
                last_seen: now - 7_200,
            },
        )]);
        let directory = HashMap::from([(
            "cargo test -p dir-only".to_string(),
            StatEntry {
                count: 5,
                last_seen: now - 30,
            },
        )]);

        // Git repo outranks both directory and higher-frecency global.
        let ctx_repo = SuggestContext {
            line: "cargo test -p ",
            cursor_byte: 14,
            history: &history,
            stats: Some(&stats),
            trees: None,
            outcomes: None,
            typo_shadowed: None,
            suggest_cfg: None,
            now,
            commands: &commands,
            aliases: &aliases,
            cwd: None,
            home: None,
            scope_stats: Some(SuggestScopeStats {
                git_repo: Some(&git_repo),
                directory: Some(&directory),
                git_repo_outcomes: None,
                directory_outcomes: None,
            }),
        };
        assert_eq!(suggest_ghost(&ctx_repo).as_deref(), Some("repo-app"));

        // Without a matching git repo entry, current directory outranks global.
        let ctx_dir = SuggestContext {
            line: "cargo test -p ",
            cursor_byte: 14,
            history: &history,
            stats: Some(&stats),
            trees: None,
            outcomes: None,
            typo_shadowed: None,
            suggest_cfg: None,
            now,
            commands: &commands,
            aliases: &aliases,
            cwd: None,
            home: None,
            scope_stats: Some(SuggestScopeStats {
                git_repo: None,
                directory: Some(&directory),
                git_repo_outcomes: None,
                directory_outcomes: None,
            }),
        };
        assert_eq!(suggest_ghost(&ctx_dir).as_deref(), Some("dir-only"));

        // When neither git repo nor directory matches the prefix, fall back to global.
        let ctx_global = SuggestContext {
            line: "cargo test -p gl",
            cursor_byte: 16,
            history: &history,
            stats: Some(&stats),
            trees: None,
            outcomes: None,
            typo_shadowed: None,
            suggest_cfg: None,
            now,
            commands: &commands,
            aliases: &aliases,
            cwd: None,
            home: None,
            scope_stats: Some(SuggestScopeStats {
                git_repo: Some(&git_repo),
                directory: Some(&directory),
                git_repo_outcomes: None,
                directory_outcomes: None,
            }),
        };
        assert_eq!(suggest_ghost(&ctx_global).as_deref(), Some("obal-app"));
    }

    #[test]
    fn suggest_ghost_ranks_within_scope_by_frecency_or_recency_and_supports_aliases() {
        use crate::stats::StatEntry;

        let now = 1_700_000_000;
        let stats = StatsStore::new();
        let commands = HashSet::new();
        let aliases = HashMap::from([("kp".to_string(), "kubectl get pods".to_string())]);

        let git_repo = HashMap::from([
            (
                "kubectl get pods -n staging".to_string(),
                StatEntry {
                    count: 10,
                    last_seen: now - 4_000,
                },
            ),
            (
                "kubectl get pods -n dev".to_string(),
                StatEntry {
                    count: 1,
                    last_seen: now - 10,
                },
            ),
        ]);

        // With frecency enabled, frequent staging command beats recent one-off dev command.
        let ctx_frec = SuggestContext {
            line: "kp -n ",
            cursor_byte: 6,
            history: &["kubectl get pods -n prod"],
            stats: Some(&stats),
            trees: None,
            outcomes: None,
            typo_shadowed: None,
            suggest_cfg: None,
            now,
            commands: &commands,
            aliases: &aliases,
            cwd: None,
            home: None,
            scope_stats: Some(SuggestScopeStats {
                git_repo: Some(&git_repo),
                directory: None,
                git_repo_outcomes: None,
                directory_outcomes: None,
            }),
        };
        assert_eq!(suggest_ghost(&ctx_frec).as_deref(), Some("staging"));

        // With frecency disabled (`stats: None`), recency (`last_seen`) wins inside the scope.
        let ctx_recency = SuggestContext {
            line: "kp -n ",
            cursor_byte: 6,
            history: &["kubectl get pods -n prod"],
            stats: None,
            trees: None,
            outcomes: None,
            typo_shadowed: None,
            suggest_cfg: None,
            now,
            commands: &commands,
            aliases: &aliases,
            cwd: None,
            home: None,
            scope_stats: Some(SuggestScopeStats {
                git_repo: Some(&git_repo),
                directory: None,
                git_repo_outcomes: None,
                directory_outcomes: None,
            }),
        };
        assert_eq!(suggest_ghost(&ctx_recency).as_deref(), Some("dev"));
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn suggest_ghost_prefers_working_command_over_recent_repeated_failures() {
        let now = 1_700_000_000;
        let commands = cmd_set(&["cargo"]);
        let aliases = HashMap::new();
        let cfg = SuggestConfig::default();

        let mut stats = StatsStore::new();
        stats.record("cargo test -- --nocapture", now - 300);
        stats.record_outcome("cargo test -- --nocapture", Some(0));
        for i in 0..5 {
            stats.record("cargo test --bad-flag", now - 10 + i);
            stats.record_outcome("cargo test --bad-flag", Some(1));
        }

        // Global frecency mode: working command beats 5 recent failures.
        let ctx_global = SuggestContext {
            line: "cargo test --",
            cursor_byte: "cargo test --".len(),
            history: &["cargo test -- --nocapture", "cargo test --bad-flag"],
            stats: Some(&stats),
            outcomes: Some(stats.outcomes()),
            typo_shadowed: None,
            trees: None,
            now,
            commands: &commands,
            aliases: &aliases,
            cwd: None,
            home: None,
            scope_stats: None,
            suggest_cfg: Some(&cfg),
        };
        assert_eq!(suggest_ghost(&ctx_global).as_deref(), Some(" --nocapture"));

        // Scoped git_repo mode: working command beats 5 recent failures in the same repo.
        let git_repo = HashMap::from([
            (
                "cargo test -- --nocapture".to_string(),
                StatEntry {
                    count: 1,
                    last_seen: now - 300,
                },
            ),
            (
                "cargo test --bad-flag".to_string(),
                StatEntry {
                    count: 5,
                    last_seen: now - 5,
                },
            ),
        ]);
        let git_repo_outcomes = HashMap::from([
            (
                "cargo test -- --nocapture".to_string(),
                OutcomeStats {
                    total: 1,
                    successes: 1,
                    failures: 0,
                },
            ),
            (
                "cargo test --bad-flag".to_string(),
                OutcomeStats {
                    total: 5,
                    successes: 0,
                    failures: 5,
                },
            ),
        ]);
        let ctx_scoped = SuggestContext {
            line: "cargo test --",
            cursor_byte: "cargo test --".len(),
            history: &["cargo test -- --nocapture", "cargo test --bad-flag"],
            stats: Some(&stats),
            outcomes: Some(stats.outcomes()),
            typo_shadowed: None,
            trees: None,
            now,
            commands: &commands,
            aliases: &aliases,
            cwd: None,
            home: None,
            scope_stats: Some(SuggestScopeStats {
                git_repo: Some(&git_repo),
                directory: None,
                git_repo_outcomes: Some(&git_repo_outcomes),
                directory_outcomes: None,
            }),
            suggest_cfg: Some(&cfg),
        };
        assert_eq!(suggest_ghost(&ctx_scoped).as_deref(), Some(" --nocapture"));

        // Recency-only mode (`stats: None`, `LUMOS_FRECENCY=0`): working command still beats
        // majority-failing recent command.
        let ctx_recency = SuggestContext {
            line: "cargo test --",
            cursor_byte: "cargo test --".len(),
            history: &["cargo test -- --nocapture", "cargo test --bad-flag"],
            stats: None,
            outcomes: Some(stats.outcomes()),
            typo_shadowed: None,
            trees: None,
            now,
            commands: &commands,
            aliases: &aliases,
            cwd: None,
            home: None,
            scope_stats: None,
            suggest_cfg: Some(&cfg),
        };
        assert_eq!(suggest_ghost(&ctx_recency).as_deref(), Some(" --nocapture"));
    }

    #[test]
    fn suggest_ghost_skips_repo_scoped_typo_for_working_global_twin() {
        let now = 1_700_000_000;
        let commands = cmd_set(&["tofu"]);
        let aliases = HashMap::new();
        let cfg = SuggestConfig::default();

        let mut stats = StatsStore::new();
        stats.record("tofu apply", now - 90 * 86_400);
        stats.record_outcome("tofu apply", Some(0));
        for i in 0..4 {
            stats.record("tofu appyl", now - 40 + i);
            stats.record_outcome("tofu appyl", Some(1));
        }
        let git_repo = HashMap::from([(
            "tofu appyl".to_string(),
            StatEntry {
                count: 4,
                last_seen: now - 37,
            },
        )]);
        let git_repo_outcomes = HashMap::from([(
            "tofu appyl".to_string(),
            OutcomeStats {
                total: 4,
                successes: 0,
                failures: 4,
            },
        )]);
        let history = ["tofu apply", "tofu appyl"];
        let scopes = SuggestScopeStats {
            git_repo: Some(&git_repo),
            directory: Some(&git_repo),
            git_repo_outcomes: Some(&git_repo_outcomes),
            directory_outcomes: Some(&git_repo_outcomes),
        };

        for (frecency, scoped) in [(true, true), (true, false), (false, true), (false, false)] {
            let ctx = SuggestContext {
                line: "tofu ",
                cursor_byte: "tofu ".len(),
                history: &history,
                stats: frecency.then_some(&stats),
                outcomes: Some(stats.outcomes()),
                typo_shadowed: Some(stats.typo_shadowed()),
                trees: None,
                now,
                commands: &commands,
                aliases: &aliases,
                cwd: None,
                home: None,
                scope_stats: scoped.then_some(scopes),
                suggest_cfg: Some(&cfg),
            };
            assert_eq!(
                suggest_ghost(&ctx).as_deref(),
                Some("apply"),
                "frecency={frecency} scoped={scoped}"
            );
        }
    }

    #[test]
    fn suggest_ghost_keeps_sole_failing_match_and_does_not_penalize_sigint_130() {
        let now = 1_700_000_000;
        let commands = cmd_set(&["cargo", "kubectl"]);
        let aliases = HashMap::new();
        let cfg = SuggestConfig::default();

        // Sole failing match (red TDD loop) is retained.
        let mut stats = StatsStore::new();
        for i in 0..4 {
            stats.record("cargo nextest run new_filter", now - 20 + i);
            stats.record_outcome("cargo nextest run new_filter", Some(1));
        }
        let ctx_tdd = SuggestContext {
            line: "cargo nextest run new_",
            cursor_byte: "cargo nextest run new_".len(),
            history: &["cargo nextest run new_filter"],
            stats: Some(&stats),
            outcomes: Some(stats.outcomes()),
            typo_shadowed: None,
            trees: None,
            now,
            commands: &commands,
            aliases: &aliases,
            cwd: None,
            home: None,
            scope_stats: None,
            suggest_cfg: Some(&cfg),
        };
        assert_eq!(suggest_ghost(&ctx_tdd).as_deref(), Some("filter"));

        // Repeated Ctrl+C (130) exits do NOT penalize interactive followers.
        stats.record("kubectl logs deploy/other", now - 600);
        stats.record_outcome("kubectl logs deploy/other", Some(0));
        for i in 0..5 {
            stats.record("kubectl logs -f deploy/api", now - 30 + i);
            stats.record_outcome("kubectl logs -f deploy/api", Some(130));
        }
        let ctx_sigint = SuggestContext {
            line: "kubectl logs ",
            cursor_byte: "kubectl logs ".len(),
            history: &["kubectl logs deploy/other", "kubectl logs -f deploy/api"],
            stats: Some(&stats),
            outcomes: Some(stats.outcomes()),
            typo_shadowed: None,
            trees: None,
            now,
            commands: &commands,
            aliases: &aliases,
            cwd: None,
            home: None,
            scope_stats: None,
            suggest_cfg: Some(&cfg),
        };
        assert_eq!(suggest_ghost(&ctx_sigint).as_deref(), Some("-f deploy/api"));
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn suggest_ghost_enforces_split_thresholds_and_target_prefix_for_destructive_commands() {
        let now = 1_700_000_000;
        let dir = tempdir().expect("tempdir");
        fs::write(dir.path().join("foo.txt"), "").expect("write foo.txt");
        fs::create_dir_all(dir.path().join("target/debug")).expect("target/debug");

        let commands = cmd_set(&["rm", "cp", "mv", "make", "git", "kubectl"]);
        let aliases = HashMap::from([("k".to_string(), "kubectl".to_string())]);
        let trees =
            TreeIndex::from_command_paths(["kubectl delete", "kubectl describe", "kubectl get"]);
        let cfg = SuggestConfig::default();

        // 1. Destroy (`rm -rf target/debug`): one good run does not unlock the history
        // line. The live `target/` directory can still complete.
        let mut stats_one = StatsStore::new();
        stats_one.record("rm -rf target/debug", now - 10);
        stats_one.record_outcome("rm -rf target/debug", Some(0));
        let ctx_one = SuggestContext {
            line: "rm -rf ta",
            cursor_byte: "rm -rf ta".len(),
            history: &["rm -rf target/debug"],
            stats: Some(&stats_one),
            outcomes: Some(stats_one.outcomes()),
            typo_shadowed: None,
            trees: Some(&trees),
            now,
            commands: &commands,
            aliases: &aliases,
            cwd: Some(dir.path()),
            home: None,
            scope_stats: None,
            suggest_cfg: Some(&cfg),
        };
        assert_eq!(suggest_ghost(&ctx_one).as_deref(), Some("rget/"));

        // After 2 good runs: blocked on short/flag-only prefixes, allowed on `rm -rf ta`.
        let mut stats_two = stats_one.clone();
        stats_two.record("rm -rf target/debug", now - 5);
        stats_two.record_outcome("rm -rf target/debug", Some(0));
        for blocked in ["r", "rm", "rm ", "rm -rf "] {
            let ctx = SuggestContext {
                line: blocked,
                cursor_byte: blocked.len(),
                history: &["rm -rf target/debug"],
                stats: Some(&stats_two),
                outcomes: Some(stats_two.outcomes()),
                typo_shadowed: None,
                trees: Some(&trees),
                now,
                commands: &commands,
                aliases: &aliases,
                cwd: Some(dir.path()),
                home: None,
                scope_stats: None,
                suggest_cfg: Some(&cfg),
            };
            assert_eq!(
                suggest_ghost(&ctx),
                None,
                "expected None for `{blocked}` against rm -rf target/debug"
            );
        }
        let ctx_allowed = SuggestContext {
            line: "rm -rf ta",
            cursor_byte: "rm -rf ta".len(),
            history: &["rm -rf target/debug"],
            stats: Some(&stats_two),
            outcomes: Some(stats_two.outcomes()),
            typo_shadowed: None,
            trees: Some(&trees),
            now,
            commands: &commands,
            aliases: &aliases,
            cwd: Some(dir.path()),
            home: None,
            scope_stats: None,
            suggest_cfg: Some(&cfg),
        };
        assert_eq!(suggest_ghost(&ctx_allowed).as_deref(), Some("rget/debug"));

        // Destroy with failures > good_runs is blocked even with target prefix.
        let mut stats_bad_rm = stats_two.clone();
        for i in 0..3 {
            stats_bad_rm.record("rm -rf target/debug", now - 3 + i);
            stats_bad_rm.record_outcome("rm -rf target/debug", Some(1));
        }
        let ctx_bad_rm = SuggestContext {
            line: "rm -rf ta",
            cursor_byte: "rm -rf ta".len(),
            history: &["rm -rf target/debug"],
            stats: Some(&stats_bad_rm),
            outcomes: Some(stats_bad_rm.outcomes()),
            typo_shadowed: None,
            trees: Some(&trees),
            now,
            commands: &commands,
            aliases: &aliases,
            cwd: Some(dir.path()),
            home: None,
            scope_stats: None,
            suggest_cfg: Some(&cfg),
        };
        assert_eq!(suggest_ghost(&ctx_bad_rm).as_deref(), Some("rget/"));

        // 2. Mutate (`cp .env.example .env`): allowed after 1 good run once target prefix >= 2.
        let mut stats_cp = StatsStore::new();
        stats_cp.record("cp .env.example .env", now - 10);
        stats_cp.record_outcome("cp .env.example .env", Some(0));
        for blocked in ["c", "cp", "cp "] {
            let ctx = SuggestContext {
                line: blocked,
                cursor_byte: blocked.len(),
                history: &["cp .env.example .env"],
                stats: Some(&stats_cp),
                outcomes: Some(stats_cp.outcomes()),
                typo_shadowed: None,
                trees: Some(&trees),
                now,
                commands: &commands,
                aliases: &aliases,
                cwd: Some(dir.path()),
                home: None,
                scope_stats: None,
                suggest_cfg: Some(&cfg),
            };
            assert_eq!(suggest_ghost(&ctx), None, "expected None for `{blocked}`");
        }
        let ctx_cp_ok = SuggestContext {
            line: "cp .e",
            cursor_byte: "cp .e".len(),
            history: &["cp .env.example .env"],
            stats: Some(&stats_cp),
            outcomes: Some(stats_cp.outcomes()),
            typo_shadowed: None,
            trees: Some(&trees),
            now,
            commands: &commands,
            aliases: &aliases,
            cwd: Some(dir.path()),
            home: None,
            scope_stats: None,
            suggest_cfg: Some(&cfg),
        };
        assert_eq!(
            suggest_ghost(&ctx_cp_ok).as_deref(),
            Some("nv.example .env")
        );

        // Mutate fails gate if its only run failed.
        let mut stats_cp_fail = StatsStore::new();
        stats_cp_fail.record("cp .env.example .env", now - 10);
        stats_cp_fail.record_outcome("cp .env.example .env", Some(1));
        let ctx_cp_fail = SuggestContext {
            line: "cp .e",
            cursor_byte: "cp .e".len(),
            history: &["cp .env.example .env"],
            stats: Some(&stats_cp_fail),
            outcomes: Some(stats_cp_fail.outcomes()),
            typo_shadowed: None,
            trees: Some(&trees),
            now,
            commands: &commands,
            aliases: &aliases,
            cwd: Some(dir.path()),
            home: None,
            scope_stats: None,
            suggest_cfg: Some(&cfg),
        };
        assert_eq!(suggest_ghost(&ctx_cp_fail), None);

        // 3. Chains, VCS force-push, kubectl alias subcommand, and Tier 4 local path gating.
        let mut stats_misc = StatsStore::new();
        for _ in 0..3 {
            stats_misc.record("make build && rm -rf dist", now - 20);
            stats_misc.record_outcome("make build && rm -rf dist", Some(0));
            stats_misc.record("git push -f origin main", now - 10);
            stats_misc.record_outcome("git push -f origin main", Some(0));
            stats_misc.record("kubectl delete pod foo", now - 10);
            stats_misc.record_outcome("kubectl delete pod foo", Some(0));
        }
        stats_misc.record("git push -u origin main", now - 100);
        stats_misc.record_outcome("git push -u origin main", Some(0));

        let ctx_chain = SuggestContext {
            line: "make build",
            cursor_byte: "make build".len(),
            history: &["make build && rm -rf dist"],
            stats: Some(&stats_misc),
            outcomes: Some(stats_misc.outcomes()),
            typo_shadowed: None,
            trees: Some(&trees),
            now,
            commands: &commands,
            aliases: &aliases,
            cwd: Some(dir.path()),
            home: None,
            scope_stats: None,
            suggest_cfg: Some(&cfg),
        };
        assert_eq!(suggest_ghost(&ctx_chain), None);

        for prefix in ["git push ", "git push -"] {
            let expected = if prefix.ends_with('-') {
                "u origin main"
            } else {
                "-u origin main"
            };
            let ctx = SuggestContext {
                line: prefix,
                cursor_byte: prefix.len(),
                history: &["git push -u origin main", "git push -f origin main"],
                stats: Some(&stats_misc),
                outcomes: Some(stats_misc.outcomes()),
                typo_shadowed: None,
                trees: Some(&trees),
                now,
                commands: &commands,
                aliases: &aliases,
                cwd: Some(dir.path()),
                home: None,
                scope_stats: None,
                suggest_cfg: Some(&cfg),
            };
            assert_eq!(suggest_ghost(&ctx).as_deref(), Some(expected));
        }

        let ctx_kd = SuggestContext {
            line: "k d",
            cursor_byte: 3,
            history: &["kubectl delete pod foo"],
            stats: Some(&stats_misc),
            outcomes: Some(stats_misc.outcomes()),
            typo_shadowed: None,
            trees: Some(&trees),
            now,
            commands: &commands,
            aliases: &aliases,
            cwd: Some(dir.path()),
            home: None,
            scope_stats: None,
            suggest_cfg: Some(&cfg),
        };
        assert_eq!(suggest_ghost(&ctx_kd).as_deref(), Some("escribe"));

        let ctx_kdel_po = SuggestContext {
            line: "k delete po",
            cursor_byte: "k delete po".len(),
            history: &["kubectl delete pod foo"],
            stats: Some(&stats_misc),
            outcomes: Some(stats_misc.outcomes()),
            typo_shadowed: None,
            trees: Some(&trees),
            now,
            commands: &commands,
            aliases: &aliases,
            cwd: Some(dir.path()),
            home: None,
            scope_stats: None,
            suggest_cfg: Some(&cfg),
        };
        assert_eq!(suggest_ghost(&ctx_kdel_po).as_deref(), Some("d foo"));

        // Tier 4 local path ghost on `rm f` vs `rm fo`.
        let ctx_rm_f = SuggestContext {
            line: "rm f",
            cursor_byte: 4,
            history: &[],
            stats: None,
            outcomes: None,
            typo_shadowed: None,
            trees: None,
            now,
            commands: &commands,
            aliases: &aliases,
            cwd: Some(dir.path()),
            home: None,
            scope_stats: None,
            suggest_cfg: Some(&cfg),
        };
        assert_eq!(suggest_ghost(&ctx_rm_f), None);

        let ctx_rm_fo = SuggestContext {
            line: "rm fo",
            cursor_byte: 5,
            history: &[],
            stats: None,
            outcomes: None,
            typo_shadowed: None,
            trees: None,
            now,
            commands: &commands,
            aliases: &aliases,
            cwd: Some(dir.path()),
            home: None,
            scope_stats: None,
            suggest_cfg: Some(&cfg),
        };
        assert_eq!(suggest_ghost(&ctx_rm_fo).as_deref(), Some("o.txt"));
    }
}
