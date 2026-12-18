//! Readline `rl_redisplay_function` hook: live syntax highlighting and ghost/fuzzy preview.

#![allow(unsafe_code)]

use std::cell::RefCell;
use std::ffi::{CStr, CString};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};

use crate::config::LumosConfig;
use crate::expand::preview_alias_expand;
use crate::highlight::highlight_line;
use crate::keybindings::KeyAction;
use crate::render::{
    FrameParams, MultilineHint, compose_frame, has_terminal_control_chars, multiline_prompt,
    prompt_last_line_cols, sanitize_for_terminal,
};
use crate::stats::now_epoch;
use crate::suggest::{
    FuzzySuggestContext, PredictContext, SuggestContext, predict_next_command, suggest_fuzzy,
    suggest_ghost, suggestion_start,
};
use crate::typo::{TypoContext, suggest_typo_fix};

use super::keys::sync_readline_bindings;
use super::state::{
    LiveEnv, MultilinePrompt, RuntimeState, effective_config, ensure_history_lines_cache,
    is_attached, lock_state, maybe_trigger_background_probe, refresh_aliases_map, refresh_caches,
    refresh_effective_config, reload_config, sync_hot_cache_from_db, sync_scoped_suggest_cache,
    try_lock_state,
};
use super::symbols::{
    PromptSwap, RL_STATE_ISEARCH, RL_STATE_MOREINPUT, RL_STATE_NSEARCH, RL_STATE_NUMERICARG,
    RL_STATE_READSTR, RL_STATE_REDISPLAYING, RL_STATE_SEARCH, RL_STATE_SIGHANDLER,
    RL_STATE_VIMOTION, Symbols, has_pending_input, is_effective_root, no_color_enabled, shell_var,
    symbols, term_is_dumb, term_is_linux,
};

static IN_SIGWINCH_REDISPLAY: AtomicBool = AtomicBool::new(false);
/// Cursor row within Readline's display after the last redraw. `rl_resize_terminal` zeroes
/// Readline's own copy before calling a custom redisplay function, so a resize redraw needs this
/// to find the first row again.
static LAST_CURSOR_ROW: AtomicI32 = AtomicI32::new(0);

struct SigwinchGuard;

impl Drop for SigwinchGuard {
    fn drop(&mut self) {
        IN_SIGWINCH_REDISPLAY.store(false, Ordering::SeqCst);
    }
}

pub(super) fn suppress_ghost_and_redisplay() {
    {
        let mut st = lock_state();
        st.suppress_ghost = true;
    }
    unsafe { on_redisplay() };
    {
        let mut st = lock_state();
        st.suppress_ghost = false;
    }
}

pub(super) unsafe extern "C" fn on_redisplay() {
    let _ = catch_unwind(AssertUnwindSafe(|| unsafe {
        let Some(sym) = symbols() else {
            return;
        };
        if !is_attached() || term_is_dumb() {
            (sym.rl_redisplay)();
            return;
        }
        let use_sync = !term_is_linux();
        let outstream = *sym.rl_outstream;
        let in_sigwinch = IN_SIGWINCH_REDISPLAY.load(Ordering::SeqCst);

        // Readline's `rl_resize_terminal` skips `_rl_redisplay_after_sigwinch` whenever
        // `rl_redisplay_function != rl_redisplay`, jumping straight to
        // `rl_forced_update_display`. Without `_rl_redisplay_after_sigwinch`, Readline
        // neither clears the current line nor strips multi-line prompt prefixes (such as
        // Starship's leading newline), duplicating the prompt on every SIGWINCH.
        if !in_sigwinch
            && is_sigwinch_redisplay(sym)
            && let Some(after_sigwinch) = sym.rl_redisplay_after_sigwinch
        {
            IN_SIGWINCH_REDISPLAY.store(true, Ordering::SeqCst);
            let _guard = SigwinchGuard;
            if use_sync && !outstream.is_null() {
                let _ = libc::fwrite(c"\x1b[?2026h".as_ptr().cast(), 1, 8, outstream);
            }
            let row = LAST_CURSOR_ROW.load(Ordering::SeqCst);
            if row > 0 && !outstream.is_null() {
                let up = format!("\x1b[{row}A\r\x1b[J");
                let _ = libc::fwrite(up.as_ptr().cast(), 1, up.len(), outstream);
            }
            after_sigwinch();
            record_cursor_row(sym);
            if !outstream.is_null() {
                if use_sync {
                    let _ = libc::fwrite(c"\x1b[?2026l".as_ptr().cast(), 1, 8, outstream);
                }
                let _ = libc::fflush(outstream);
            }
            return;
        }

        if !in_sigwinch && should_overpaint(sym, false) {
            maybe_finalize_before_prompt(sym, outstream);
        }

        if use_sync && !in_sigwinch && !outstream.is_null() {
            let _ = libc::fwrite(c"\x1b[?2026h".as_ptr().cast(), 1, 8, outstream);
        }

        if !in_sigwinch && should_overpaint(sym, false) {
            sync_multiline_prompt(sym, outstream);
        }

        (sym.rl_redisplay)();

        if should_overpaint(sym, in_sigwinch)
            && let Some((line, cursor_byte)) = sym.current_buffer()
        {
            paint_overlay(sym, outstream, &line, cursor_byte);
        }
        record_cursor_row(sym);

        if !outstream.is_null() && !in_sigwinch {
            if use_sync {
                let _ = libc::fwrite(c"\x1b[?2026l".as_ptr().cast(), 1, 8, outstream);
            }
            let _ = libc::fflush(outstream);
        }
    }));
}

fn record_cursor_row(sym: &Symbols) {
    if let Some(ptr) = sym.rl_last_v_pos {
        LAST_CURSOR_ROW.store(unsafe { *ptr }, Ordering::SeqCst);
    }
}

/// Drop the key hints from the multi-line prompt before the command runs, so the scrollback keeps
/// the aligned layout without them.
pub(super) fn end_multiline_hints() {
    if let Some(mp) = lock_state().multiline_prompt.as_mut() {
        mp.hints = false;
    }
}

/// While the buffer spans several lines, give Readline a prompt that ends with a newline (key
/// hints on the prompt row) so every buffer line starts at column 0; restore the original prompt
/// once the buffer is back to one line. Must run before `rl_redisplay`, while Readline's record of
/// the screen still matches what is drawn.
unsafe fn sync_multiline_prompt(sym: &Symbols, outstream: *mut libc::FILE) {
    let Some(swap) = sym.prompt_swap.as_ref() else {
        return;
    };
    let prompt_ptr = unsafe { *sym.rl_prompt };
    if prompt_ptr.is_null() || outstream.is_null() {
        return;
    }
    let Some((line, _)) = sym.current_buffer() else {
        return;
    };
    let Some(mut st) = try_lock_state() else {
        return;
    };
    let current = unsafe { CStr::from_ptr(prompt_ptr) }
        .to_string_lossy()
        .into_owned();
    if st
        .multiline_prompt
        .as_ref()
        .is_some_and(|mp| mp.shown != current)
    {
        st.multiline_prompt = None;
    }
    let multiline = line.contains('\n');
    if !multiline && st.multiline_prompt.is_none() {
        return;
    }

    let original = st
        .multiline_prompt
        .as_ref()
        .map_or_else(|| current.clone(), |mp| mp.original.clone());
    let hints = st.multiline_prompt.as_ref().is_none_or(|mp| mp.hints);
    let target = if multiline {
        let cfg = effective_config(&st);
        let emacs = sym.rl_editing_mode.is_none_or(|mode| unsafe { *mode } == 1);
        let plan = st.bindings.applied_plan.as_ref();
        let label = |action| plan.and_then(|p| p.display_label(action));
        let hint = MultilineHint {
            insert_newline: label(KeyAction::InsertNewline).filter(|_| emacs),
            indent: label(KeyAction::Indent),
            switch_lines: label(KeyAction::HistoryUp).zip(label(KeyAction::HistoryDown)),
            smart_enter: cfg.features.smart_enter,
            sgr: if no_color_enabled() {
                None
            } else {
                Some(cfg.colors.ghost.as_deref().unwrap_or("2"))
            },
        };
        let width = usize::try_from(unsafe { (*sym.rl_screenwidth).max(0) }).unwrap_or(80);
        multiline_prompt(&original, hints.then_some(&hint), width)
    } else {
        original.clone()
    };
    if target == current {
        return;
    }
    let Ok(c_target) = CString::new(target.as_str()) else {
        return;
    };

    unsafe {
        rewind_to_prompt_top(swap, outstream, &current);
        (swap.set_prompt)(c_target.as_ptr());
        (swap.reset_line_state)();
    }
    st.multiline_prompt = multiline.then_some(MultilinePrompt {
        original,
        shown: target,
        hints,
    });
}

/// Erase the buffer and the prompt, header rows included, leaving the cursor at column 0 of the
/// prompt's first row: a full redisplay prints every prompt row again, so starting lower repeats
/// the header. Readline must still believe its last drawing is on screen.
unsafe fn rewind_to_prompt_top(swap: &PromptSwap, outstream: *mut libc::FILE, prompt: &str) {
    unsafe { (swap.clear_visible_line)() };
    let header_rows = prompt.matches('\n').count();
    let rewind = if header_rows > 0 {
        format!("\x1b[{header_rows}A\r\x1b[J")
    } else {
        "\r\x1b[J".to_string()
    };
    unsafe {
        let _ = libc::fwrite(rewind.as_ptr().cast(), 1, rewind.len(), outstream);
    }
}

/// Redraw the prompt and buffer in place after an inline picker has returned the cursor to the
/// row Readline left it on.
pub(super) fn redraw_prompt_in_place(sym: &Symbols) {
    unsafe {
        let outstream = *sym.rl_outstream;
        let prompt_ptr = *sym.rl_prompt;
        if let Some(swap) = sym.prompt_swap.as_ref()
            && !outstream.is_null()
            && !prompt_ptr.is_null()
        {
            let prompt = CStr::from_ptr(prompt_ptr).to_string_lossy();
            rewind_to_prompt_top(swap, outstream, &prompt);
        }
        let _ = (sym.rl_forced_update_display)();
    }
}

unsafe fn is_sigwinch_redisplay(sym: &Symbols) -> bool {
    if !sym.is_primary_prompt() {
        return false;
    }
    let rl_state = unsafe { *sym.rl_readline_state };
    if (rl_state & RL_STATE_SIGHANDLER) == 0 || (rl_state & RL_STATE_REDISPLAYING) != 0 {
        return false;
    }
    sym.rl_handling_signal
        .is_none_or(|ptr| unsafe { *ptr } == libc::SIGWINCH)
}

unsafe fn should_overpaint(sym: &Symbols, in_sigwinch: bool) -> bool {
    let special_mask = RL_STATE_ISEARCH
        | RL_STATE_NSEARCH
        | RL_STATE_SEARCH
        | RL_STATE_NUMERICARG
        | RL_STATE_MOREINPUT
        | RL_STATE_VIMOTION
        | RL_STATE_READSTR;
    if !sym.is_primary_prompt() {
        return false;
    }
    let rl_state = unsafe { *sym.rl_readline_state };
    if (rl_state & special_mask) != 0 {
        return false;
    }
    let prompt_ptr = unsafe { *sym.rl_prompt };
    let disp_ptr = unsafe { *sym.rl_display_prompt };
    let custom_prompt = !prompt_ptr.is_null()
        && !disp_ptr.is_null()
        && unsafe {
            let prompt = CStr::from_ptr(prompt_ptr).to_bytes();
            let disp = CStr::from_ptr(disp_ptr).to_bytes();
            if in_sigwinch {
                prompt != disp && !prompt.ends_with(disp)
            } else {
                prompt != disp
            }
        };
    !custom_prompt
}

struct FinalizedCommand {
    cmd: String,
    exit_code: i32,
    dropped_not_found: bool,
}

unsafe fn maybe_finalize_before_prompt(sym: &Symbols, outstream: *mut libc::FILE) {
    let in_sighandler = (unsafe { *sym.rl_readline_state } & RL_STATE_SIGHANDLER) != 0;
    if in_sighandler {
        return;
    }
    let Some(mut st) = try_lock_state() else {
        return;
    };
    if st.suppress_ghost || st.pending_execution.is_none() {
        return;
    }
    let cwd = std::env::current_dir().ok();
    reload_config(&mut st, false);
    let cfg = refresh_effective_config(&mut st);
    if st.attached {
        sync_readline_bindings(sym, &mut st, &cfg, false);
    }
    let Some(finalized) = finalize_previous_command(sym, &mut st, &cfg) else {
        return;
    };
    if !st.synced_this_prompt {
        let db_changed = sync_hot_cache_from_db(&mut st);
        sync_scoped_suggest_cache(&mut st, &cfg, cwd.as_deref(), db_changed);
        st.synced_this_prompt = true;
    }
    if finalized.exit_code == 0 {
        st.post_fail_typo_fix = None;
    } else if cfg.features.typo_fix {
        refresh_caches(sym, &mut st, false);
        ensure_history_lines_cache(sym, &mut st, &cfg);
        let now = now_epoch();
        let st_ref = &mut *st;
        let hist_refs: Vec<&str> = st_ref
            .history_lines_cache
            .iter()
            .map(String::as_str)
            .collect();
        let fix = suggest_typo_fix(
            &TypoContext {
                line: &finalized.cmd,
                cursor_byte: None,
                commands: &st_ref.all_commands,
                aliases: &st_ref.aliases_map,
                trees: Some(&st_ref.tree_index),
                stats: cfg.features.frecency.then_some(&st_ref.stats),
                scope_stats: st_ref.scoped_suggest.as_scope_stats(),
                history: &hist_refs,
                cwd: cwd.as_deref(),
                now,
            },
            &mut st_ref.typo_scratch,
        )
        .map(|f| f.fixed_line)
        .filter(|s| !has_terminal_control_chars(s));

        if let Some(ref fixed) = fix {
            let key_label = st_ref.bindings.typo_fix_label();
            unsafe { print_typo_hint(outstream, fixed, key_label, cfg.colors.ghost.as_deref()) };
        }
        st.post_fail_typo_fix = fix;
    } else {
        st.post_fail_typo_fix = None;
    }

    if !finalized.dropped_not_found {
        update_empty_prompt_prediction(
            &mut st,
            &cfg,
            &finalized.cmd,
            finalized.exit_code,
            cwd.as_deref(),
        );
    }
}

unsafe fn print_typo_hint(
    outstream: *mut libc::FILE,
    fixed_cmd: &str,
    key_label: Option<&str>,
    muted_sgr: Option<&str>,
) {
    if outstream.is_null() {
        return;
    }
    let prefix = if term_is_linux() {
        "did you mean:"
    } else {
        "💡 did you mean:"
    };
    let safe_cmd = sanitize_for_terminal(fixed_cmd);
    let key_suffix =
        key_label.map_or_else(String::new, |k| format!("  ({})", sanitize_for_terminal(k)));
    let msg = if no_color_enabled() {
        format!("{prefix} {safe_cmd}{key_suffix}\r\n")
    } else {
        let sgr = muted_sgr.unwrap_or("38;5;242");
        format!("\x1b[{sgr}m{prefix} {safe_cmd}{key_suffix}\x1b[0m\r\n")
    };
    unsafe {
        let _ = libc::fwrite(msg.as_ptr().cast(), 1, msg.len(), outstream);
        let _ = libc::fflush(outstream);
    }
}

unsafe fn paint_overlay(sym: &Symbols, outstream: *mut libc::FILE, line: &str, cursor_byte: usize) {
    let in_sighandler = (unsafe { *sym.rl_readline_state } & RL_STATE_SIGHANDLER) != 0;
    let Some(mut st) = try_lock_state() else {
        return;
    };
    let cwd = std::env::current_dir().ok();
    if in_sighandler {
        st.synced_this_prompt = false;
    } else if !st.suppress_ghost && !st.synced_this_prompt {
        let db_changed = sync_hot_cache_from_db(&mut st);
        let cfg = effective_config(&st);
        sync_scoped_suggest_cache(&mut st, &cfg, cwd.as_deref(), db_changed);
        st.synced_this_prompt = true;
    }
    if !st.suppress_ghost && has_pending_input(sym) {
        st.last_ghost.clear();
        st.last_ghost_line.clear();
        st.fuzzy_query.clear();
        st.fuzzy_matches.clear();
        st.fuzzy_index = 0;
        return;
    }
    if !in_sighandler {
        refresh_caches(sym, &mut st, false);
    }
    let cfg = effective_config(&st);

    if !in_sighandler
        && cfg.features.subcommand_tree
        && cfg.features.auto_probe
        && !is_effective_root()
    {
        maybe_trigger_background_probe(&mut st, line);
    }

    let home = shell_var(c"HOME");
    let display_ghost = compute_display_ghost(
        sym,
        &mut st,
        &cfg,
        line,
        cursor_byte,
        cwd.as_deref(),
        home.as_deref(),
    );
    let prev_had_ghost = st.last_had_display_ghost;
    st.last_had_display_ghost = display_ghost.is_some();

    let color_disabled = no_color_enabled();
    let spans = if cfg.features.highlight && !color_disabled {
        st.prepare_fs_memo_caches(cwd.as_deref());
        let st_ref = &mut *st;
        let env = LiveEnv {
            sym,
            path_bins: &st_ref.path_bins,
            aliases: &st_ref.aliases_map,
            ls_colors: &st_ref.ls_colors,
            stats: cfg.features.frecency.then_some(&st_ref.stats),
            trees: Some(&st_ref.tree_index),
            cwd: cwd.as_deref(),
            home,
            path_style_cache: Some(RefCell::new(&mut st_ref.path_style_cache)),
            local_subcmds_cache: Some(RefCell::new(&mut st_ref.local_subcmds_cache)),
        };
        highlight_line(line, Some(cursor_byte), &env)
    } else {
        Vec::new()
    };

    let prompt_cols = prompt_last_line_cols(&active_prompt_text(sym));
    let screen_width = usize::try_from(unsafe { (*sym.rl_screenwidth).max(0) }).unwrap_or(80);
    let screen_height = sym
        .rl_screenheight
        .and_then(|ptr| usize::try_from(unsafe { *ptr }).ok())
        .filter(|&rows| rows > 0);

    if (!line.is_empty() || display_ghost.is_some() || prev_had_ghost)
        && let Some(frame) = compose_frame(&FrameParams {
            prompt_cols,
            screen_width,
            screen_height,
            line,
            cursor_byte,
            spans: &spans,
            ghost: display_ghost.as_deref(),
            colors: Some(&cfg.colors),
        })
        && !outstream.is_null()
    {
        unsafe {
            let _ = libc::fwrite(frame.as_ptr().cast(), 1, frame.len(), outstream);
        }
    }
}

fn finalize_previous_command(
    sym: &Symbols,
    st: &mut RuntimeState,
    cfg: &LumosConfig,
) -> Option<FinalizedCommand> {
    if st.suppress_ghost {
        return None;
    }
    let pending = st.pending_execution.take()?;
    let duration_ms = u64::try_from(pending.started_at.elapsed().as_millis()).unwrap_or(u64::MAX);
    // Pick up any `alias`/`unalias` defined by the just-finished command without polling every keystroke.
    refresh_aliases_map(sym, st);
    let exit_code = sym.last_command_exit_value.map_or(0, |ptr| unsafe { *ptr });
    if exit_code == 127 && cfg.history.drop_not_found {
        st.history.delete_in_memory(&pending.expanded_cmd);
        st.remove_session_command(&pending.expanded_cmd);
        st.scoped_suggest.remove(&pending.expanded_cmd);
        st.empty_prompt_prediction = None;
        st.invalidate_history_cache();
        st.stats.remove_line(&pending.expanded_cmd);
        if let Some(ref mut db) = st.db {
            let _ = db.delete_command(&pending.expanded_cmd);
        }
        sym.remove_from_bash_history_list(&pending.expanded_cmd);
        return Some(FinalizedCommand {
            cmd: pending.expanded_cmd,
            exit_code,
            dropped_not_found: true,
        });
    }
    st.stats
        .record_outcome(&pending.expanded_cmd, Some(exit_code));
    st.scoped_suggest.record_outcome(
        &pending.expanded_cmd,
        pending.cwd.as_deref(),
        pending.git_root.as_deref(),
        exit_code,
    );
    if cfg.history.enabled {
        st.history
            .update_exit_code_in_memory(&pending.expanded_cmd, pending.timestamp, exit_code);
        if let Some(ref mut db) = st.db {
            let _ = db.finalize_execution(
                pending.event_id,
                &pending.expanded_cmd,
                pending.timestamp,
                exit_code,
                duration_ms,
            );
        }
    }
    Some(FinalizedCommand {
        cmd: pending.expanded_cmd,
        exit_code,
        dropped_not_found: false,
    })
}

fn update_empty_prompt_prediction(
    st: &mut RuntimeState,
    cfg: &LumosConfig,
    prev_cmd: &str,
    prev_exit_code: i32,
    cwd: Option<&std::path::Path>,
) {
    if !cfg.features.suggest || !cfg.features.predict_next || !cfg.history.enabled {
        st.empty_prompt_prediction = None;
        return;
    }
    let cwd_owned = cwd.map(|d| d.to_string_lossy().into_owned());
    let cwd_str = cwd_owned.as_deref().unwrap_or("");
    let git_root = st.scoped_suggest.git_root.clone();
    let Some(db) = st.db.as_mut() else {
        st.empty_prompt_prediction = None;
        return;
    };
    let samples = db
        .load_transition_samples(cwd_str, git_root.as_deref())
        .unwrap_or_default();
    let scope_stats = st.scoped_suggest.as_scope_stats();
    st.empty_prompt_prediction = predict_next_command(&PredictContext {
        prev_cmd,
        prev_exit_code,
        cwd: cwd_owned.as_deref(),
        git_root: git_root.as_deref(),
        now: now_epoch(),
        samples: &samples,
        scope_stats: Some(scope_stats),
        aliases: Some(&st.aliases_map),
        suggest_cfg: Some(&cfg.suggest),
    })
    .filter(|g| !g.is_empty() && !has_terminal_control_chars(g));
}

#[allow(clippy::too_many_lines)]
fn compute_display_ghost(
    sym: &Symbols,
    st: &mut RuntimeState,
    cfg: &LumosConfig,
    line: &str,
    cursor_byte: usize,
    cwd: Option<&std::path::Path>,
    home: Option<&str>,
) -> Option<String> {
    let at_eol = !line.is_empty() && cursor_byte == line.len();
    let want_ghost = !st.suppress_ghost && cfg.features.suggest;
    let want_frecency = cfg.features.frecency;

    // Display-only alias preview takes precedence when sitting on an exact expandable
    // alias so partial command-name matches (e.g. `k` -> `kmod`) don't hide the preview.
    // It never populates `st.last_ghost`, so RightArrow won't insert it.
    let preview_opt =
        if !st.suppress_ghost && cfg.alias_expand.enabled && cfg.alias_expand.preview && at_eol {
            preview_alias_expand(line, &st.aliases_map, &cfg.alias_expand)
                .filter(|g| !has_terminal_control_chars(g))
        } else {
            None
        };

    let mut history_synced = false;
    let suggest_from = (!line.is_empty())
        .then(|| suggestion_start(line, cursor_byte))
        .flatten();
    let ghost_opt = if preview_opt.is_none()
        && want_ghost
        && let Some(start) = suggest_from
    {
        ensure_history_lines_cache(sym, st, cfg);
        history_synced = true;
        let now = now_epoch();
        if want_frecency && !st.stats_seeded && !st.history_lines_cache.is_empty() {
            let hist_refs: Vec<&str> = st.history_lines_cache.iter().map(String::as_str).collect();
            st.stats.seed_from_history(&hist_refs, now);
            st.stats_seeded = true;
        }
        let hist_refs: Vec<&str> = st.history_lines_cache.iter().map(String::as_str).collect();
        suggest_ghost(&SuggestContext {
            line: &line[start..cursor_byte],
            cursor_byte: cursor_byte - start,
            history: &hist_refs,
            stats: want_frecency.then_some(&st.stats),
            outcomes: Some(st.stats.outcomes()),
            typo_shadowed: Some(st.stats.typo_shadowed()),
            trees: Some(&st.tree_index),
            now,
            commands: &st.all_commands,
            aliases: &st.aliases_map,
            cwd,
            home,
            scope_stats: Some(st.scoped_suggest.as_scope_stats()),
            suggest_cfg: Some(&cfg.suggest),
        })
        .filter(|g| !has_terminal_control_chars(g))
    } else if line.is_empty()
        && cursor_byte == 0
        && want_ghost
        && cfg.features.predict_next
        && !st.prefix_search.is_showing(line)
    {
        st.empty_prompt_prediction
            .clone()
            .filter(|g| !g.is_empty() && !has_terminal_control_chars(g))
    } else {
        None
    };
    st.last_ghost = ghost_opt.clone().unwrap_or_default();
    if st.last_ghost.is_empty() {
        st.last_ghost_line.clear();
    } else {
        st.last_ghost_line.clear();
        st.last_ghost_line.push_str(line);
    }

    let browsing_history = st.prefix_search.is_showing(line);
    let typo_preview = if preview_opt.is_none()
        && ghost_opt.is_none()
        && !browsing_history
        && want_ghost
        && cfg.features.typo_fix
        && at_eol
        && !line.is_empty()
    {
        if st.typo_query != line {
            if !history_synced {
                ensure_history_lines_cache(sym, st, cfg);
                history_synced = true;
            }
            let now = now_epoch();
            let st_ref = &mut *st;
            let hist_refs: Vec<&str> = st_ref
                .history_lines_cache
                .iter()
                .map(String::as_str)
                .collect();
            st_ref.typo_suggestion = suggest_typo_fix(
                &TypoContext {
                    line,
                    cursor_byte: Some(cursor_byte),
                    commands: &st_ref.all_commands,
                    aliases: &st_ref.aliases_map,
                    trees: Some(&st_ref.tree_index),
                    stats: want_frecency.then_some(&st_ref.stats),
                    scope_stats: st_ref.scoped_suggest.as_scope_stats(),
                    history: &hist_refs,
                    cwd,
                    now,
                },
                &mut st_ref.typo_scratch,
            )
            .map(|f| f.fixed_line)
            .filter(|s| !has_terminal_control_chars(s));
            st_ref.typo_query = line.to_string();
        }
        st.typo_suggestion
            .as_deref()
            .map(|fixed| format!(" → {fixed}"))
    } else {
        st.typo_query.clear();
        st.typo_suggestion = None;
        None
    };

    let fuzzy_preview = if preview_opt.is_none()
        && ghost_opt.is_none()
        && typo_preview.is_none()
        && !browsing_history
        && want_ghost
        && cfg.features.fuzzy_suggest
        && at_eol
        // An accepted fuzzy match replaces the whole buffer, which would discard the other lines.
        && !line.contains('\n')
    {
        if st.fuzzy_query != line {
            if !history_synced {
                ensure_history_lines_cache(sym, st, cfg);
            }
            let now = now_epoch();
            let first_word_valid = first_word_is_live_command(sym, st, line);
            let hist_refs: Vec<&str> = st.history_lines_cache.iter().map(String::as_str).collect();
            st.fuzzy_matches = suggest_fuzzy(&FuzzySuggestContext {
                line,
                cursor_byte,
                history: &hist_refs,
                stats: want_frecency.then_some(&st.stats),
                outcomes: Some(st.stats.outcomes()),
                trees: Some(&st.tree_index),
                now,
                commands: &st.all_commands,
                aliases: &st.aliases_map,
                catalog: &st.catalog_paths,
                cwd,
                first_word_valid,
                limit: 8,
                suggest_cfg: Some(&cfg.suggest),
            })
            .into_iter()
            .filter(|m| !has_terminal_control_chars(m))
            .collect();
            st.fuzzy_query = line.to_string();
            st.fuzzy_index = 0;
        }
        st.fuzzy_matches.get(st.fuzzy_index).map(|cand| {
            if st.fuzzy_matches.len() > 1 && st.fuzzy_index > 0 {
                format!(
                    " → {cand} [{}/{}]",
                    st.fuzzy_index + 1,
                    st.fuzzy_matches.len()
                )
            } else {
                format!(" → {cand}")
            }
        })
    } else {
        st.fuzzy_query.clear();
        st.fuzzy_matches.clear();
        st.fuzzy_index = 0;
        None
    };

    preview_opt.or(ghost_opt).or(typo_preview).or(fuzzy_preview)
}

fn first_word_is_live_command(sym: &Symbols, st: &RuntimeState, line: &str) -> bool {
    let parsed = crate::shell::parse(line);
    let Some(seg) = parsed.last_segment() else {
        return false;
    };
    let first = if let Some(cmd) = &seg.command {
        cmd.text.as_str()
    } else if let Some(w) = seg.wrappers.last() {
        w.name.as_str()
    } else {
        return false;
    };
    if st.all_commands.contains(first) || st.aliases_map.contains_key(first) {
        return true;
    }
    CString::new(first).is_ok_and(|cword| {
        sym.has_alias(&cword) || sym.has_function(&cword) || sym.has_builtin(&cword)
    })
}

fn active_prompt_text(sym: &Symbols) -> String {
    let prompt_ptr = unsafe { *sym.rl_prompt };
    let disp_ptr = unsafe { *sym.rl_display_prompt };
    let active_ptr = if disp_ptr.is_null() {
        prompt_ptr
    } else {
        disp_ptr
    };
    if active_ptr.is_null() {
        String::new()
    } else {
        unsafe { CStr::from_ptr(active_ptr) }
            .to_string_lossy()
            .into_owned()
    }
}
