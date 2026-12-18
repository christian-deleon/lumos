//! Safe Bash builtin subcommand handlers: `init`, `reload`, `status`, `doctor`, `config`, `import-history`, `dedup-history`.

use std::collections::HashMap;
use std::ffi::c_int;
use std::fs;
use std::path::PathBuf;

use crate::config::schema::{
    find_missing_options, format_config_diff, render_default_config, sync_config_toml,
};
use crate::config::{LumosConfig, default_config_path, read_bounded_regular_file};
use crate::db::{
    MigrationSources, StateDb, default_db_path, default_state_dir, generate_session_id,
};
use crate::fs_util::{atomic_write_config_preserving_symlink, should_persist_state};
use crate::history::{HistoryStore, dedup_history_file};
use crate::keybindings::resolve_bindings;
use crate::stats::{StatsStore, now_epoch};

use super::keys::{restore_all_readline_bindings, sync_readline_bindings};
use super::pickers::on_display_matches;
use super::redisplay::on_redisplay;
use super::state::{
    RuntimeState, effective_config, lock_state, refresh_caches, reload_config, set_attached,
    spawn_catalog_cache_load, sync_hot_cache_from_db,
};
use super::symbols::{
    EXECUTION_FAILURE, EXECUTION_SUCCESS, Symbols, current_hostname, is_effective_root,
    is_interactive_tty, no_color_enabled, pin_self_dso, shell_var, symbols, term_is_dumb,
};

pub(super) fn dispatch_subcommand(args: &[String]) -> c_int {
    match args.first().map(String::as_str) {
        None | Some("init") => cmd_init(),
        Some("reload") => cmd_reload(),
        Some("status") => cmd_status(),
        Some("doctor") => cmd_doctor(),
        Some("config") => cmd_config(args.get(1).map(String::as_str)),
        Some("import-history") => cmd_import_history(args.get(1).map(String::as_str)),
        Some("dedup-history") => cmd_dedup_history(args.get(1).map(String::as_str)),
        Some(other) => {
            eprintln!(
                "lumos: unknown subcommand '{other}' (expected: init, reload, status, doctor, config, import-history, dedup-history)"
            );
            EXECUTION_FAILURE
        }
    }
}

fn cmd_init() -> c_int {
    if term_is_dumb() || !is_interactive_tty() {
        return EXECUTION_SUCCESS;
    }
    let Some(sym) = symbols() else {
        return EXECUTION_FAILURE;
    };

    let mut st = lock_state();
    reload_config(&mut st, true);
    let cfg = effective_config(&st);

    sym.ensure_readline_initialized();
    pin_self_dso();
    sym.install_hooks(on_redisplay, on_display_matches);
    sync_readline_bindings(sym, &mut st, &cfg, true);

    refresh_caches(sym, &mut st, true);
    init_stats_and_history(sym, &mut st, &cfg);
    spawn_catalog_cache_load(&st);

    st.attached = true;
    set_attached(true);
    EXECUTION_SUCCESS
}

pub(super) fn unload_lumos() {
    set_attached(false);
    let Some(sym) = symbols() else {
        return;
    };
    sym.uninstall_hooks();
    let mut st = lock_state();
    restore_all_readline_bindings(sym, &mut st);
    st.clear_suggestions();
    st.empty_prompt_prediction = None;
    st.attached = false;
}

#[allow(clippy::too_many_lines)]
fn init_stats_and_history(sym: &Symbols, st: &mut RuntimeState, cfg: &LumosConfig) {
    let lumos_state_dir = shell_var(c"LUMOS_STATE_DIR");
    let xdg_state_home = shell_var(c"XDG_STATE_HOME");
    let home = shell_var(c"HOME");

    if st.session_id.is_empty() {
        st.session_id = generate_session_id();
    }
    st.hostname = current_hostname();

    let is_root = is_effective_root();
    let state_dir = default_state_dir(
        lumos_state_dir.as_deref(),
        xdg_state_home.as_deref(),
        home.as_deref(),
    );
    let can_persist = state_dir
        .as_deref()
        .is_some_and(|dir| should_persist_state(dir, is_root));
    st.state_dir = can_persist.then(|| state_dir.clone()).flatten();

    let histfile_path = shell_var(c"HISTFILE").map(PathBuf::from).or_else(|| {
        home.as_deref()
            .map(|h| PathBuf::from(h).join(".bash_history"))
    });
    let histcontrol = shell_var(c"HISTCONTROL").unwrap_or_default();
    let histignore = shell_var(c"HISTIGNORE").unwrap_or_default();

    let db_path = default_db_path(
        lumos_state_dir.as_deref(),
        xdg_state_home.as_deref(),
        home.as_deref(),
    );

    if can_persist
        && (cfg.history.enabled || cfg.features.frecency)
        && let Some(ref path) = db_path
        && let Ok(mut db) = StateDb::open(path)
    {
        let legacy_history_tsv = state_dir.as_ref().map(|d| d.join("history.tsv"));
        let legacy_stats_tsv = state_dir.as_ref().map(|d| d.join("stats.tsv"));
        let mem_hist = sym.collect_history_with_timestamps();
        let sources = MigrationSources {
            legacy_history_tsv: legacy_history_tsv.as_deref(),
            legacy_stats_tsv: legacy_stats_tsv.as_deref(),
            bash_history_file: histfile_path.as_deref(),
            mem_history: &mem_hist,
            aliases: &st.aliases_map,
            cfg,
            histcontrol: &histcontrol,
            histignore: &histignore,
            now: now_epoch(),
        };
        let _ = db.migrate_legacy_if_needed(&sources);

        if cfg.history.enabled && cfg.history.expand_historical {
            let fp = expansion_fingerprint(&st.aliases_map, cfg);
            let unchanged = db
                .get_meta("expand_fp")
                .ok()
                .flatten()
                .is_some_and(|saved| saved == fp);
            if !unchanged && db.expand_all(&st.aliases_map, cfg).is_ok() {
                let _ = db.set_meta("expand_fp", &fp);
            }
        }

        if let Ok((hist, stats)) = db.load_hot_cache() {
            st.history = hist;
            st.stats = stats;
        }
        st.stats_seeded = st.stats.total_entries() > 0;
        st.db = Some(db);
        st.db_path = Some(path.clone());
        st.synced_this_prompt = true;
        st.invalidate_history_cache();
    } else {
        st.db = None;
        st.db_path = None;
        st.history = HistoryStore::new();
        st.stats = StatsStore::new();
        st.stats_seeded = false;
        st.synced_this_prompt = true;
        st.invalidate_history_cache();
    }

    if cfg.history.dedup_bash_histfile
        && let Some(ref hf) = histfile_path
    {
        let _ = dedup_history_file(hf, &histignore, false);
    }
}

fn expansion_fingerprint(aliases: &HashMap<String, String>, cfg: &LumosConfig) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let mut feed = |bytes: &[u8]| {
        for &b in bytes {
            hash ^= u64::from(b);
            hash = hash.wrapping_mul(0x0100_0000_01b3);
        }
        hash ^= 0xff;
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    };
    feed(&[
        u8::from(cfg.alias_expand.enabled),
        u8::from(cfg.alias_expand.skip_self_wrapping),
        u8::from(cfg.dot_expand.enabled),
    ]);
    let mut ignore_sorted: Vec<&str> = cfg.alias_expand.ignore.iter().map(String::as_str).collect();
    ignore_sorted.sort_unstable();
    for item in ignore_sorted {
        feed(item.as_bytes());
    }
    let mut abbrs: Vec<(&str, &str)> = cfg
        .abbreviations
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    abbrs.sort_unstable();
    for (k, v) in abbrs {
        feed(k.as_bytes());
        feed(v.as_bytes());
    }
    let mut alias_pairs: Vec<(&str, &str)> = aliases
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    alias_pairs.sort_unstable();
    for (k, v) in alias_pairs {
        feed(k.as_bytes());
        feed(v.as_bytes());
    }
    format!("{hash:016x}")
}

fn cmd_reload() -> c_int {
    let warnings = {
        let mut st = lock_state();
        reload_config(&mut st, true);
        let cfg = effective_config(&st);
        if let Some(sym) = symbols() {
            if st.attached {
                sync_readline_bindings(sym, &mut st, &cfg, true);
            }
            refresh_caches(sym, &mut st, true);
        }
        sync_hot_cache_from_db(&mut st);
        if cfg.history.enabled && cfg.history.expand_historical {
            let aliases_snapshot = st.aliases_map.clone();
            if let Some(ref mut db) = st.db
                && db.expand_all(&aliases_snapshot, &cfg).unwrap_or(0) > 0
                && let Ok((hist, stats)) = db.load_hot_cache()
            {
                st.history = hist;
                st.stats = stats;
                st.invalidate_history_cache();
            }
            st.expand_session_commands(&aliases_snapshot, &cfg);
        }
        if st.attached {
            st.bindings.all_warnings()
        } else {
            resolve_bindings(&cfg.keybindings, &cfg.features).warnings
        }
    };
    for warning in warnings {
        eprintln!("lumos: warning: {warning}");
    }
    EXECUTION_SUCCESS
}

fn cmd_status() -> c_int {
    let (attached, stats_count, history_count, cfg, cfg_path) = {
        let mut st = lock_state();
        reload_config(&mut st, false);
        let cfg = effective_config(&st);
        sync_hot_cache_from_db(&mut st);
        let path_str = st
            .config_path
            .as_ref()
            .filter(|p| p.exists())
            .map_or_else(|| "default".to_string(), |p| p.display().to_string());
        (
            st.attached,
            st.stats.total_entries(),
            st.history.len(),
            cfg,
            path_str,
        )
    };
    let sym_ok = symbols().is_some();
    println!(
        "lumos {} (symbols={}, attached={}, config={}, ghost={}, failure_ranking={}, gate_destructive={}, predict_next={}, fuzzy={}, typo_fix={}, smart_enter={}, history_picker={}, history={}, frecency={}, stats={}, highlight={}, tab_picker={}, subcommand_tree={}, alias_tip={}, alias_expand={}, alias_preview={}, dot_expand={}, abbrs={})",
        env!("CARGO_PKG_VERSION"),
        sym_ok,
        attached,
        cfg_path,
        cfg.features.suggest,
        cfg.suggest.failure_ranking,
        cfg.suggest.gate_destructive,
        cfg.features.predict_next,
        cfg.features.fuzzy_suggest,
        cfg.features.typo_fix,
        cfg.features.smart_enter,
        cfg.features.history_picker,
        history_count,
        cfg.features.frecency,
        stats_count,
        cfg.features.highlight,
        cfg.features.tab_picker,
        cfg.features.subcommand_tree,
        cfg.features.alias_remind,
        cfg.alias_expand.enabled,
        cfg.alias_expand.preview,
        cfg.dot_expand.enabled,
        cfg.abbreviations.len(),
    );
    EXECUTION_SUCCESS
}

fn cmd_doctor() -> c_int {
    let bash_ver = shell_var(c"BASH_VERSION").unwrap_or_else(|| "unknown".to_string());
    let term = shell_var(c"TERM").unwrap_or_else(|| "unset".to_string());
    let no_color = no_color_enabled();
    let tty = is_interactive_tty();
    let sym_opt = symbols();
    let rl_ver = sym_opt
        .and_then(Symbols::readline_version)
        .unwrap_or_else(|| "unknown".to_string());
    let hook_ok = sym_opt.is_some_and(|s| s.is_redisplay_hook_active(on_redisplay));

    let (attached, cfg_path_opt, db_path, theme_info, kb_warnings) = {
        let mut st = lock_state();
        reload_config(&mut st, false);
        let cfg = effective_config(&st);
        if st.attached
            && let Some(sym) = symbols()
        {
            sync_readline_bindings(sym, &mut st, &cfg, false);
        }
        let kb_warnings = if st.attached {
            st.bindings.all_warnings()
        } else {
            resolve_bindings(&cfg.keybindings, &cfg.features).warnings
        };
        let theme_info = match (&st.omarchy_theme_path, &st.omarchy_theme_mode) {
            (Some(p), Some(m)) => format!("{:?} (omarchy {m}: {})", cfg.theme, p.display()),
            (Some(p), None) => format!("{:?} (omarchy: {})", cfg.theme, p.display()),
            (None, _) => format!("{:?} (ansi defaults)", cfg.theme),
        };
        (
            st.attached,
            st.config_path.clone(),
            st.db_path
                .as_ref()
                .map_or_else(|| "none".to_string(), |p| p.display().to_string()),
            theme_info,
            kb_warnings,
        )
    };
    let cfg_path = cfg_path_opt
        .as_ref()
        .map_or_else(|| "none".to_string(), |p| p.display().to_string());

    println!("lumos doctor ({})", env!("CARGO_PKG_VERSION"));
    println!("  bash:            {bash_ver}");
    println!("  readline:        {rl_ver}");
    println!("  term:            {term} (tty={tty}, no_color={no_color})");
    println!("  theme:           {theme_info}");
    println!("  symbols:         {}", sym_opt.is_some());
    println!("  attached:        {attached} (redisplay_hook_intact={hook_ok})");
    println!("  config:          {cfg_path}");
    if let Some(ref path) = cfg_path_opt
        && path.exists()
        && let Some(raw) = read_bounded_regular_file(path, 1024 * 1024)
    {
        match find_missing_options(&raw) {
            Ok(missing) if !missing.is_empty() => {
                println!(
                    "  config_updates:  {} option(s) not in config.toml (run 'lumos config diff' or 'lumos config sync')",
                    missing.len()
                );
            }
            Err(err) => {
                println!("  config_warning:  {err}");
            }
            Ok(_) => {}
        }
    }
    for warning in &kb_warnings {
        println!("  keybindings_warning: {warning}");
    }
    println!("  state_db:        {db_path}");
    if attached && !hook_ok {
        println!(
            "  warning:         rl_redisplay_function was overwritten after `lumos init` (load Lumos at the end of ~/.bashrc)"
        );
    }
    EXECUTION_SUCCESS
}

fn resolve_config_path() -> Option<PathBuf> {
    let lumos_config = shell_var(c"LUMOS_CONFIG");
    let xdg_config_home = shell_var(c"XDG_CONFIG_HOME");
    let home = shell_var(c"HOME");
    default_config_path(
        lumos_config.as_deref(),
        xdg_config_home.as_deref(),
        home.as_deref(),
    )
}

fn cmd_config(action: Option<&str>) -> c_int {
    match action {
        Some("default") => {
            print!("{}", render_default_config());
            EXECUTION_SUCCESS
        }
        Some("diff") => cmd_config_diff(),
        Some("sync") => cmd_config_sync(),
        None | Some("help" | "-h" | "--help") => {
            println!("usage: lumos config <default|diff|sync>");
            EXECUTION_SUCCESS
        }
        Some(other) => {
            eprintln!("lumos: unknown config subcommand '{other}' (expected: default, diff, sync)");
            EXECUTION_FAILURE
        }
    }
}

fn cmd_config_diff() -> c_int {
    let Some(path) = resolve_config_path() else {
        eprintln!("lumos: could not resolve config.toml path");
        return EXECUTION_FAILURE;
    };
    if !path.exists() {
        println!(
            "lumos: no config file at {} (using all defaults)",
            path.display()
        );
        println!(
            "run 'lumos config default' to view defaults or 'lumos config sync' to create one"
        );
        return EXECUTION_SUCCESS;
    }
    let Some(raw) = read_bounded_regular_file(&path, 1024 * 1024) else {
        eprintln!("lumos: could not read {}", path.display());
        return EXECUTION_FAILURE;
    };
    match find_missing_options(&raw) {
        Ok(missing) if missing.is_empty() => {
            println!("lumos: config is up to date ({})", path.display());
            EXECUTION_SUCCESS
        }
        Ok(missing) => {
            println!(
                "lumos: {} option(s) not in {}:",
                missing.len(),
                path.display()
            );
            print!("{}", format_config_diff(&missing));
            EXECUTION_SUCCESS
        }
        Err(err) => {
            eprintln!("lumos: {}: {err}", path.display());
            EXECUTION_FAILURE
        }
    }
}

fn cmd_config_sync() -> c_int {
    let Some(path) = resolve_config_path() else {
        eprintln!("lumos: could not resolve config.toml path");
        return EXECUTION_FAILURE;
    };
    if path.exists() {
        let Some(raw) = read_bounded_regular_file(&path, 1024 * 1024) else {
            eprintln!("lumos: could not read {}", path.display());
            return EXECUTION_FAILURE;
        };
        let res = match sync_config_toml(&raw) {
            Ok(res) => res,
            Err(err) => {
                eprintln!("lumos: {}: {err}", path.display());
                return EXECUTION_FAILURE;
            }
        };
        if res.added.is_empty() {
            println!("lumos: config is already up to date ({})", path.display());
            return EXECUTION_SUCCESS;
        }
        match atomic_write_config_preserving_symlink(&path, res.content.as_bytes(), "config-sync") {
            Ok(written) => {
                let mut st = lock_state();
                reload_config(&mut st, true);
                if st.attached
                    && let Some(sym) = symbols()
                {
                    let cfg = effective_config(&st);
                    sync_readline_bindings(sym, &mut st, &cfg, false);
                }
                println!(
                    "lumos: added {} commented option(s) to {}",
                    res.added.len(),
                    written.display()
                );
                EXECUTION_SUCCESS
            }
            Err(err) => {
                eprintln!("lumos: could not write {}: {err}", path.display());
                EXECUTION_FAILURE
            }
        }
    } else {
        let content = render_default_config();
        match atomic_write_config_preserving_symlink(&path, content.as_bytes(), "config-sync") {
            Ok(written) => {
                let mut st = lock_state();
                reload_config(&mut st, true);
                if st.attached
                    && let Some(sym) = symbols()
                {
                    let cfg = effective_config(&st);
                    sync_readline_bindings(sym, &mut st, &cfg, false);
                }
                println!(
                    "lumos: created {} with commented defaults",
                    written.display()
                );
                EXECUTION_SUCCESS
            }
            Err(err) => {
                eprintln!("lumos: could not write {}: {err}", path.display());
                EXECUTION_FAILURE
            }
        }
    }
}

fn cmd_import_history(explicit_path: Option<&str>) -> c_int {
    let Some(sym) = symbols() else {
        return EXECUTION_FAILURE;
    };
    let home = shell_var(c"HOME");
    let source_path = explicit_path
        .map(PathBuf::from)
        .or_else(|| shell_var(c"HISTFILE").map(PathBuf::from))
        .or_else(|| {
            home.as_deref()
                .map(|h| PathBuf::from(h).join(".bash_history"))
        });
    let Some(src) = source_path else {
        eprintln!("lumos: could not resolve source history path");
        return EXECUTION_FAILURE;
    };
    let Ok(bytes) = fs::read(&src) else {
        eprintln!("lumos: could not read {}", src.display());
        return EXECUTION_FAILURE;
    };
    let raw = String::from_utf8_lossy(&bytes);
    let histcontrol = shell_var(c"HISTCONTROL").unwrap_or_default();
    let histignore = shell_var(c"HISTIGNORE").unwrap_or_default();
    let live_aliases = sym.collect_aliases_map();
    let is_root = is_effective_root();

    let (added, total) = {
        let mut st = lock_state();
        reload_config(&mut st, false);
        let cfg = effective_config(&st);
        if st.db.is_none() {
            let lumos_state_dir = shell_var(c"LUMOS_STATE_DIR");
            let xdg_state_home = shell_var(c"XDG_STATE_HOME");
            let path = default_db_path(
                lumos_state_dir.as_deref(),
                xdg_state_home.as_deref(),
                home.as_deref(),
            )
            .filter(|p| {
                p.parent()
                    .is_some_and(|dir| should_persist_state(dir, is_root))
            });
            if let Some(ref p) = path
                && let Ok(db) = StateDb::open(p)
            {
                st.db = Some(db);
                st.db_path = Some(p.clone());
            }
        }
        let Some(ref mut db) = st.db else {
            eprintln!("lumos: refusing to persist history store in current state directory");
            return EXECUTION_FAILURE;
        };
        let added =
            match db.import_bash_history_text(&raw, &live_aliases, &cfg, &histcontrol, &histignore)
            {
                Ok(n) => n,
                Err(err) => {
                    eprintln!("lumos: failed to import into lumos.db: {err}");
                    return EXECUTION_FAILURE;
                }
            };
        if cfg.history.expand_historical {
            let _ = db.expand_all(&live_aliases, &cfg);
        }
        if let Ok((hist, stats)) = db.load_hot_cache() {
            st.history = hist;
            st.stats = stats;
        }
        st.invalidate_history_cache();
        (added, st.history.len())
    };
    println!(
        "lumos: imported {added} new entries from {} ({total} total in history store)",
        src.display()
    );
    EXECUTION_SUCCESS
}

fn cmd_dedup_history(explicit_path: Option<&str>) -> c_int {
    let path = explicit_path
        .map(PathBuf::from)
        .or_else(|| shell_var(c"HISTFILE").map(PathBuf::from))
        .or_else(|| shell_var(c"HOME").map(|h| PathBuf::from(h).join(".bash_history")));
    let Some(hist_path) = path else {
        return EXECUTION_SUCCESS;
    };
    let histignore = shell_var(c"HISTIGNORE").unwrap_or_default();
    let force = explicit_path.is_some();
    match dedup_history_file(&hist_path, &histignore, force) {
        Ok(_) => EXECUTION_SUCCESS,
        Err(_) => EXECUTION_FAILURE,
    }
}
