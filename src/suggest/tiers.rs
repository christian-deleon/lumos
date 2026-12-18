//! Individual ghost-suggestion tiers and cursor-position classification.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::config::SuggestConfig;
use crate::edit::{QuoteContext, quote_filename_for_shell};
use crate::path_cache::is_slow_path_dir;
use crate::safety::{is_destructive_command_word, is_destructive_subcommand_word};
use crate::shell::scan::{is_glob, is_url, unquote_word};
use crate::shell::{ArgKind, parse};
use crate::stats::{OutcomeStats, StatEntry, StatsStore};
use crate::subcommands::dynamic_local_subcommands;
use crate::tree::TreeIndex;

use super::{
    SuggestScopeStats, adjusted_frecency, expand_leading_alias_prefix, is_majority_failing,
    passes_destructive_history_gate,
};

const MAX_DIR_ENTRIES: usize = 500;

#[derive(Debug, PartialEq, Eq)]
pub(super) enum CursorRole<'a> {
    Command(&'a str),
    Subcommand {
        cmd: &'a str,
        sub_prefix: &'a str,
    },
    NestedSubcommand {
        cmd: &'a str,
        sub: &'a str,
        sub2_prefix: &'a str,
    },
    Argument {
        cmd: &'a str,
        arg_prefix: &'a str,
    },
    None,
}

/// Keep a history line unless a path it names is confirmed missing.
///
/// Path-shaped words (absolute, `~`, `./`, `../`, or containing `/`) and bare
/// `cd` / `pushd` operands are checked. Globs, URLs, flags, redirection targets,
/// other users' `~name` paths, and anything under `/mnt` are left alone.
fn history_paths_available(entry: &str, cwd: Option<&Path>, home: Option<&str>) -> bool {
    if !entry_may_name_path(entry) {
        return true;
    }
    let parsed = parse(entry);
    for segment in &parsed.segments {
        let dir_builtin = segment
            .command
            .as_ref()
            .is_some_and(|cmd| cmd.text == "cd" || cmd.text == "pushd");
        for arg in &segment.args {
            if !matches!(arg.kind, ArgKind::Plain | ArgKind::Quoted) {
                continue;
            }
            let word = unquote_word(&entry[arg.range.clone()]);
            if !should_check_path(&word, dir_builtin) {
                continue;
            }
            if path_is_missing(&word, cwd, home) {
                return false;
            }
        }
    }
    true
}

fn entry_may_name_path(entry: &str) -> bool {
    entry.contains(['/', '~']) || entry.contains("cd") || entry.contains("pushd")
}

fn should_check_path(word: &str, dir_builtin: bool) -> bool {
    if word.is_empty() || word.contains(['$', '`']) || is_glob(word) || is_url(word) {
        return false;
    }
    if is_path_shaped(word) {
        return true;
    }
    dir_builtin && !is_dir_stack_operand(word)
}

fn is_path_shaped(word: &str) -> bool {
    word == "."
        || word == ".."
        || word.starts_with('/')
        || word.starts_with('~')
        || word.starts_with("./")
        || word.starts_with("../")
        || word.contains('/')
}

fn is_dir_stack_operand(word: &str) -> bool {
    if word == "-" {
        return true;
    }
    let Some(rest) = word.strip_prefix(['+', '-']) else {
        return false;
    };
    !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit())
}

fn path_is_missing(word: &str, cwd: Option<&Path>, home: Option<&str>) -> bool {
    let Some(path) = resolve_history_path(word, cwd, home) else {
        return false;
    };
    if is_slow_path_dir(&path) {
        return false;
    }
    matches!(
        fs::metadata(&path),
        Err(err) if err.kind() == io::ErrorKind::NotFound
    )
}

fn resolve_history_path(word: &str, cwd: Option<&Path>, home: Option<&str>) -> Option<PathBuf> {
    if word == "~" {
        return home.map(PathBuf::from);
    }
    if let Some(rest) = word.strip_prefix("~/") {
        return Some(Path::new(home?).join(rest));
    }
    if word.starts_with('~') {
        return None;
    }
    let path = Path::new(word);
    if path.is_absolute() {
        return Some(path.to_path_buf());
    }
    Some(cwd?.join(path))
}

fn history_suffix<'a>(
    entry: &'a str,
    line: &str,
    expanded_prefix: Option<&str>,
) -> Option<&'a str> {
    if entry.len() > line.len() && entry.starts_with(line) {
        return Some(&entry[line.len()..]);
    }
    if let Some(exp) = expanded_prefix
        && entry.len() > exp.len()
        && entry.starts_with(exp)
    {
        return Some(&entry[exp.len()..]);
    }
    None
}

#[allow(clippy::too_many_arguments)]
fn match_recency_history(
    line: &str,
    expanded_prefix: Option<&str>,
    history: &[&str],
    outcomes: Option<&HashMap<String, OutcomeStats>>,
    shadowed: Option<&HashSet<String>>,
    aliases: &HashMap<String, String>,
    suggest_cfg: &SuggestConfig,
    cwd: Option<&Path>,
    home: Option<&str>,
) -> Option<String> {
    let mut fallback_failing: Option<&str> = None;
    for &entry in history.iter().rev() {
        let Some(suffix) = history_suffix(entry, line, expanded_prefix) else {
            continue;
        };
        if is_shadowed(entry, shadowed, suggest_cfg) {
            continue;
        }
        if !history_paths_available(entry, cwd, home) {
            continue;
        }
        let outcome = outcomes.and_then(|m| m.get(entry)).copied();
        if !passes_destructive_history_gate(entry, line, outcome, 1, aliases, suggest_cfg) {
            continue;
        }
        if suggest_cfg.failure_ranking && is_majority_failing(outcome) {
            if fallback_failing.is_none() {
                fallback_failing = Some(suffix);
            }
            continue;
        }
        return Some(suffix.to_string());
    }
    fallback_failing.map(str::to_string)
}

#[allow(clippy::too_many_arguments)]
fn match_scoped_tiers(
    line: &str,
    exp: Option<&str>,
    scopes: SuggestScopeStats<'_>,
    outcomes: Option<&HashMap<String, OutcomeStats>>,
    shadowed: Option<&HashSet<String>>,
    aliases: &HashMap<String, String>,
    use_frecency: bool,
    now: u64,
    suggest_cfg: &SuggestConfig,
    cwd: Option<&Path>,
    home: Option<&str>,
) -> Option<String> {
    if let Some(git_repo) = scopes.git_repo
        && let Some(suffix) = match_scoped_history(
            line,
            exp,
            git_repo,
            scopes.directory,
            scopes.git_repo_outcomes,
            outcomes,
            shadowed,
            aliases,
            use_frecency,
            now,
            suggest_cfg,
            cwd,
            home,
        )
    {
        return Some(suffix);
    }
    if let Some(directory) = scopes.directory {
        return match_scoped_history(
            line,
            exp,
            directory,
            None,
            scopes.directory_outcomes,
            outcomes,
            shadowed,
            aliases,
            use_frecency,
            now,
            suggest_cfg,
            cwd,
            home,
        );
    }
    None
}

#[allow(clippy::too_many_arguments)]
pub(super) fn match_history_frecency(
    line: &str,
    history: &[&str],
    stats: Option<&StatsStore>,
    outcomes: Option<&HashMap<String, OutcomeStats>>,
    shadowed: Option<&HashSet<String>>,
    aliases: &HashMap<String, String>,
    scope_stats: Option<SuggestScopeStats<'_>>,
    now: u64,
    suggest_cfg: &SuggestConfig,
    cwd: Option<&Path>,
    home: Option<&str>,
) -> Option<String> {
    let expanded_prefix = expand_leading_alias_prefix(line, aliases);
    let exp = expanded_prefix.as_deref();
    let use_frecency = stats.is_some();

    if let Some(scopes) = scope_stats
        && let Some(suffix) = match_scoped_tiers(
            line,
            exp,
            scopes,
            outcomes,
            shadowed,
            aliases,
            use_frecency,
            now,
            suggest_cfg,
            cwd,
            home,
        )
    {
        return Some(suffix);
    }

    let Some(stats_store) = stats else {
        return match_recency_history(
            line,
            exp,
            history,
            outcomes,
            shadowed,
            aliases,
            suggest_cfg,
            cwd,
            home,
        );
    };

    let mut best: Option<(&str, f64, u64, usize)> = None;
    let mut seen: HashSet<&str> = HashSet::new();

    for (rev_idx, &entry) in history.iter().rev().enumerate() {
        let Some(suffix) = history_suffix(entry, line, exp) else {
            continue;
        };
        if !seen.insert(entry) || is_shadowed(entry, shadowed, suggest_cfg) {
            continue;
        }
        if !history_paths_available(entry, cwd, home) {
            continue;
        }
        let outcome = outcomes.and_then(|m| m.get(entry)).copied();
        let entry_stat = stats_store.line_entry(entry);
        let fallback_count = entry_stat.map_or(1, |s| s.count);
        if !passes_destructive_history_gate(
            entry,
            line,
            outcome,
            fallback_count,
            aliases,
            suggest_cfg,
        ) {
            continue;
        }
        #[allow(clippy::cast_precision_loss)]
        let fallback_score = 1.0 / (rev_idx as f64 + 2.0);
        let (score, last_seen) = entry_stat.map_or((fallback_score, 0), |st| {
            (
                adjusted_frecency(st, outcome, now, suggest_cfg.failure_ranking),
                st.last_seen,
            )
        });
        let rank = (suffix, score, last_seen, usize::MAX - rev_idx);
        if best.is_none_or(|b| is_better_history(rank, b)) {
            best = Some(rank);
        }
    }

    for (entry, stat) in stats_store.iter_lines() {
        let Some(suffix) = history_suffix(entry, line, exp) else {
            continue;
        };
        if !seen.insert(entry) || is_shadowed(entry, shadowed, suggest_cfg) {
            continue;
        }
        if !history_paths_available(entry, cwd, home) {
            continue;
        }
        let outcome = outcomes.and_then(|m| m.get(entry)).copied();
        if !passes_destructive_history_gate(entry, line, outcome, stat.count, aliases, suggest_cfg)
        {
            continue;
        }
        let score = adjusted_frecency(stat, outcome, now, suggest_cfg.failure_ranking);
        let rank = (suffix, score, stat.last_seen, 0);
        if best.is_none_or(|b| is_better_history(rank, b)) {
            best = Some(rank);
        }
    }

    best.map(|(suffix, _, _, _)| suffix.to_string())
}

#[allow(clippy::too_many_arguments)]
fn match_scoped_history(
    line: &str,
    expanded_prefix: Option<&str>,
    scope_map: &HashMap<String, StatEntry>,
    dir_tiebreak: Option<&HashMap<String, StatEntry>>,
    scope_outcomes: Option<&HashMap<String, OutcomeStats>>,
    global_outcomes: Option<&HashMap<String, OutcomeStats>>,
    shadowed: Option<&HashSet<String>>,
    aliases: &HashMap<String, String>,
    use_frecency: bool,
    now: u64,
    suggest_cfg: &SuggestConfig,
    cwd: Option<&Path>,
    home: Option<&str>,
) -> Option<String> {
    // Tuple: (entry, suffix, score, last_seen, count, in_dir_tiebreak, healthy)
    let mut best: Option<(&str, &str, f64, u64, u64, bool, bool)> = None;
    for (entry, &stat) in scope_map {
        let Some(suffix) = history_suffix(entry, line, expanded_prefix) else {
            continue;
        };
        if is_shadowed(entry, shadowed, suggest_cfg) {
            continue;
        }
        if !history_paths_available(entry, cwd, home) {
            continue;
        }
        let outcome = scope_outcomes
            .and_then(|m| m.get(entry))
            .copied()
            .or_else(|| global_outcomes.and_then(|m| m.get(entry)).copied());
        if !passes_destructive_history_gate(entry, line, outcome, stat.count, aliases, suggest_cfg)
        {
            continue;
        }
        let score = if use_frecency {
            adjusted_frecency(stat, outcome, now, suggest_cfg.failure_ranking)
        } else {
            0.0
        };
        let healthy = !suggest_cfg.failure_ranking || !is_majority_failing(outcome);
        let in_dir = dir_tiebreak.is_some_and(|d| d.contains_key(entry));
        let cand = (
            entry.as_str(),
            suffix,
            score,
            stat.last_seen,
            stat.count,
            in_dir,
            healthy,
        );
        let is_better = match best {
            None => true,
            Some(cur) => {
                if use_frecency {
                    match cand.2.total_cmp(&cur.2) {
                        Ordering::Greater => true,
                        Ordering::Less => false,
                        Ordering::Equal => match (cand.3, cand.5).cmp(&(cur.3, cur.5)) {
                            Ordering::Greater => true,
                            Ordering::Less => false,
                            Ordering::Equal => cand.0 < cur.0,
                        },
                    }
                } else {
                    match (cand.6, cand.3, cand.4, cand.5).cmp(&(cur.6, cur.3, cur.4, cur.5)) {
                        Ordering::Greater => true,
                        Ordering::Less => false,
                        Ordering::Equal => cand.0 < cur.0,
                    }
                }
            }
        };
        if is_better {
            best = Some(cand);
        }
    }
    best.map(|(_, suffix, _, _, _, _, _)| suffix.to_string())
}

fn is_shadowed(entry: &str, shadowed: Option<&HashSet<String>>, cfg: &SuggestConfig) -> bool {
    cfg.failure_ranking && shadowed.is_some_and(|s| s.contains(entry))
}

fn is_better_history(a: (&str, f64, u64, usize), b: (&str, f64, u64, usize)) -> bool {
    match a.1.total_cmp(&b.1) {
        Ordering::Greater => true,
        Ordering::Less => false,
        Ordering::Equal => (a.2, a.3) > (b.2, b.3),
    }
}

pub(super) fn match_command(
    prefix: &str,
    commands: &HashSet<String>,
    stats: Option<&StatsStore>,
    now: u64,
    suggest_cfg: &SuggestConfig,
) -> Option<String> {
    if prefix.is_empty() || prefix.contains('/') {
        return None;
    }
    let prefix_chars = prefix.chars().count();

    let mut best: Option<(&str, f64, u64)> = None;
    for cmd in commands {
        if cmd.len() <= prefix.len() || !cmd.starts_with(prefix) {
            continue;
        }
        if suggest_cfg.gate_destructive
            && prefix_chars < 3
            && is_destructive_command_word(cmd, suggest_cfg).is_some()
        {
            continue;
        }
        let (score, last_seen) = stats
            .and_then(|s| s.command_score(cmd, now))
            .unwrap_or((0.0, 0));
        let cand = (cmd.as_str(), score, last_seen);
        let is_better = match best {
            None => true,
            Some(cur) => match cand.1.total_cmp(&cur.1) {
                Ordering::Greater => true,
                Ordering::Less => false,
                Ordering::Equal => match cand.2.cmp(&cur.2) {
                    Ordering::Greater => true,
                    Ordering::Less => false,
                    Ordering::Equal => (cand.0.len(), cand.0) < (cur.0.len(), cur.0),
                },
            },
        };
        if is_better {
            best = Some(cand);
        }
    }

    best.map(|(cmd, _, _)| cmd[prefix.len()..].to_string())
}

fn pick_best_ranked<'a, F>(candidates: &'a [(String, usize)], mut score_fn: F) -> Option<&'a str>
where
    F: FnMut(&str) -> (f64, u64),
{
    let mut best: Option<(&'a str, f64, u64, usize)> = None;
    for (cand, order) in candidates {
        let (score, last_seen) = score_fn(cand);
        let rank = (cand.as_str(), score, last_seen, *order);
        let is_better = match best {
            None => true,
            Some(cur) => match rank.1.total_cmp(&cur.1) {
                Ordering::Greater => true,
                Ordering::Less => false,
                Ordering::Equal => match rank.2.cmp(&cur.2) {
                    Ordering::Greater => true,
                    Ordering::Less => false,
                    Ordering::Equal => (rank.3, rank.0.len(), rank.0) < (cur.3, cur.0.len(), cur.0),
                },
            },
        };
        if is_better {
            best = Some(rank);
        }
    }
    best.map(|(name, _, _, _)| name)
}

pub(super) fn match_subcommand(
    cmd: &str,
    sub_prefix: &str,
    trees: Option<&TreeIndex>,
    stats: Option<&StatsStore>,
    now: u64,
    cwd: Option<&Path>,
    suggest_cfg: &SuggestConfig,
) -> Option<String> {
    if cmd.is_empty() || sub_prefix.is_empty() {
        return None;
    }
    let short_prefix = suggest_cfg.gate_destructive && sub_prefix.chars().count() < 3;
    let is_allowed_sub = |item: &str| {
        !short_prefix || is_destructive_subcommand_word(cmd, item, suggest_cfg).is_none()
    };

    let mut candidates: Vec<(String, usize)> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    if let Some(dir) = cwd {
        for (idx, item) in dynamic_local_subcommands(cmd, dir).into_iter().enumerate() {
            if item.len() > sub_prefix.len()
                && item.starts_with(sub_prefix)
                && is_allowed_sub(&item)
                && seen.insert(item.clone())
            {
                candidates.push((item, idx));
            }
        }
    }

    let base_offset = candidates.len();
    if let Some(index) = trees {
        for (idx, item) in index.subcommands(cmd).iter().enumerate() {
            if item.len() > sub_prefix.len()
                && item.starts_with(sub_prefix)
                && is_allowed_sub(item)
                && seen.insert(item.clone())
            {
                candidates.push((item.clone(), base_offset + idx));
            }
        }
    }

    let learned_offset = candidates.len();
    if let Some(store) = stats {
        for (idx, item) in store.learned_subcommands(cmd).into_iter().enumerate() {
            if item.len() > sub_prefix.len()
                && item.starts_with(sub_prefix)
                && is_allowed_sub(item)
                && seen.insert(item.to_string())
            {
                candidates.push((item.to_string(), learned_offset + idx));
            }
        }
    }

    pick_best_ranked(&candidates, |cand| {
        stats
            .and_then(|s| s.subcommand_score(cmd, cand, now))
            .unwrap_or((0.0, 0))
    })
    .map(|sub| sub[sub_prefix.len()..].to_string())
}

pub(super) fn match_nested_subcommand(
    cmd: &str,
    sub: &str,
    sub2_prefix: &str,
    trees: Option<&TreeIndex>,
    stats: Option<&StatsStore>,
    now: u64,
    suggest_cfg: &SuggestConfig,
) -> Option<String> {
    if cmd.is_empty() || sub.is_empty() || sub2_prefix.is_empty() {
        return None;
    }
    let short_prefix = suggest_cfg.gate_destructive && sub2_prefix.chars().count() < 3;
    let is_allowed_sub2 = |item: &str| {
        !short_prefix || is_destructive_subcommand_word(cmd, item, suggest_cfg).is_none()
    };

    let mut candidates: Vec<(String, usize)> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    if let Some(index) = trees {
        for (idx, item) in index.nested_subcommands(cmd, sub).iter().enumerate() {
            if item.len() > sub2_prefix.len()
                && item.starts_with(sub2_prefix)
                && is_allowed_sub2(item)
                && seen.insert(item.clone())
            {
                candidates.push((item.clone(), idx));
            }
        }
    }

    let learned_offset = candidates.len();
    if let Some(store) = stats {
        for (idx, item) in store
            .learned_nested_subcommands(cmd, sub)
            .into_iter()
            .enumerate()
        {
            if item.len() > sub2_prefix.len()
                && item.starts_with(sub2_prefix)
                && is_allowed_sub2(item)
                && seen.insert(item.to_string())
            {
                candidates.push((item.to_string(), learned_offset + idx));
            }
        }
    }

    pick_best_ranked(&candidates, |cand| {
        stats
            .and_then(|s| s.nested_subcommand_score(cmd, sub, cand, now))
            .unwrap_or((0.0, 0))
    })
    .map(|sub2| sub2[sub2_prefix.len()..].to_string())
}

pub(super) fn match_path(
    raw_prefix: &str,
    dirs_only: bool,
    cwd: Option<&Path>,
    home: Option<&str>,
) -> Option<String> {
    if raw_prefix.is_empty() || raw_prefix.contains(['*', '?', '\'', '"']) {
        return None;
    }

    let (dir_path, file_prefix) = split_path_prefix(raw_prefix, cwd, home)?;
    if is_slow_path_dir(&dir_path) {
        return None;
    }
    let show_hidden = file_prefix.starts_with('.');
    let entries = fs::read_dir(&dir_path).ok()?;

    let mut best: Option<(String, bool)> = None;
    for entry in entries.take(MAX_DIR_ENTRIES).flatten() {
        let Some(name) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        if !show_hidden && name.starts_with('.') {
            continue;
        }
        if name.len() <= file_prefix.len() || !name.starts_with(file_prefix) {
            continue;
        }
        let is_dir = entry.file_type().is_ok_and(|ft| ft.is_dir());
        if dirs_only && !is_dir {
            continue;
        }
        let is_better = match &best {
            None => true,
            Some((cur_name, _)) => {
                (name.len(), name.as_str()) < (cur_name.len(), cur_name.as_str())
            }
        };
        if is_better {
            best = Some((name, is_dir));
        }
    }

    best.map(|(name, is_dir)| {
        let raw_suffix = &name[file_prefix.len()..];
        let mut suffix =
            quote_filename_for_shell(raw_suffix, QuoteContext::Unquoted, raw_prefix.is_empty());
        if is_dir {
            suffix.push('/');
        }
        suffix
    })
}

fn split_path_prefix<'a>(
    raw: &'a str,
    cwd: Option<&Path>,
    home: Option<&str>,
) -> Option<(PathBuf, &'a str)> {
    if let Some(rest) = raw.strip_prefix("~/") {
        let home_dir = PathBuf::from(home?);
        if let Some((dir_part, file_part)) = rest.rsplit_once('/') {
            Some((home_dir.join(dir_part), file_part))
        } else {
            Some((home_dir, rest))
        }
    } else if let Some((dir_part, file_part)) = raw.rsplit_once('/') {
        let dir = if dir_part.is_empty() {
            PathBuf::from("/")
        } else if dir_part.starts_with('/') {
            PathBuf::from(dir_part)
        } else {
            cwd?.join(dir_part)
        };
        Some((dir, file_part))
    } else {
        Some((cwd?.to_path_buf(), raw))
    }
}

pub(super) fn resolve_alias_cmd(cmd: &str, aliases: &HashMap<String, String>) -> String {
    crate::shell::resolve_alias_target(cmd, aliases.get(cmd).map(String::as_str)).resolved
}

/// Slice the buffer after the last unquoted command separator (`;`, `|`, `&&`, `||`).
pub(super) fn active_segment(line: &str) -> &str {
    let parsed = crate::shell::parse(line);
    if parsed.unclosed_quote || parsed.comment_range.is_some() {
        return "";
    }
    parsed
        .last_segment()
        .map_or("", |seg| seg.raw(line).trim_start())
}

pub(super) fn classify_position(segment: &str) -> CursorRole<'_> {
    if segment.is_empty() || segment.ends_with(char::is_whitespace) {
        return CursorRole::None;
    }

    let parsed = crate::shell::parse(segment);
    let Some(seg) = parsed.last_segment() else {
        return CursorRole::None;
    };

    let Some(cmd_tok) = &seg.command else {
        if let Some(w) = seg.wrappers.last()
            && w.args.is_empty()
            && w.range.end == segment.len()
        {
            return CursorRole::Command(&segment[w.range.clone()]);
        }
        return CursorRole::None;
    };

    let cmd = &segment[cmd_tok.range.clone()];
    match seg.args.as_slice() {
        [] => CursorRole::Command(cmd),
        [sub] => CursorRole::Subcommand {
            cmd,
            sub_prefix: &segment[sub.range.clone()],
        },
        [sub, sub2] => CursorRole::NestedSubcommand {
            cmd,
            sub: &segment[sub.range.clone()],
            sub2_prefix: &segment[sub2.range.clone()],
        },
        [.., last] => CursorRole::Argument {
            cmd,
            arg_prefix: &segment[last.range.clone()],
        },
    }
}
