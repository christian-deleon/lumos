//! Native inline picker hooks: `Ctrl+R` history/catalog, `Shift+Tab` subcommand tree,
//! and `Tab` multi-match completion.

#![allow(unsafe_code)]

use std::collections::{HashMap, HashSet};
use std::ffi::{CStr, CString, c_char, c_int};
use std::fs;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::mpsc;

use crate::config::{ColorsConfig, LumosConfig};
use crate::db::{PickerHistorySnapshot, ScopedCommandStats};
use crate::edit::{detect_completion_token, format_completed_token};
use crate::highlight::{HighlightEnv, LsColors};
use crate::history::{contains_secret, delete_history_entry_file};
use crate::picker::{
    ItemScopeEntry, ItemScopes, ItemSource, PickerExecution, PickerItem, PickerState, ScopeLabels,
};
use crate::stats::{OutcomeStats, StatEntry, now_epoch, scope_label};
use crate::tree::{
    MAX_FANOUT_FOR_DEEP_CRAWL, TreeEntry, TreeQuery, cache_file_path, deserialize_tree_cache,
    merge_tree_entries, parse_tree_line, scope_tree_query,
};

use super::help_probe::{
    is_windows_interop_binary, resolve_path_binary, stream_and_cache_tree,
    tree_entry_to_picker_item,
};
use super::keys::invoke_saved_fallback;
use super::redisplay::redraw_prompt_in_place;
use super::state::{
    LiveEnv, RuntimeState, current_effective_config, is_attached, lock_state, refresh_caches,
    refresh_catalog_cache, sync_hot_cache_from_db,
};
use super::symbols::{Symbols, is_effective_root, shell_var, symbols, with_blocked_async_signals};
use super::tty::{run_native_picker, with_cooked_tty};

pub(super) unsafe extern "C" fn on_history_picker(count: c_int, key: c_int) -> c_int {
    catch_unwind(AssertUnwindSafe(|| unsafe {
        let Some(sym) = symbols() else {
            return 0;
        };
        let cfg = current_effective_config();
        let primary = is_attached() && sym.is_primary_prompt();
        if !primary || !cfg.features.history_picker {
            return invoke_saved_fallback(sym, count, key, sym.rl_reverse_search_history, primary);
        }

        let initial_query = sym.current_buffer().map(|(l, _)| l).unwrap_or_default();
        let now = now_epoch();
        let cwd = std::env::current_dir().ok();
        let cwd_str = cwd
            .as_deref()
            .map(|d| d.to_string_lossy().into_owned())
            .unwrap_or_default();

        let snapshot = collect_history_picker_snapshot(sym, &cfg, cwd.as_deref(), &cwd_str, now);
        let tz_offset_secs = local_utc_offset_secs(now);
        let home = shell_var(c"HOME");
        let env = LiveEnv {
            sym,
            path_bins: &snapshot.path_bins,
            aliases: &snapshot.aliases_map,
            ls_colors: &snapshot.ls_colors,
            stats: None,
            trees: None,
            cwd: cwd.as_deref(),
            home: home.clone(),
            path_style_cache: None,
            local_subcmds_cache: None,
        };
        let mut picker = PickerState::new(
            snapshot.history_items,
            snapshot.catalog_items,
            &initial_query,
            snapshot.scope_labels,
            now,
        )
        .with_aliases(snapshot.aliases_map.clone())
        .with_filter_context(
            snapshot.cwd_pool,
            (!cwd_str.is_empty()).then_some(cwd_str),
            home,
            tz_offset_secs,
        )
        .with_failure_ranking(cfg.suggest.failure_ranking)
        .with_fallback_outcomes(snapshot.fallback_outcomes);
        let chosen = with_cooked_tty(sym, || {
            run_native_picker(
                &mut picker,
                cfg.features.highlight.then_some(&env),
                Some(&cfg.colors),
                None,
                |cmd| delete_history_everywhere(sym, cmd),
            )
        });

        if let Some(choice) = chosen
            && sym.replace_line_to_end(&choice)
        {
            lock_state().clear_suggestions();
        }

        redraw_prompt_in_place(sym);
        0
    }))
    .unwrap_or(0)
}

struct HistoryPickerSnapshot {
    history_items: Vec<PickerItem>,
    catalog_items: Vec<PickerItem>,
    scope_labels: ScopeLabels,
    cwd_pool: Vec<String>,
    fallback_outcomes: HashMap<String, OutcomeStats>,
    path_bins: HashSet<String>,
    aliases_map: HashMap<String, String>,
    ls_colors: LsColors,
}

struct HistoryScopeContext<'a> {
    cwd: &'a str,
    git_root: Option<&'a str>,
    scope: &'a str,
    host: &'a str,
    scoped: &'a ScopedCommandStats,
}

fn local_utc_offset_secs(now: u64) -> i64 {
    let t = libc::time_t::try_from(now).unwrap_or(0);
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    let ptr = unsafe { libc::localtime_r(&raw const t, &raw mut tm) };
    if ptr.is_null() {
        0
    } else {
        #[allow(clippy::useless_conversion)]
        i64::from(tm.tm_gmtoff)
    }
}

fn collect_history_picker_snapshot(
    sym: &Symbols,
    cfg: &LumosConfig,
    cwd: Option<&Path>,
    cwd_str: &str,
    now: u64,
) -> HistoryPickerSnapshot {
    let raw_history = sym.collect_history_with_timestamps();
    let mut st = lock_state();
    refresh_caches(sym, &mut st, false);
    if st.catalog_cache.is_empty() {
        refresh_catalog_cache(&mut st);
    }
    sync_hot_cache_from_db(&mut st);

    let (git_root, scope) =
        cwd.map_or_else(|| (None, String::new()), |d| st.cached_repo_context_for(d));
    let session_id = st.session_id.clone();
    let host = st.hostname.clone();
    let mut db_snap = if cfg.history.enabled {
        st.db
            .as_mut()
            .and_then(|db| {
                db.load_picker_history_snapshot(&session_id, cwd_str, git_root.as_deref(), &host)
                    .ok()
            })
            .unwrap_or_default()
    } else {
        PickerHistorySnapshot::default()
    };

    let scope_labels = ScopeLabels {
        directory: (!cwd_str.is_empty()).then(|| scope_label(cwd_str).to_string()),
        git_repo: git_root.as_deref().map(|r| scope_label(r).to_string()),
        host: (!host.is_empty()).then(|| host.clone()),
    };

    let scope_ctx = HistoryScopeContext {
        cwd: cwd_str,
        git_root: git_root.as_deref(),
        scope: &scope,
        host: &host,
        scoped: &db_snap.scoped,
    };
    let hist_items = build_history_items(
        &st,
        cfg,
        raw_history,
        &scope_ctx,
        &mut db_snap.executions,
        now,
    );
    let fallback_outcomes = if cfg.history.enabled && !st.history.is_empty() {
        HashMap::new()
    } else {
        st.stats.outcomes().clone()
    };
    let cat_items = build_catalog_items(&st);
    HistoryPickerSnapshot {
        history_items: hist_items,
        catalog_items: cat_items,
        scope_labels,
        cwd_pool: db_snap.cwd_pool,
        fallback_outcomes,
        path_bins: st.path_bins.clone(),
        aliases_map: st.aliases_map.clone(),
        ls_colors: st.ls_colors.clone(),
    }
}

fn to_scope_entry(stat: StatEntry, now: u64) -> ItemScopeEntry {
    ItemScopeEntry {
        timestamp: (stat.last_seen > 0).then_some(stat.last_seen),
        frecency: stat.frecency(now),
    }
}

fn build_item_scopes(
    st: &RuntimeState,
    cmd: &str,
    scope_ctx: &HistoryScopeContext<'_>,
    legacy_in_scope: bool,
    dir_opt: Option<(f64, u64)>,
    fallback_ts: Option<u64>,
    now: u64,
) -> ItemScopes {
    let session = scope_ctx
        .scoped
        .session
        .get(cmd)
        .or_else(|| st.session_stats.get(cmd))
        .copied()
        .map(|s| to_scope_entry(s, now));

    let legacy_entry = || {
        dir_opt
            .map(|(frec, ts)| ItemScopeEntry {
                timestamp: (ts > 0).then_some(ts).or(fallback_ts),
                frecency: frec,
            })
            .or_else(|| {
                legacy_in_scope.then_some(ItemScopeEntry {
                    timestamp: fallback_ts,
                    frecency: 0.0,
                })
            })
    };

    let directory = scope_ctx
        .scoped
        .directory
        .get(cmd)
        .copied()
        .map(|s| to_scope_entry(s, now))
        .or_else(|| {
            (scope_ctx.git_root.is_none() && !scope_ctx.cwd.is_empty())
                .then(legacy_entry)
                .flatten()
        });

    let git_repo = if scope_ctx.git_root.is_some() {
        scope_ctx
            .scoped
            .git_repo
            .get(cmd)
            .copied()
            .map(|s| to_scope_entry(s, now))
            .or_else(legacy_entry)
    } else {
        None
    };

    let host = scope_ctx
        .scoped
        .host
        .get(cmd)
        .copied()
        .or_else(|| {
            (!scope_ctx.host.is_empty())
                .then(|| st.session_stats.get(cmd).copied())
                .flatten()
        })
        .map(|s| to_scope_entry(s, now));

    ItemScopes {
        session,
        directory,
        git_repo,
        host,
    }
}

fn build_structured_history_items(
    st: &RuntimeState,
    scope_ctx: &HistoryScopeContext<'_>,
    executions: &mut HashMap<String, Vec<PickerExecution>>,
    now: u64,
) -> Vec<PickerItem> {
    let scope = scope_ctx.scope;
    let mut seen = HashSet::with_capacity(st.history.len());
    let mut hist_items = Vec::with_capacity(st.history.len());
    let mut rank = 0usize;

    for entry in st.history.entries_newest_first() {
        if !seen.insert(entry.cmd.clone()) {
            continue;
        }
        let (frec, stat_ts) = st.stats.line_score(&entry.cmd, now).unwrap_or((0.0, 0));
        let dir_opt = (!scope.is_empty())
            .then(|| st.stats.dir_line_score(scope, &entry.cmd, now))
            .flatten();
        let legacy_in_scope = !scope.is_empty() && entry.scopes.contains(scope);
        let timestamp = (entry.timestamp > 0)
            .then_some(entry.timestamp)
            .or((stat_ts > 0).then_some(stat_ts));
        let scopes = build_item_scopes(
            st,
            &entry.cmd,
            scope_ctx,
            legacy_in_scope,
            dir_opt,
            timestamp,
            now,
        );
        let in_scope = scopes.directory.is_some()
            || scopes.git_repo.is_some()
            || legacy_in_scope
            || dir_opt.is_some();
        let item_executions = executions.remove(&entry.cmd).unwrap_or_default();
        let entry_frec = StatEntry {
            count: entry.count,
            last_seen: entry.timestamp,
        }
        .frecency(now);
        hist_items.push(PickerItem {
            text: entry.cmd.clone(),
            description: String::new(),
            recency_rank: rank,
            timestamp,
            frecency: frec.max(entry_frec),
            dir_frecency: dir_opt.map_or(0.0, |(s, _)| s),
            in_current_scope: in_scope,
            scopes,
            executions: item_executions,
            source: ItemSource::History,
        });
        rank += 1;
    }
    hist_items
}

fn build_history_items(
    st: &RuntimeState,
    cfg: &LumosConfig,
    raw_history: Vec<(String, Option<u64>)>,
    scope_ctx: &HistoryScopeContext<'_>,
    executions: &mut HashMap<String, Vec<PickerExecution>>,
    now: u64,
) -> Vec<PickerItem> {
    if cfg.history.enabled && !st.history.is_empty() {
        return build_structured_history_items(st, scope_ctx, executions, now);
    }

    let scope = scope_ctx.scope;
    let mut seen = HashSet::with_capacity(raw_history.len());
    let mut hist_items = Vec::with_capacity(raw_history.len());
    let mut rank = 0usize;

    for (line, ts_opt) in raw_history.into_iter().rev() {
        let trimmed = line.trim_end();
        if trimmed.is_empty()
            || (cfg.history.scrub_secrets && contains_secret(trimmed))
            || !seen.insert(trimmed.to_string())
        {
            continue;
        }
        let (frec, stat_ts) = st.stats.line_score(trimmed, now).unwrap_or((0.0, 0));
        let dir_opt = (!scope.is_empty())
            .then(|| st.stats.dir_line_score(scope, trimmed, now))
            .flatten();
        let timestamp = ts_opt.or((stat_ts > 0).then_some(stat_ts));
        let scopes = build_item_scopes(st, trimmed, scope_ctx, false, dir_opt, timestamp, now);
        hist_items.push(PickerItem {
            text: trimmed.to_string(),
            description: String::new(),
            recency_rank: rank,
            timestamp,
            frecency: frec,
            dir_frecency: dir_opt.map_or(0.0, |(s, _)| s),
            in_current_scope: dir_opt.is_some()
                || scopes.directory.is_some()
                || scopes.git_repo.is_some(),
            scopes,
            executions: Vec::new(),
            source: ItemSource::History,
        });
        rank += 1;
    }

    let mut extra_stats: Vec<(&str, crate::stats::StatEntry)> = st
        .stats
        .iter_lines()
        .filter(|(line, _)| !line.is_empty() && !seen.contains(*line))
        .collect();
    extra_stats.sort_by_key(|a| std::cmp::Reverse(a.1.last_seen));
    for (line, stat) in extra_stats {
        if !seen.insert(line.to_string()) {
            continue;
        }
        let dir_opt = (!scope.is_empty())
            .then(|| st.stats.dir_line_score(scope, line, now))
            .flatten();
        let timestamp = (stat.last_seen > 0).then_some(stat.last_seen);
        let scopes = build_item_scopes(st, line, scope_ctx, false, dir_opt, timestamp, now);
        hist_items.push(PickerItem {
            text: line.to_string(),
            description: String::new(),
            recency_rank: rank,
            timestamp,
            frecency: stat.frecency(now),
            dir_frecency: dir_opt.map_or(0.0, |(s, _)| s),
            in_current_scope: dir_opt.is_some()
                || scopes.directory.is_some()
                || scopes.git_repo.is_some(),
            scopes,
            executions: Vec::new(),
            source: ItemSource::History,
        });
        rank += 1;
    }

    hist_items
}

fn build_catalog_items(st: &RuntimeState) -> Vec<PickerItem> {
    st.catalog_cache
        .iter()
        .filter(|(cmd, _)| {
            let root = cmd.split_whitespace().next().unwrap_or("");
            st.all_commands.contains(root)
        })
        .enumerate()
        .map(|(idx, (cmd, desc))| PickerItem {
            text: cmd.clone(),
            description: desc.clone(),
            recency_rank: idx,
            timestamp: None,
            frecency: 0.0,
            dir_frecency: 0.0,
            in_current_scope: false,
            scopes: ItemScopes::default(),
            executions: Vec::new(),
            source: ItemSource::Catalog,
        })
        .collect()
}

fn delete_history_everywhere(sym: &Symbols, target_cmd: &str) {
    let needle = target_cmd.trim_end_matches([' ', '\t']);
    if needle.is_empty() {
        return;
    }
    sym.remove_from_bash_history_list(needle);

    let hist_path = shell_var(c"HISTFILE")
        .map(PathBuf::from)
        .or_else(|| shell_var(c"HOME").map(|h| PathBuf::from(h).join(".bash_history")));
    if let Some(path) = hist_path {
        let _ = delete_history_entry_file(&path, needle);
    }

    let mut st = lock_state();
    st.history.delete_in_memory(needle);
    st.remove_session_command(needle);
    st.scoped_suggest.remove(needle);
    st.empty_prompt_prediction = None;
    st.invalidate_history_cache();
    st.stats.remove_line(needle);
    if let Some(ref mut db) = st.db {
        let _ = db.delete_command(needle);
    }
}

pub(super) unsafe extern "C" fn on_subcommand_tree(count: c_int, key: c_int) -> c_int {
    catch_unwind(AssertUnwindSafe(|| unsafe {
        let Some(sym) = symbols() else {
            return 0;
        };
        let cfg = current_effective_config();
        let primary = is_attached() && sym.is_primary_prompt();
        if !primary || !cfg.features.subcommand_tree {
            return invoke_saved_fallback(sym, count, key, None, primary);
        }
        let Some((line, _)) = sym.current_buffer() else {
            return 0;
        };
        let live_aliases = sym.collect_aliases_map();
        let Some(initial_query) = parse_tree_line(&line, &live_aliases) else {
            return 0;
        };
        if is_windows_interop_binary(&initial_query.resolved_cmd) {
            return 0;
        }

        let (state_dir, path_bins, ls_colors) = {
            let st = lock_state();
            (
                st.state_dir.clone(),
                st.path_bins.clone(),
                st.ls_colors.clone(),
            )
        };
        let cwd = std::env::current_dir().ok();
        let resolved_bin = if is_effective_root() {
            None
        } else {
            resolve_path_binary(&initial_query.resolved_cmd)
        };
        let bin_meta = resolved_bin
            .as_ref()
            .map(|(_, mtime, size)| (*mtime, *size));
        let (query, cache_path, cached_entries) =
            resolve_scoped_tree_cache(initial_query, state_dir.as_deref(), bin_meta);

        if resolved_bin.is_none()
            && merge_tree_entries(
                Vec::new(),
                &query.resolved_cmd,
                &query.alias_args,
                cwd.as_deref(),
            )
            .is_empty()
        {
            return 0;
        }

        let home = shell_var(c"HOME");
        let env = LiveEnv {
            sym,
            path_bins: &path_bins,
            aliases: &live_aliases,
            ls_colors: &ls_colors,
            stats: None,
            trees: None,
            cwd: cwd.as_deref(),
            home,
            path_style_cache: None,
            local_subcmds_cache: None,
        };
        let chosen = with_cooked_tty(sym, || {
            pick_subcommand_tree(
                &query,
                cached_entries,
                resolved_bin.as_ref(),
                cache_path.as_deref(),
                cwd.as_deref(),
                cfg.features.highlight.then_some(&env),
                Some(&cfg.colors),
            )
        });

        if let Some(picked) = chosen {
            let new_line = format!("{}{} ", query.leading_prefix, picked);
            if sym.replace_line_to_end(&new_line) {
                lock_state().clear_suggestions();
            }
        }

        redraw_prompt_in_place(sym);
        0
    }))
    .unwrap_or(0)
}

fn load_tree_cache(
    cache_path: Option<&Path>,
    bin_meta: Option<(u64, u64)>,
) -> Option<Vec<TreeEntry>> {
    let (mtime, size) = bin_meta?;
    let raw = fs::read_to_string(cache_path?).ok()?;
    deserialize_tree_cache(&raw, mtime, size)
}

fn resolve_scoped_tree_cache(
    mut query: TreeQuery,
    state_dir: Option<&Path>,
    bin_meta: Option<(u64, u64)>,
) -> (TreeQuery, Option<PathBuf>, Option<Vec<TreeEntry>>) {
    let mut cache_path =
        state_dir.map(|dir| cache_file_path(dir, &query.resolved_cmd, &query.alias_args));
    let mut cached_entries = load_tree_cache(cache_path.as_deref(), bin_meta);

    // For wide CLIs whose root tree stopped at depth 1 (e.g. `aws` with ~380 services),
    // typing `aws ec2 ` or `aws ec2 inst` scopes Shift+Tab directly into that service's subcommands.
    if let Some(ref root_entries) = cached_entries
        && root_entries.len() > MAX_FANOUT_FOR_DEEP_CRAWL
        && let Some(scoped) = scope_tree_query(&query, root_entries)
    {
        query = scoped;
        cache_path =
            state_dir.map(|dir| cache_file_path(dir, &query.resolved_cmd, &query.alias_args));
        cached_entries = load_tree_cache(cache_path.as_deref(), bin_meta);
    }

    (query, cache_path, cached_entries)
}

fn pick_subcommand_tree(
    query: &TreeQuery,
    cached_entries: Option<Vec<TreeEntry>>,
    resolved_bin: Option<&(PathBuf, u64, u64)>,
    cache_path: Option<&Path>,
    cwd: Option<&Path>,
    env: Option<&dyn HighlightEnv>,
    colors: Option<&ColorsConfig>,
) -> Option<String> {
    if let Some(cached) = cached_entries {
        let entries = merge_tree_entries(cached, &query.resolved_cmd, &query.alias_args, cwd);
        if entries.is_empty() {
            return None;
        }
        let items: Vec<PickerItem> = entries
            .iter()
            .enumerate()
            .map(|(idx, e)| tree_entry_to_picker_item(&query.display_cmd, e, idx))
            .collect();
        let mut picker = PickerState::new_subcommand_tree(items, &query.initial_query, false);
        return run_native_picker(&mut picker, env, colors, None, |_| {});
    }

    let (tx, rx) = mpsc::channel::<PickerItem>();
    let mut picker = PickerState::new_subcommand_tree(Vec::new(), &query.initial_query, true);
    std::thread::scope(|scope| {
        with_blocked_async_signals(|| {
            scope.spawn(move || {
                stream_and_cache_tree(query, resolved_bin, cache_path, cwd, &tx);
            });
        });
        run_native_picker(&mut picker, env, colors, Some(&rx), |_| {})
    })
}

pub(super) unsafe extern "C" fn on_display_matches(
    matches: *mut *mut c_char,
    num_matches: c_int,
    max_length: c_int,
) {
    let _ = catch_unwind(AssertUnwindSafe(|| unsafe {
        let Some(sym) = symbols() else {
            return;
        };
        let cfg = current_effective_config();
        if !is_attached() || num_matches < 2 || matches.is_null() || !cfg.features.tab_picker {
            (sym.rl_display_match_list)(matches, num_matches, max_length);
            let _ = (sym.rl_forced_update_display)();
            return;
        }

        let _common = ptr_to_str(*matches).unwrap_or_default();
        let total = usize::try_from(num_matches).unwrap_or(0);
        let mut candidates = Vec::with_capacity(total);
        let mut seen = HashSet::with_capacity(total);
        for idx in 1..=total {
            if let Some(item) = ptr_to_str(*matches.add(idx))
                && !item.is_empty()
                && seen.insert(item.clone())
            {
                candidates.push(item);
            }
        }
        if candidates.is_empty() {
            return;
        }

        let mut picker = PickerState::new_completions(candidates);
        let chosen = with_cooked_tty(sym, || {
            run_native_picker(&mut picker, None, Some(&cfg.colors), None, |_| {})
        });

        if let Some(choice) = chosen {
            apply_completion_choice(sym, &choice);
        }
        if let Some(last_func) = sym.rl_last_func {
            *last_func = None;
        }

        redraw_prompt_in_place(sym);
    }));
}

unsafe fn ptr_to_str(p: *mut c_char) -> Option<String> {
    (!p.is_null()).then(|| unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned())
}

unsafe fn apply_completion_choice(sym: &Symbols, choice: &str) {
    let is_filename = unsafe { *sym.rl_filename_completion_desired != 0 };
    let Some((line, pt)) = sym.current_buffer() else {
        return;
    };
    let (ctx, token_start) = detect_completion_token(&line[..pt]);
    let typed_token = &line[token_start..pt];
    let home = shell_var(c"HOME");
    let is_dir = is_filename && resolve_completion_path(choice, home.as_deref()).is_dir();

    let replacement =
        format_completed_token(choice, typed_token, &line[pt..], ctx, is_filename, is_dir);
    let Ok(c_text) = CString::new(replacement) else {
        return;
    };
    let start = c_int::try_from(token_start).unwrap_or(0);
    let end = c_int::try_from(pt).unwrap_or(0);
    unsafe {
        if end > start {
            (sym.rl_delete_text)(start, end);
            *sym.rl_point = start;
        }
        (sym.rl_insert_text)(c_text.as_ptr());
    }
}

fn resolve_completion_path(choice: &str, home: Option<&str>) -> PathBuf {
    if let Some(rest) = choice.strip_prefix("~/")
        && let Some(h) = home
    {
        return PathBuf::from(h).join(rest);
    }
    if choice == "~"
        && let Some(h) = home
    {
        return PathBuf::from(h);
    }
    PathBuf::from(choice)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expands_tilde_completion_paths() {
        assert_eq!(
            resolve_completion_path("~/Documents", Some("/home/alice")),
            PathBuf::from("/home/alice/Documents")
        );
    }
}
