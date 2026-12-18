//! Safe in-process runtime state, config reload, command/catalog caches, and `LiveEnv`.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::ffi::CString;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use crate::config::{
    ColorsConfig, LumosConfig, ThemeMode, apply_env_overrides, default_config_path,
    default_omarchy_theme_path, load_config_file, parse_omarchy_colors_with_mode,
    read_bounded_regular_file,
};
use crate::db::StateDb;
use crate::expand::expand_line;
use crate::highlight::{CommandKind, HighlightEnv, LsColors, is_slow_fs_path};
use crate::history::{HistoryStore, contains_secret, trim_trailing_unescaped_whitespace};
use crate::keybindings::{BindingPlan, KeyAction, KeymapId};
use crate::path_cache::{PathDirCache, is_slow_path_dir, split_unique_path_dirs};
use crate::stats::{OutcomeStats, StatEntry, StatsStore, resolve_git_root};
use crate::subcommands::dynamic_local_subcommands;
use crate::tree::{TreeIndex, load_all_cached_tree_commands};

use super::help_probe::{maybe_spawn_background_probe, take_tree_cache_dirty};
use super::keys::sync_readline_bindings;
use super::symbols::{RlCommandFn, SavedBinding, Symbols, shell_var, spawn_masked_thread};

const PATH_REFRESH_TTL: Duration = Duration::from_secs(300);
const FS_MEMO_TTL: Duration = Duration::from_secs(2);
const SCOPE_CACHE_TTL: Duration = Duration::from_secs(5);
const MAX_PATH_STYLE_CACHE: usize = 256;

pub(super) struct ActiveBinding {
    pub(super) rl_keyseq: String,
    pub(super) handler: RlCommandFn,
}

#[derive(Default)]
pub(super) struct BindingRegistry {
    pub(super) active: HashMap<(KeymapId, Vec<u8>), ActiveBinding>,
    pub(super) saved: HashMap<(KeymapId, Vec<u8>), SavedBinding>,
    pub(super) applied_plan: Option<BindingPlan>,
    pub(super) runtime_warnings: Vec<String>,
}

impl BindingRegistry {
    pub(super) fn all_warnings(&self) -> Vec<String> {
        let mut out = self
            .applied_plan
            .as_ref()
            .map(|p| p.warnings.clone())
            .unwrap_or_default();
        out.extend(self.runtime_warnings.iter().cloned());
        out
    }

    pub(super) fn typo_fix_label(&self) -> Option<&str> {
        self.applied_plan
            .as_ref()
            .and_then(|p| p.display_label(KeyAction::TypoFix))
    }
}

pub(super) struct PendingExecution {
    pub(super) event_id: Option<i64>,
    pub(super) expanded_cmd: String,
    pub(super) timestamp: u64,
    pub(super) started_at: Instant,
    pub(super) cwd: Option<PathBuf>,
    pub(super) git_root: Option<String>,
}

#[derive(Default)]
pub(super) struct ScopedSuggestCache {
    pub(super) cwd: Option<PathBuf>,
    pub(super) git_root: Option<String>,
    pub(super) git_repo: HashMap<String, StatEntry>,
    pub(super) directory: HashMap<String, StatEntry>,
    pub(super) git_repo_outcomes: HashMap<String, OutcomeStats>,
    pub(super) directory_outcomes: HashMap<String, OutcomeStats>,
    pub(super) dirty: bool,
}

impl ScopedSuggestCache {
    pub(super) fn needs_refresh(&self, cwd: Option<&Path>, git_root: Option<&str>) -> bool {
        self.dirty || self.cwd.as_deref() != cwd || self.git_root.as_deref() != git_root
    }

    pub(super) fn mark_dirty(&mut self) {
        self.dirty = true;
    }

    pub(super) fn record(
        &mut self,
        cmd: &str,
        cwd: Option<&Path>,
        git_root: Option<&str>,
        now: u64,
    ) {
        let clean = trim_trailing_unescaped_whitespace(cmd);
        if clean.is_empty() {
            return;
        }
        if git_root.is_some() && self.git_root.as_deref() == git_root {
            bump_stat(&mut self.git_repo, clean, now);
        }
        if cwd.is_some() && self.cwd.as_deref() == cwd {
            bump_stat(&mut self.directory, clean, now);
        }
    }

    pub(super) fn record_outcome(
        &mut self,
        cmd: &str,
        cwd: Option<&Path>,
        git_root: Option<&str>,
        exit_code: i32,
    ) {
        let clean = trim_trailing_unescaped_whitespace(cmd);
        if clean.is_empty() {
            return;
        }
        if git_root.is_some() && self.git_root.as_deref() == git_root {
            self.git_repo_outcomes
                .entry(clean.to_string())
                .or_default()
                .record(Some(exit_code));
        }
        if cwd.is_some() && self.cwd.as_deref() == cwd {
            self.directory_outcomes
                .entry(clean.to_string())
                .or_default()
                .record(Some(exit_code));
        }
    }

    pub(super) fn remove(&mut self, cmd: &str) {
        let clean = trim_trailing_unescaped_whitespace(cmd);
        if clean.is_empty() {
            return;
        }
        self.git_repo.remove(clean);
        self.directory.remove(clean);
        self.git_repo_outcomes.remove(clean);
        self.directory_outcomes.remove(clean);
    }

    pub(super) fn as_scope_stats(&self) -> crate::suggest::SuggestScopeStats<'_> {
        crate::suggest::SuggestScopeStats {
            git_repo: (!self.git_repo.is_empty()).then_some(&self.git_repo),
            directory: (!self.directory.is_empty()).then_some(&self.directory),
            git_repo_outcomes: (!self.git_repo_outcomes.is_empty())
                .then_some(&self.git_repo_outcomes),
            directory_outcomes: (!self.directory_outcomes.is_empty())
                .then_some(&self.directory_outcomes),
        }
    }
}

fn bump_stat(map: &mut HashMap<String, StatEntry>, cmd: &str, now: u64) {
    map.entry(cmd.to_string())
        .and_modify(|e| {
            e.count = e.count.saturating_add(1);
            e.last_seen = e.last_seen.max(now);
        })
        .or_insert(StatEntry {
            count: 1,
            last_seen: now,
        });
}

struct PathScanSnapshot {
    path_raw: String,
    bins: HashSet<String>,
    is_final: bool,
}

static PATH_SCAN_ACTIVE: AtomicBool = AtomicBool::new(false);
static PATH_SCAN_RESCAN_REQUESTED: AtomicBool = AtomicBool::new(false);
static PATH_SCAN_RESULT: OnceLock<Mutex<Option<PathScanSnapshot>>> = OnceLock::new();
static PATH_DIR_CACHE: OnceLock<Mutex<PathDirCache>> = OnceLock::new();

struct CatalogSnapshot {
    entries: Vec<(String, String)>,
    paths: Vec<String>,
    tree_index: TreeIndex,
}

static CATALOG_LOAD_ACTIVE: AtomicBool = AtomicBool::new(false);
static CATALOG_LOAD_RESULT: OnceLock<Mutex<Option<CatalogSnapshot>>> = OnceLock::new();

const BASH_BUILTINS: &[&str] = &[
    "alias", "bg", "bind", "builtin", "cd", "command", "compgen", "complete", "declare", "dirs",
    "disown", "echo", "enable", "eval", "exec", "exit", "export", "fg", "hash", "help", "history",
    "jobs", "kill", "local", "popd", "printf", "pushd", "pwd", "read", "readonly", "return", "set",
    "shopt", "source", "trap", "type", "ulimit", "umask", "unalias", "unset", "wait",
];

#[allow(clippy::struct_excessive_bools)]
#[derive(Default)]
pub(super) struct RuntimeState {
    pub(super) attached: bool,
    pub(super) suppress_ghost: bool,
    pub(super) last_ghost: String,
    pub(super) last_ghost_line: String,
    pub(super) fuzzy_query: String,
    pub(super) fuzzy_matches: Vec<String>,
    pub(super) fuzzy_index: usize,
    pub(super) last_had_display_ghost: bool,
    pub(super) prefix_search: crate::suggest::PrefixSearch,
    pub(super) cached_path_raw: String,
    pub(super) path_scan_requested_raw: String,
    pub(super) cached_path_at: Option<Instant>,
    pub(super) path_bins: HashSet<String>,
    pub(super) all_commands: HashSet<String>,
    pub(super) aliases_map: HashMap<String, String>,
    pub(super) catalog_cache: Vec<(String, String)>,
    pub(super) catalog_paths: Vec<String>,
    pub(super) tree_index: TreeIndex,
    pub(super) probed_commands: HashSet<String>,
    pub(super) cached_ls_raw: String,
    pub(super) ls_colors: LsColors,
    pub(super) stats: StatsStore,
    pub(super) stats_seeded: bool,
    pub(super) history: HistoryStore,
    pub(super) state_dir: Option<PathBuf>,
    pub(super) db_path: Option<PathBuf>,
    pub(super) db: Option<StateDb>,
    pub(super) session_id: String,
    pub(super) hostname: String,
    pub(super) session_history: Vec<String>,
    pub(super) session_stats: HashMap<String, StatEntry>,
    pub(super) history_lines_cache: Vec<String>,
    pub(super) history_cache_dirty: bool,
    pub(super) synced_this_prompt: bool,
    pub(super) pending_execution: Option<PendingExecution>,
    pub(super) config: LumosConfig,
    pub(super) cached_effective_config: Option<LumosConfig>,
    pub(super) config_path: Option<PathBuf>,
    pub(super) config_stamp: Option<(Option<SystemTime>, u64)>,
    pub(super) config_checked_at: Option<Instant>,
    pub(super) bindings: BindingRegistry,
    pub(super) omarchy_theme_path: Option<PathBuf>,
    pub(super) omarchy_theme_mtime: Option<SystemTime>,
    pub(super) omarchy_palette: Option<ColorsConfig>,
    pub(super) omarchy_theme_mode: Option<String>,
    pub(super) last_expanded_prefix: Option<String>,
    pub(super) path_style_cache: HashMap<String, Option<String>>,
    pub(super) path_style_cwd: Option<PathBuf>,
    pub(super) path_style_at: Option<Instant>,
    pub(super) local_subcmds_cache: HashMap<String, Vec<String>>,
    pub(super) local_subcmds_cwd: Option<PathBuf>,
    pub(super) local_subcmds_at: Option<Instant>,
    pub(super) repo_cache: Option<(PathBuf, Instant, Option<String>, String)>,
    pub(super) scoped_suggest: ScopedSuggestCache,
    pub(super) empty_prompt_prediction: Option<String>,
    pub(super) typo_scratch: crate::typo::TypoScratch,
    pub(super) typo_query: String,
    pub(super) typo_suggestion: Option<String>,
    pub(super) post_fail_typo_fix: Option<String>,
    pub(super) multiline_prompt: Option<MultilinePrompt>,
}

/// Prompt Lumos swapped in while the buffer spans several lines.
pub(super) struct MultilinePrompt {
    /// The prompt Bash passed to Readline, restored once the buffer is back to one line.
    pub(super) original: String,
    /// The prompt currently set; any other prompt means Bash has started a new command.
    pub(super) shown: String,
    pub(super) hints: bool,
}

impl RuntimeState {
    pub(super) fn clear_suggestions(&mut self) {
        self.last_ghost.clear();
        self.last_ghost_line.clear();
        self.fuzzy_query.clear();
        self.fuzzy_matches.clear();
        self.fuzzy_index = 0;
        self.typo_query.clear();
        self.typo_suggestion = None;
        self.prefix_search.reset();
    }

    pub(super) fn invalidate_history_cache(&mut self) {
        self.history_cache_dirty = true;
        self.scoped_suggest.mark_dirty();
    }

    /// Incrementally append a newly accepted command to `history_lines_cache` so the first
    /// keystroke of the next prompt avoids re-sorting and cloning the full history store.
    pub(super) fn push_history_line_cache(&mut self, line: &str) {
        if self.history_cache_dirty || self.history_lines_cache.is_empty() {
            self.history_cache_dirty = true;
            return;
        }
        if self.history_lines_cache.last().map(String::as_str) != Some(line) {
            self.history_lines_cache.push(line.to_string());
        }
    }

    pub(super) fn record_session_command(&mut self, line: &str, now: u64) {
        let clean = trim_trailing_unescaped_whitespace(line);
        if clean.is_empty() {
            return;
        }
        if let Some(pos) = self.session_history.iter().position(|s| s == clean) {
            self.session_history.remove(pos);
        }
        self.session_history.push(clean.to_string());
        self.session_stats
            .entry(clean.to_string())
            .and_modify(|e| {
                e.count = e.count.saturating_add(1);
                e.last_seen = e.last_seen.max(now);
            })
            .or_insert(StatEntry {
                count: 1,
                last_seen: now,
            });
    }

    pub(super) fn remove_session_command(&mut self, line: &str) {
        let clean = trim_trailing_unescaped_whitespace(line);
        if clean.is_empty() {
            return;
        }
        self.session_history.retain(|s| s != clean);
        self.session_stats.remove(clean);
    }

    pub(super) fn expand_session_commands(
        &mut self,
        aliases: &HashMap<String, String>,
        cfg: &LumosConfig,
    ) {
        if !cfg.history.expand_historical || self.session_history.is_empty() {
            return;
        }
        let mut expanded_list: Vec<String> = Vec::with_capacity(self.session_history.len());
        let mut expanded_stats: HashMap<String, StatEntry> =
            HashMap::with_capacity(self.session_stats.len());
        let mut any_changed = false;

        for cmd in &self.session_history {
            let res = expand_line(cmd, aliases, cfg);
            let new_cmd = trim_trailing_unescaped_whitespace(&res.line);
            let introduces_secret = cfg.history.scrub_secrets && contains_secret(new_cmd);
            let target =
                if res.changed && !new_cmd.is_empty() && new_cmd != cmd && !introduces_secret {
                    any_changed = true;
                    new_cmd
                } else {
                    cmd.as_str()
                };
            if let Some(pos) = expanded_list.iter().position(|s| s == target) {
                expanded_list.remove(pos);
            }
            expanded_list.push(target.to_string());
            if let Some(&entry) = self.session_stats.get(cmd) {
                expanded_stats
                    .entry(target.to_string())
                    .and_modify(|e| {
                        e.count = e.count.saturating_add(entry.count);
                        e.last_seen = e.last_seen.max(entry.last_seen);
                    })
                    .or_insert(entry);
            }
        }

        if any_changed {
            self.session_history = expanded_list;
            self.session_stats = expanded_stats;
        }
    }

    pub(super) fn prepare_fs_memo_caches(&mut self, cwd: Option<&Path>) {
        let now = Instant::now();
        let cwd_changed = self.path_style_cwd.as_deref() != cwd;
        let path_expired = self
            .path_style_at
            .is_none_or(|t| now.saturating_duration_since(t) >= FS_MEMO_TTL);
        if cwd_changed || path_expired || self.path_style_cache.len() > MAX_PATH_STYLE_CACHE {
            self.path_style_cache.clear();
            self.path_style_cwd = cwd.map(Path::to_path_buf);
            self.path_style_at = Some(now);
        }

        let sub_cwd_changed = self.local_subcmds_cwd.as_deref() != cwd;
        let sub_expired = self
            .local_subcmds_at
            .is_none_or(|t| now.saturating_duration_since(t) >= FS_MEMO_TTL);
        if sub_cwd_changed || sub_expired {
            self.local_subcmds_cache.clear();
            self.local_subcmds_cwd = cwd.map(Path::to_path_buf);
            self.local_subcmds_at = Some(now);
        }
    }

    pub(super) fn cached_repo_context_for(&mut self, cwd: &Path) -> (Option<String>, String) {
        if let Some((ref cached_cwd, at, ref git_root, ref scope)) = self.repo_cache
            && cached_cwd == cwd
            && at.elapsed() < SCOPE_CACHE_TTL
        {
            return (git_root.clone(), scope.clone());
        }
        let git_root = resolve_git_root(cwd);
        let scope = git_root
            .clone()
            .unwrap_or_else(|| cwd.to_string_lossy().into_owned());
        self.repo_cache = Some((
            cwd.to_path_buf(),
            Instant::now(),
            git_root.clone(),
            scope.clone(),
        ));
        (git_root, scope)
    }
}

/// Refresh in-memory `HistoryStore` and `StatsStore` hot caches from SQLite at prompt boundaries
/// only when another pane has committed (`PRAGMA data_version` changed).
pub(super) fn sync_hot_cache_from_db(st: &mut RuntimeState) -> bool {
    let RuntimeState {
        db,
        history,
        stats,
        history_cache_dirty,
        stats_seeded,
        ..
    } = st;
    let Some(db) = db.as_mut() else {
        return false;
    };
    match db.sync_if_changed(history, stats) {
        Ok(true) => {
            *history_cache_dirty = true;
            if stats.total_entries() > 0 {
                *stats_seeded = true;
            }
            true
        }
        Ok(false) | Err(_) => false,
    }
}

/// Hydrate `st.scoped_suggest` for the current `(cwd, git_root)` at prompt boundaries so
/// keystroke ghost-text lookups stay strictly in-memory.
pub(super) fn sync_scoped_suggest_cache(
    st: &mut RuntimeState,
    cfg: &LumosConfig,
    cwd: Option<&Path>,
    force: bool,
) {
    let git_root = cwd.and_then(|d| st.cached_repo_context_for(d).0);
    if !force && !st.scoped_suggest.needs_refresh(cwd, git_root.as_deref()) {
        return;
    }

    let Some(dir) = cwd else {
        st.scoped_suggest.cwd = None;
        st.scoped_suggest.git_root = None;
        st.scoped_suggest.git_repo.clear();
        st.scoped_suggest.directory.clear();
        st.scoped_suggest.git_repo_outcomes.clear();
        st.scoped_suggest.directory_outcomes.clear();
        st.scoped_suggest.dirty = false;
        return;
    };

    let cwd_str = dir.to_string_lossy();
    let (git_repo_map, dir_map, git_repo_outcomes, dir_outcomes) = if cfg.history.enabled
        && let Some(ref mut db) = st.db
    {
        let maps = db
            .load_suggest_scope_stats(&cwd_str, git_root.as_deref())
            .unwrap_or_default();
        (
            maps.git_repo,
            maps.directory,
            maps.git_repo_outcomes,
            maps.directory_outcomes,
        )
    } else {
        let repo_map = git_root
            .as_deref()
            .map(|r| {
                st.stats
                    .iter_scope_lines(r)
                    .map(|(k, v)| (k.to_string(), v))
                    .collect()
            })
            .unwrap_or_default();
        let d_map = if cwd_str.is_empty() {
            HashMap::new()
        } else {
            st.stats
                .iter_scope_lines(&cwd_str)
                .map(|(k, v)| (k.to_string(), v))
                .collect()
        };
        (repo_map, d_map, HashMap::new(), HashMap::new())
    };

    st.scoped_suggest.cwd = Some(dir.to_path_buf());
    st.scoped_suggest.git_root = git_root;
    st.scoped_suggest.git_repo = git_repo_map;
    st.scoped_suggest.directory = dir_map;
    st.scoped_suggest.git_repo_outcomes = git_repo_outcomes;
    st.scoped_suggest.directory_outcomes = dir_outcomes;
    st.scoped_suggest.dirty = false;
}

static STATE: OnceLock<Mutex<RuntimeState>> = OnceLock::new();
static ATTACHED: AtomicBool = AtomicBool::new(false);

pub(super) fn set_attached(attached: bool) {
    ATTACHED.store(attached, Ordering::Release);
}

pub(super) fn is_attached() -> bool {
    ATTACHED.load(Ordering::Acquire)
}

pub(super) fn lock_state() -> MutexGuard<'static, RuntimeState> {
    STATE
        .get_or_init(|| Mutex::new(RuntimeState::default()))
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

pub(super) fn try_lock_state() -> Option<MutexGuard<'static, RuntimeState>> {
    match STATE
        .get_or_init(|| Mutex::new(RuntimeState::default()))
        .try_lock()
    {
        Ok(guard) => Some(guard),
        Err(std::sync::TryLockError::Poisoned(err)) => Some(err.into_inner()),
        Err(std::sync::TryLockError::WouldBlock) => None,
    }
}

pub(super) fn reload_config(st: &mut RuntimeState, force: bool) -> bool {
    if !force
        && st
            .config_checked_at
            .is_some_and(|t| t.elapsed() < Duration::from_secs(1))
    {
        return false;
    }
    st.config_checked_at = Some(Instant::now());
    let lumos_config = shell_var(c"LUMOS_CONFIG");
    let xdg_config_home = shell_var(c"XDG_CONFIG_HOME");
    let xdg_state_home = shell_var(c"XDG_STATE_HOME");
    let home = shell_var(c"HOME");
    let path = default_config_path(
        lumos_config.as_deref(),
        xdg_config_home.as_deref(),
        home.as_deref(),
    );
    let stamp = path
        .as_ref()
        .and_then(|p| fs::metadata(p).ok())
        .map(|m| (m.modified().ok(), m.len()));
    if force || path != st.config_path || stamp != st.config_stamp {
        st.config = load_config_file(path.as_deref());
        st.config_path = path;
        st.config_stamp = stamp;
    }

    let theme_path = default_omarchy_theme_path(xdg_state_home.as_deref(), home.as_deref());
    let theme_mtime = theme_path
        .as_ref()
        .and_then(|p| fs::metadata(p).ok())
        .and_then(|m| m.modified().ok());
    if force || theme_path != st.omarchy_theme_path || theme_mtime != st.omarchy_theme_mtime {
        let parsed = theme_path
            .as_deref()
            .and_then(|p| read_bounded_regular_file(p, 1024 * 1024))
            .and_then(|raw| parse_omarchy_colors_with_mode(&raw));
        if let Some((palette, mode)) = parsed {
            st.omarchy_palette = Some(palette);
            st.omarchy_theme_mode = mode;
        } else {
            st.omarchy_palette = None;
            st.omarchy_theme_mode = None;
        }
        st.omarchy_theme_path = theme_path;
        st.omarchy_theme_mtime = theme_mtime;
    }
    st.cached_effective_config = Some(compute_effective_config(st));
    true
}

fn compute_effective_config(st: &RuntimeState) -> LumosConfig {
    let mut cfg = st.config.clone();
    apply_env_overrides(&mut cfg, |name| {
        CString::new(name).ok().and_then(|cs| shell_var(&cs))
    });
    if matches!(cfg.theme, ThemeMode::Auto | ThemeMode::Omarchy)
        && let Some(ref base) = st.omarchy_palette
    {
        cfg.apply_base_palette(base);
    }
    cfg
}

pub(super) fn refresh_effective_config(st: &mut RuntimeState) -> LumosConfig {
    let cfg = compute_effective_config(st);
    st.cached_effective_config = Some(cfg.clone());
    cfg
}

pub(super) fn effective_config(st: &RuntimeState) -> LumosConfig {
    if let Some(ref cached) = st.cached_effective_config {
        return cached.clone();
    }
    compute_effective_config(st)
}

pub(super) fn current_effective_config() -> LumosConfig {
    let st = lock_state();
    effective_config(&st)
}

pub(super) fn refresh_caches(sym: &Symbols, st: &mut RuntimeState, force_path: bool) {
    if reload_config(st, false) && st.attached {
        let cfg = effective_config(st);
        sync_readline_bindings(sym, st, &cfg, false);
    }
    apply_pending_catalog_load(st);
    if take_tree_cache_dirty() {
        spawn_catalog_cache_load(st);
    }

    apply_pending_path_scan(st);
    if st.all_commands.is_empty() {
        refresh_aliases_map(sym, st);
    }

    let path_raw = sym.get_var(c"PATH");
    maybe_spawn_path_scan(st, path_raw, force_path);

    let ls_raw = sym.get_var(c"LS_COLORS");
    if ls_raw != st.cached_ls_raw {
        st.ls_colors = LsColors::from_env_str(&ls_raw);
        st.cached_ls_raw = ls_raw;
    }
}

fn rebuild_all_commands(st: &mut RuntimeState) {
    let mut all_commands = st.path_bins.clone();
    for &builtin in BASH_BUILTINS {
        all_commands.insert(builtin.to_string());
    }
    for alias_name in st.aliases_map.keys() {
        all_commands.insert(alias_name.clone());
    }
    st.all_commands = all_commands;
}

fn apply_pending_path_scan(st: &mut RuntimeState) {
    let slot = PATH_SCAN_RESULT.get_or_init(|| Mutex::new(None));
    let Ok(mut guard) = slot.try_lock() else {
        return;
    };
    let Some(snapshot) = guard.take() else {
        return;
    };
    st.path_bins = snapshot.bins;
    st.cached_path_raw = snapshot.path_raw;
    if snapshot.is_final {
        st.cached_path_at = Some(Instant::now());
    }
    rebuild_all_commands(st);
}

fn publish_path_snapshot(snapshot: PathScanSnapshot) {
    let slot = PATH_SCAN_RESULT.get_or_init(|| Mutex::new(None));
    let mut guard = slot
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    *guard = Some(snapshot);
}

fn maybe_spawn_path_scan(st: &mut RuntimeState, path_raw: String, force: bool) {
    let path_changed = path_raw != st.path_scan_requested_raw;
    let expired = st
        .cached_path_at
        .is_some_and(|t| t.elapsed() > PATH_REFRESH_TTL);
    let never_started = st.path_scan_requested_raw.is_empty() && st.cached_path_at.is_none();
    let rescan_pending = PATH_SCAN_RESCAN_REQUESTED.load(Ordering::Acquire);
    if !(force || rescan_pending || path_changed || expired || never_started) {
        return;
    }
    if PATH_SCAN_ACTIVE
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        if force {
            PATH_SCAN_RESCAN_REQUESTED.store(true, Ordering::Release);
        }
        return;
    }
    PATH_SCAN_RESCAN_REQUESTED.store(false, Ordering::Release);
    st.path_scan_requested_raw.clone_from(&path_raw);

    let spawned = spawn_masked_thread("lumos-path-scan", move || {
        struct ActiveGuard;
        impl Drop for ActiveGuard {
            fn drop(&mut self) {
                PATH_SCAN_ACTIVE.store(false, Ordering::Release);
            }
        }
        let _guard = ActiveGuard;

        let (fast_dirs, slow_dirs) = split_unique_path_dirs(&path_raw);
        let cache_mutex = PATH_DIR_CACHE.get_or_init(|| Mutex::new(PathDirCache::new()));
        let mut cache = cache_mutex
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        let fast_bins = cache.scan_dirs(&fast_dirs);
        if slow_dirs.is_empty() {
            cache.retain_dirs(&fast_dirs);
            publish_path_snapshot(PathScanSnapshot {
                path_raw,
                bins: fast_bins,
                is_final: true,
            });
            return;
        }

        // Publish native Linux commands right away so highlighting and suggestions work
        // immediately while slow cross-boundary mounts (e.g. WSL `/mnt/c`) scan.
        publish_path_snapshot(PathScanSnapshot {
            path_raw: path_raw.clone(),
            bins: fast_bins.clone(),
            is_final: false,
        });

        let slow_bins = cache.scan_dirs(&slow_dirs);
        let mut all_bins = fast_bins;
        all_bins.extend(slow_bins);

        let mut active_dirs = fast_dirs;
        active_dirs.extend(slow_dirs);
        cache.retain_dirs(&active_dirs);

        publish_path_snapshot(PathScanSnapshot {
            path_raw,
            bins: all_bins,
            is_final: true,
        });
    });

    if spawned.is_err() {
        PATH_SCAN_ACTIVE.store(false, Ordering::Release);
    }
}

pub(super) fn refresh_aliases_map(sym: &Symbols, st: &mut RuntimeState) {
    let aliases_map = sym.collect_aliases_map();
    let aliases_changed = aliases_map != st.aliases_map;
    if aliases_changed || st.all_commands.is_empty() {
        st.aliases_map = aliases_map;
        rebuild_all_commands(st);

        if aliases_changed && st.attached {
            let cfg = effective_config(st);
            if cfg.history.enabled && cfg.history.expand_historical {
                let aliases_snapshot = st.aliases_map.clone();
                if let Some(ref mut db) = st.db {
                    if db.expand_all(&aliases_snapshot, &cfg).unwrap_or(0) > 0
                        && let Ok((hist, stats)) = db.load_hot_cache()
                    {
                        st.history = hist;
                        st.stats = stats;
                        st.invalidate_history_cache();
                    }
                } else if st.history.expand_all(&aliases_snapshot, &cfg) > 0 {
                    st.invalidate_history_cache();
                }
                st.expand_session_commands(&aliases_snapshot, &cfg);
            }
        }
    }
}

fn build_catalog_snapshot(state_dir: &Path) -> CatalogSnapshot {
    let mut seen: HashSet<String> = HashSet::new();
    let mut entries: Vec<(String, String)> = Vec::new();
    for (cmd, desc) in load_all_cached_tree_commands(state_dir) {
        if seen.insert(cmd.clone()) {
            entries.push((cmd, desc));
        }
    }
    let paths: Vec<String> = entries.iter().map(|(c, _)| c.clone()).collect();
    let tree_index = TreeIndex::from_command_paths(paths.iter().map(String::as_str));
    CatalogSnapshot {
        entries,
        paths,
        tree_index,
    }
}

pub(super) fn refresh_catalog_cache(st: &mut RuntimeState) {
    if let Some(state_dir) = st.state_dir.as_deref() {
        let snap = build_catalog_snapshot(state_dir);
        st.catalog_paths = snap.paths;
        st.tree_index = snap.tree_index;
        st.catalog_cache = snap.entries;
    } else {
        st.catalog_paths.clear();
        st.tree_index = TreeIndex::default();
        st.catalog_cache.clear();
    }
}

pub(super) fn spawn_catalog_cache_load(st: &RuntimeState) {
    let Some(state_dir) = st.state_dir.clone() else {
        return;
    };
    if CATALOG_LOAD_ACTIVE
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return;
    }
    let spawned = spawn_masked_thread("lumos-catalog", move || {
        struct ActiveGuard;
        impl Drop for ActiveGuard {
            fn drop(&mut self) {
                CATALOG_LOAD_ACTIVE.store(false, Ordering::Release);
            }
        }
        let _guard = ActiveGuard;
        let snap = build_catalog_snapshot(&state_dir);
        let slot = CATALOG_LOAD_RESULT.get_or_init(|| Mutex::new(None));
        let mut guard = slot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = Some(snap);
    });
    if spawned.is_err() {
        CATALOG_LOAD_ACTIVE.store(false, Ordering::Release);
    }
}

fn apply_pending_catalog_load(st: &mut RuntimeState) {
    let slot = CATALOG_LOAD_RESULT.get_or_init(|| Mutex::new(None));
    let Ok(mut guard) = slot.try_lock() else {
        return;
    };
    let Some(snap) = guard.take() else {
        return;
    };
    st.catalog_paths = snap.paths;
    st.tree_index = snap.tree_index;
    st.catalog_cache = snap.entries;
}

/// Trigger a safe, non-blocking background `--help` probe once per session when the user types
/// `<cmd> ` for an external `$PATH` binary whose subcommand tree isn't cached yet.
pub(super) fn maybe_trigger_background_probe(st: &mut RuntimeState, line: &str) {
    let parsed = crate::shell::parse(line);
    let Some(seg) = parsed.last_segment() else {
        return;
    };
    let Some(cmd) = &seg.command else {
        return;
    };
    // Wait until whitespace or arguments follow the command token.
    if line.len() <= cmd.range.end {
        return;
    }
    let Some(resolved_cmd) = crate::shell::resolve_command(seg, &st.aliases_map) else {
        return;
    };
    let resolved = resolved_cmd.resolved.as_str();
    if resolved.is_empty()
        || !st.path_bins.contains(resolved)
        || st.probed_commands.contains(resolved)
    {
        return;
    }
    let path_raw = if st.cached_path_raw.is_empty() {
        st.path_scan_requested_raw.as_str()
    } else {
        st.cached_path_raw.as_str()
    };
    if let Some(state_dir) = st.state_dir.as_deref()
        && maybe_spawn_background_probe(resolved, path_raw, state_dir)
    {
        st.probed_commands.insert(resolved.to_string());
    }
}

/// Ensure `st.history_lines_cache` is up to date (oldest-to-newest) strictly from in-memory
/// state without touching SQLite or disk on the keystroke path.
pub(super) fn ensure_history_lines_cache(sym: &Symbols, st: &mut RuntimeState, cfg: &LumosConfig) {
    if cfg.history.enabled && !st.history.is_empty() {
        if st.history_cache_dirty || st.history_lines_cache.is_empty() {
            st.history_lines_cache = st
                .history
                .entries_newest_first()
                .into_iter()
                .rev()
                .map(|e| e.cmd.clone())
                .collect();
            st.history_cache_dirty = false;
        }
        return;
    }
    let raw_history = sym.collect_history();
    st.history_lines_cache = if cfg.history.scrub_secrets {
        raw_history
            .into_iter()
            .filter(|line| !contains_secret(line))
            .collect()
    } else {
        raw_history
    };
    st.history_cache_dirty = true;
}

pub(super) struct LiveEnv<'a> {
    pub(super) sym: &'a Symbols,
    pub(super) path_bins: &'a HashSet<String>,
    pub(super) aliases: &'a HashMap<String, String>,
    pub(super) ls_colors: &'a LsColors,
    pub(super) stats: Option<&'a StatsStore>,
    pub(super) trees: Option<&'a TreeIndex>,
    pub(super) cwd: Option<&'a Path>,
    pub(super) home: Option<String>,
    pub(super) path_style_cache: Option<RefCell<&'a mut HashMap<String, Option<String>>>>,
    pub(super) local_subcmds_cache: Option<RefCell<&'a mut HashMap<String, Vec<String>>>>,
}

impl HighlightEnv for LiveEnv<'_> {
    fn is_valid_command(&self, word: &str) -> bool {
        self.classify_command(word) != CommandKind::Invalid
    }

    fn classify_command(&self, word: &str) -> CommandKind {
        if word.is_empty() {
            return CommandKind::Invalid;
        }
        if word.contains('/') {
            if is_slow_fs_path(word, self.cwd, self.home.as_deref()) {
                return CommandKind::External;
            }
            let expanded = if let Some(rest) = word.strip_prefix("~/")
                && let Some(h) = &self.home
            {
                PathBuf::from(h).join(rest)
            } else {
                PathBuf::from(word)
            };
            if let Ok(meta) = fs::metadata(&expanded) {
                use std::os::unix::fs::PermissionsExt;
                if meta.is_file() && (meta.permissions().mode() & 0o111 != 0) {
                    return CommandKind::External;
                }
            }
            return CommandKind::Invalid;
        }
        if self.aliases.contains_key(word) {
            return CommandKind::Alias;
        }
        if let Ok(cword) = CString::new(word) {
            if self.sym.has_alias(&cword) {
                return CommandKind::Alias;
            }
            if self.sym.has_function(&cword) {
                return CommandKind::Function;
            }
            if self.sym.has_builtin(&cword) {
                return CommandKind::Builtin;
            }
        }
        if self.path_bins.contains(word) {
            return CommandKind::External;
        }
        CommandKind::Invalid
    }

    fn resolve_alias(&self, word: &str) -> Option<&str> {
        self.aliases.get(word).map(String::as_str)
    }

    fn is_subcommand(&self, resolved_cmd: &str, word: &str) -> bool {
        if self
            .trees
            .is_some_and(|t| t.subcommands(resolved_cmd).iter().any(|s| s == word))
        {
            return true;
        }
        if let Some(dir) = self.cwd
            && matches!(resolved_cmd, "just" | "make")
            && !is_slow_path_dir(dir)
        {
            if let Some(ref cache_cell) = self.local_subcmds_cache {
                let mut cache = cache_cell.borrow_mut();
                let list = cache
                    .entry(resolved_cmd.to_string())
                    .or_insert_with(|| dynamic_local_subcommands(resolved_cmd, dir));
                if list.iter().any(|s| s == word) {
                    return true;
                }
            } else if dynamic_local_subcommands(resolved_cmd, dir)
                .iter()
                .any(|s| s == word)
            {
                return true;
            }
        }
        // Recognize `<cmd>-<word>` plugin executables on $PATH (e.g. `cargo-nextest`, `git-lfs`).
        if self.path_bins.contains(&format!("{resolved_cmd}-{word}")) {
            return true;
        }
        self.stats
            .is_some_and(|stats| stats.has_subcommand(resolved_cmd, word))
    }

    fn has_subcommand_vocabulary(&self, resolved_cmd: &str) -> bool {
        if self
            .trees
            .is_some_and(|t| !t.subcommands(resolved_cmd).is_empty())
        {
            return true;
        }
        if let Some(dir) = self.cwd
            && matches!(resolved_cmd, "just" | "make")
            && !is_slow_path_dir(dir)
        {
            if let Some(ref cache_cell) = self.local_subcmds_cache {
                let mut cache = cache_cell.borrow_mut();
                let list = cache
                    .entry(resolved_cmd.to_string())
                    .or_insert_with(|| dynamic_local_subcommands(resolved_cmd, dir));
                if !list.is_empty() {
                    return true;
                }
            } else if !dynamic_local_subcommands(resolved_cmd, dir).is_empty() {
                return true;
            }
        }
        false
    }

    fn is_subcommand_prefix(&self, resolved_cmd: &str, prefix: &str) -> bool {
        if self.trees.is_some_and(|t| {
            t.subcommands(resolved_cmd)
                .iter()
                .any(|s| s.starts_with(prefix))
        }) {
            return true;
        }
        if let Some(dir) = self.cwd
            && matches!(resolved_cmd, "just" | "make")
            && !is_slow_path_dir(dir)
        {
            if let Some(ref cache_cell) = self.local_subcmds_cache {
                let mut cache = cache_cell.borrow_mut();
                let list = cache
                    .entry(resolved_cmd.to_string())
                    .or_insert_with(|| dynamic_local_subcommands(resolved_cmd, dir));
                if list.iter().any(|s| s.starts_with(prefix)) {
                    return true;
                }
            } else if dynamic_local_subcommands(resolved_cmd, dir)
                .iter()
                .any(|s| s.starts_with(prefix))
            {
                return true;
            }
        }
        if self.stats.is_some_and(|stats| {
            stats
                .learned_subcommands(resolved_cmd)
                .iter()
                .any(|s| s.starts_with(prefix))
        }) {
            return true;
        }
        let plugin_prefix = format!("{resolved_cmd}-{prefix}");
        self.path_bins.iter().any(|b| b.starts_with(&plugin_prefix))
    }

    fn is_nested_subcommand(&self, resolved_cmd: &str, sub: &str, word: &str) -> bool {
        self.trees.is_some_and(|t| {
            t.nested_subcommands(resolved_cmd, sub)
                .iter()
                .any(|s| s == word)
        }) || self
            .stats
            .is_some_and(|stats| stats.has_nested_subcommand(resolved_cmd, sub, word))
    }

    fn has_nested_subcommand_vocabulary(&self, resolved_cmd: &str, sub: &str) -> bool {
        self.trees
            .is_some_and(|t| !t.nested_subcommands(resolved_cmd, sub).is_empty())
    }

    fn is_nested_subcommand_prefix(&self, resolved_cmd: &str, sub: &str, prefix: &str) -> bool {
        self.trees.is_some_and(|t| {
            t.nested_subcommands(resolved_cmd, sub)
                .iter()
                .any(|s| s.starts_with(prefix))
        }) || self.stats.is_some_and(|stats| {
            stats
                .learned_nested_subcommands(resolved_cmd, sub)
                .iter()
                .any(|s| s.starts_with(prefix))
        })
    }

    fn classify_path(&self, word: &str) -> Option<String> {
        if is_slow_fs_path(word, self.cwd, self.home.as_deref()) {
            return None;
        }
        if let Some(ref cache_cell) = self.path_style_cache {
            let mut cache = cache_cell.borrow_mut();
            if let Some(cached) = cache.get(word) {
                return cached.clone();
            }
            let style = self.ls_colors.style_for_fs_path(word, self.home.as_deref());
            cache.insert(word.to_string(), style.clone());
            return style;
        }
        self.ls_colors.style_for_fs_path(word, self.home.as_deref())
    }
}
