//! Readline keybinding callbacks: ghost acceptance, fuzzy cycling, prefix history search,
//! `sudo` toggle, in-place expansion, and `Enter` accept-line handling.

#![allow(unsafe_code)]

use std::collections::{HashMap, HashSet};
use std::ffi::{CString, c_int};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::time::Instant;

use crate::config::LumosConfig;
use crate::db::{ExecutionRecord, resolve_actor_and_agent};
use crate::edit::{
    VerticalDir, find_alias_tip, indent_at, line_end_target, line_start_target, toggle_sudo,
    vertical_move_target,
};
use crate::expand::expand_line;
use crate::history::{
    contains_secret, should_ignore_history_line, trim_trailing_unescaped_whitespace,
};
use crate::keybindings::{
    BindingPlan, BindingTarget, KeyAction, KeymapId, PlannedBinding, resolve_bindings,
};
use crate::render::{has_terminal_control_chars, sanitize_for_terminal};
use crate::shell::parse as parse_shell;
use crate::stats::now_epoch;
use crate::suggest::{next_suggestion_word, suggestion_start};
use crate::typo::{TypoContext, suggest_typo_fix};

use super::pickers::{on_history_picker, on_subcommand_tree};
use super::redisplay::{end_multiline_hints, on_redisplay, suppress_ghost_and_redisplay};
use super::state::{
    ActiveBinding, BindingRegistry, PendingExecution, RuntimeState, current_effective_config,
    effective_config, ensure_history_lines_cache, is_attached, lock_state, refresh_caches,
    try_lock_state,
};
use super::symbols::{
    RawBinding, RlCommandFn, SavedBinding, Symbols, no_color_enabled, shell_var, symbols,
    term_is_linux,
};

pub(super) fn sync_readline_bindings(
    sym: &Symbols,
    st: &mut RuntimeState,
    cfg: &LumosConfig,
    force: bool,
) {
    let plan = resolve_bindings(&cfg.keybindings, &cfg.features);
    apply_binding_plan(sym, &mut st.bindings, plan, force);
}

pub(super) fn restore_all_readline_bindings(sym: &Symbols, st: &mut RuntimeState) {
    apply_binding_plan(sym, &mut st.bindings, BindingPlan::default(), true);
    st.bindings.applied_plan = None;
}

fn handler_for_target(sym: &Symbols, target: BindingTarget) -> RlCommandFn {
    match target {
        BindingTarget::AcceptLine => on_accept_line,
        BindingTarget::TabComplete => sym.rl_complete,
        BindingTarget::Action(action) => match action {
            KeyAction::AcceptSuggestion => on_accept_suggestion,
            KeyAction::AcceptWord => on_accept_word,
            KeyAction::FuzzyNext => on_fuzzy_next,
            KeyAction::FuzzyPrev => on_fuzzy_prev,
            KeyAction::HistoryUp => on_history_up,
            KeyAction::HistoryDown => on_history_down,
            KeyAction::HistoryPicker => on_history_picker,
            KeyAction::SubcommandTree => on_subcommand_tree,
            KeyAction::ToggleSudo => on_toggle_sudo,
            KeyAction::ExpandLine => on_expand_line,
            KeyAction::TypoFix => on_typo_fix,
            KeyAction::InsertNewline => on_insert_newline,
            KeyAction::LineStart => on_line_start,
            KeyAction::LineEnd => on_line_end,
            KeyAction::Indent => on_indent,
            KeyAction::RunNow => on_run_now,
        },
    }
}

fn is_lumos_callback(func: RlCommandFn) -> bool {
    [
        on_accept_line as RlCommandFn,
        on_accept_suggestion,
        on_accept_word,
        on_fuzzy_next,
        on_fuzzy_prev,
        on_history_up,
        on_history_down,
        on_history_picker,
        on_subcommand_tree,
        on_toggle_sudo,
        on_expand_line,
        on_typo_fix,
        on_insert_newline,
        on_line_start,
        on_line_end,
        on_indent,
        on_run_now,
    ]
    .into_iter()
    .any(|cb| std::ptr::fn_addr_eq(func, cb))
}

fn apply_binding_plan(sym: &Symbols, reg: &mut BindingRegistry, plan: BindingPlan, force: bool) {
    if !force && reg.applied_plan.as_ref() == Some(&plan) {
        return;
    }

    let desired: HashMap<(KeymapId, Vec<u8>), (&PlannedBinding, RlCommandFn)> = plan
        .bindings
        .iter()
        .map(|b| {
            (
                (b.keymap, b.seq.raw_bytes.clone()),
                (b, handler_for_target(sym, b.target)),
            )
        })
        .collect();

    let removed_keys: Vec<(KeymapId, Vec<u8>)> = reg
        .active
        .keys()
        .filter(|k| !desired.contains_key(*k))
        .cloned()
        .collect();

    for key in removed_keys {
        if let Some(prev) = reg.active.remove(&key) {
            let saved = reg.saved.remove(&key);
            let still_owned = match sym.read_binding_in_map(key.0, &key.1) {
                Some(RawBinding::Saved(SavedBinding::Func(cur))) => {
                    std::ptr::fn_addr_eq(cur, prev.handler)
                }
                None => true,
                _ => false,
            };
            if still_owned && let Some(ref orig) = saved {
                let _ = sym.restore_binding_in_map(key.0, &prev.rl_keyseq, orig);
            }
        }
    }

    let mut runtime_warnings = Vec::new();
    let mut reported_runtime: HashSet<Vec<u8>> = HashSet::new();

    for planned in &plan.bindings {
        let key = (planned.keymap, planned.seq.raw_bytes.clone());
        let handler = handler_for_target(sym, planned.target);
        if !force
            && reg
                .active
                .get(&key)
                .is_some_and(|a| std::ptr::fn_addr_eq(a.handler, handler))
        {
            continue;
        }
        if planned.seq.raw_bytes.contains(&0) && !sym.supports_nul_keyseq_query() {
            if reported_runtime.insert(planned.seq.raw_bytes.clone()) {
                runtime_warnings.push(format!(
                    "keybindings: {:?} contains NUL byte not supported by this Readline build",
                    planned.seq.display
                ));
            }
            continue;
        }

        match sym.read_binding_in_map(planned.keymap, &planned.seq.raw_bytes) {
            Some(RawBinding::Keymap) => {
                if reported_runtime.insert(planned.seq.raw_bytes.clone()) {
                    runtime_warnings.push(format!(
                        "keybindings: refusing to overwrite Readline prefix keymap {:?} in {}",
                        planned.seq.display,
                        planned.keymap.name()
                    ));
                }
                continue;
            }
            Some(RawBinding::Saved(cur_saved)) => {
                let is_own = matches!(cur_saved, SavedBinding::Func(f) if is_lumos_callback(f));
                if !is_own {
                    reg.saved.entry(key.clone()).or_insert(cur_saved);
                }
            }
            None => {}
        }

        if let Ok(c_seq) = CString::new(planned.seq.rl_keyseq.as_str()) {
            sym.bind_keyseq_in_map(planned.keymap.c_name(), &c_seq, handler);
            reg.active.insert(
                key,
                ActiveBinding {
                    rl_keyseq: planned.seq.rl_keyseq.clone(),
                    handler,
                },
            );
        }
    }

    reg.runtime_warnings = runtime_warnings;
    reg.applied_plan = Some(plan);
}

pub(super) unsafe fn invoke_saved_fallback(
    sym: &Symbols,
    count: c_int,
    key: c_int,
    default_fallback: Option<RlCommandFn>,
    primary_prompt: bool,
) -> c_int {
    enum FallbackAction {
        Call(RlCommandFn, bool),
        Macro(CString),
        Noop,
    }

    let action = if let Some((map, raw_bytes)) = sym.executing_key_context() {
        let st = lock_state();
        let tab_claimed = raw_bytes == b"\t"
            && st
                .bindings
                .applied_plan
                .as_ref()
                .is_some_and(|p| p.tab_claimed_by_user);
        if primary_prompt && tab_claimed {
            FallbackAction::Call(sym.rl_complete, true)
        } else {
            match st.bindings.saved.get(&(map, raw_bytes)).cloned() {
                Some(SavedBinding::Func(f)) => {
                    if primary_prompt && sym.is_self_insert(f) {
                        FallbackAction::Noop
                    } else {
                        let is_complete = std::ptr::fn_addr_eq(f, sym.rl_complete);
                        FallbackAction::Call(f, is_complete)
                    }
                }
                Some(SavedBinding::Macro(m)) => FallbackAction::Macro(m),
                Some(SavedBinding::Unbound) | None => FallbackAction::Noop,
            }
        }
    } else {
        match default_fallback {
            Some(f) => FallbackAction::Call(f, std::ptr::fn_addr_eq(f, sym.rl_complete)),
            None => FallbackAction::Noop,
        }
    };

    match action {
        FallbackAction::Call(f, reset_complete) => {
            if primary_prompt
                && let Some(edge) = sym.line_edge_motion(f)
                && move_to_line_edge(sym, edge)
            {
                return 0;
            }
            if reset_complete {
                sym.reset_last_func();
            }
            unsafe { f(count, key) }
        }
        FallbackAction::Macro(m) => {
            sym.push_macro(&m);
            0
        }
        FallbackAction::Noop => 0,
    }
}

/// Indent in the leading blanks of a multi-line buffer's line. Elsewhere the key does what it did
/// before Lumos bound it; on Tab that is completion (Readline's own for the picker).
pub(super) unsafe extern "C" fn on_indent(count: c_int, key: c_int) -> c_int {
    catch_unwind(AssertUnwindSafe(|| unsafe {
        let Some(sym) = symbols() else {
            return 0;
        };
        if is_attached()
            && sym.is_primary_prompt()
            && let Some((line, point)) = sym.current_buffer()
            && let Some(indent) = indent_at(&line, point)
            && let Ok(c_indent) = CString::new(indent)
        {
            (sym.rl_insert_text)(c_indent.as_ptr());
            return 0;
        }
        let primary = is_attached() && sym.is_primary_prompt();
        let on_tab = sym
            .executing_key_context()
            .is_some_and(|(_, raw_bytes)| raw_bytes == b"\t");
        if !on_tab {
            return invoke_saved_fallback(sym, count, key, None, primary);
        }
        let saved = if current_effective_config().features.tab_picker {
            None
        } else {
            sym.executing_key_context()
                .and_then(|key_ctx| lock_state().bindings.saved.get(&key_ctx).cloned())
        };
        let complete = match saved {
            Some(SavedBinding::Func(f)) => f,
            Some(SavedBinding::Macro(m)) => {
                sym.push_macro(&m);
                return 0;
            }
            Some(SavedBinding::Unbound) => return 0,
            None => sym.rl_complete,
        };
        // Readline lists matches on a second Tab only when the previous key ran the completion
        // function itself, so present the previous Tab as that function.
        if let Some(last) = sym.rl_last_func
            && (*last).is_some_and(|f| std::ptr::fn_addr_eq(f, on_indent as RlCommandFn))
        {
            *last = Some(complete);
        }
        complete(count, key)
    }))
    .unwrap_or(0)
}

pub(super) unsafe extern "C" fn on_accept_suggestion(count: c_int, key: c_int) -> c_int {
    catch_unwind(AssertUnwindSafe(|| unsafe {
        let Some(sym) = symbols() else {
            return 0;
        };
        if try_accept_ghost(sym, false) {
            0
        } else {
            let primary = is_attached() && sym.is_primary_prompt();
            invoke_saved_fallback(sym, count, key, Some(sym.rl_forward_char), primary)
        }
    }))
    .unwrap_or(0)
}

pub(super) unsafe extern "C" fn on_accept_word(count: c_int, key: c_int) -> c_int {
    catch_unwind(AssertUnwindSafe(|| unsafe {
        let Some(sym) = symbols() else {
            return 0;
        };
        if try_accept_ghost(sym, true) {
            0
        } else {
            let primary = is_attached() && sym.is_primary_prompt();
            invoke_saved_fallback(sym, count, key, Some(sym.rl_forward_word), primary)
        }
    }))
    .unwrap_or(0)
}

fn try_accept_ghost(sym: &Symbols, word_only: bool) -> bool {
    if !is_attached() || !sym.is_primary_prompt() {
        return false;
    }
    let Some((line, point)) = sym.current_buffer() else {
        return false;
    };
    let cfg = current_effective_config();
    if suggestion_start(&line, point).is_none() || !cfg.features.suggest {
        return false;
    }
    if line.is_empty() && !cfg.features.predict_next {
        return false;
    }
    let (ghost_suffix, fuzzy_replacement) = {
        let mut st = lock_state();
        if !st.last_ghost.is_empty() && st.last_ghost_line == line {
            let chunk = if word_only {
                let word = next_suggestion_word(&st.last_ghost).to_string();
                let remaining = st.last_ghost[word.len()..].to_string();
                st.last_ghost = remaining;
                if st.last_ghost.is_empty() {
                    st.last_ghost_line.clear();
                } else {
                    st.last_ghost_line = format!("{}{word}{}", &line[..point], &line[point..]);
                }
                word
            } else {
                st.last_ghost_line.clear();
                std::mem::take(&mut st.last_ghost)
            };
            st.prefix_search.reset();
            (Some(chunk), None)
        } else if !word_only
            && !line.is_empty()
            && st.fuzzy_query == line
            && let Some(cand) = st.fuzzy_matches.get(st.fuzzy_index).cloned()
        {
            st.clear_suggestions();
            (None, Some(cand))
        } else {
            return false;
        }
    };
    if let Some(replacement) = fuzzy_replacement {
        return sym.replace_line_to_end(&replacement);
    }
    let Some(ghost) = ghost_suffix.filter(|g| !g.is_empty()) else {
        return false;
    };
    let Ok(c_ghost) = CString::new(ghost) else {
        return false;
    };
    unsafe {
        (sym.rl_insert_text)(c_ghost.as_ptr());
    }
    true
}

pub(super) unsafe extern "C" fn on_fuzzy_next(count: c_int, key: c_int) -> c_int {
    catch_unwind(AssertUnwindSafe(|| unsafe {
        let Some(sym) = symbols() else {
            return 0;
        };
        let primary = is_attached() && sym.is_primary_prompt();
        if !primary || !current_effective_config().features.fuzzy_suggest {
            return invoke_saved_fallback(sym, count, key, None, primary);
        }
        cycle_fuzzy(1);
        0
    }))
    .unwrap_or(0)
}

pub(super) unsafe extern "C" fn on_fuzzy_prev(count: c_int, key: c_int) -> c_int {
    catch_unwind(AssertUnwindSafe(|| unsafe {
        let Some(sym) = symbols() else {
            return 0;
        };
        let primary = is_attached() && sym.is_primary_prompt();
        if !primary || !current_effective_config().features.fuzzy_suggest {
            return invoke_saved_fallback(sym, count, key, None, primary);
        }
        cycle_fuzzy(-1);
        0
    }))
    .unwrap_or(0)
}

fn cycle_fuzzy(delta: isize) {
    let changed = {
        let mut st = lock_state();
        let len = st.fuzzy_matches.len();
        if len > 1 {
            let cur = isize::try_from(st.fuzzy_index).unwrap_or(0);
            let n = isize::try_from(len).unwrap_or(1);
            let next = (cur + delta).rem_euclid(n);
            st.fuzzy_index = usize::try_from(next).unwrap_or(0);
            true
        } else {
            false
        }
    };
    if changed {
        unsafe { on_redisplay() };
    }
}

pub(super) unsafe extern "C" fn on_history_up(count: c_int, key: c_int) -> c_int {
    catch_unwind(AssertUnwindSafe(|| unsafe {
        let Some(sym) = symbols() else {
            return 0;
        };
        let primary = is_attached() && sym.is_primary_prompt();
        if primary && move_vertically(sym, VerticalDir::Up) {
            return 0;
        }
        if !primary || !current_effective_config().features.history_search {
            return invoke_saved_fallback(
                sym,
                count,
                key,
                Some(sym.rl_get_previous_history),
                primary,
            );
        }
        let Some((line, _)) = sym.current_buffer() else {
            return invoke_saved_fallback(sym, count, key, Some(sym.rl_get_previous_history), true);
        };
        let replacement = {
            let mut st = lock_state();
            let cfg = effective_config(&st);
            ensure_history_lines_cache(sym, &mut st, &cfg);
            let aliases = st.aliases_map.clone();
            let mut prefix_search = std::mem::take(&mut st.prefix_search);
            let hist_refs: Vec<&str> = st.history_lines_cache.iter().map(String::as_str).collect();
            let found = if cfg.history.prefer_session {
                let session_refs: Vec<&str> =
                    st.session_history.iter().map(String::as_str).collect();
                prefix_search.step_up_with_session_and_aliases(
                    &line,
                    &session_refs,
                    &hist_refs,
                    &aliases,
                )
            } else {
                prefix_search.step_up_with_aliases(&line, &hist_refs, &aliases)
            };
            st.prefix_search = prefix_search;
            found
        };
        if let Some(new_line) = replacement {
            sym.replace_line_to_end(&new_line);
        }
        0
    }))
    .unwrap_or(0)
}

pub(super) unsafe extern "C" fn on_history_down(count: c_int, key: c_int) -> c_int {
    catch_unwind(AssertUnwindSafe(|| unsafe {
        let Some(sym) = symbols() else {
            return 0;
        };
        let primary = is_attached() && sym.is_primary_prompt();
        if primary && move_vertically(sym, VerticalDir::Down) {
            return 0;
        }
        if !primary || !current_effective_config().features.history_search {
            return invoke_saved_fallback(sym, count, key, Some(sym.rl_get_next_history), primary);
        }
        let Some((line, _)) = sym.current_buffer() else {
            return invoke_saved_fallback(sym, count, key, Some(sym.rl_get_next_history), true);
        };
        let replacement = lock_state().prefix_search.step_down(&line);
        if let Some(new_line) = replacement {
            sym.replace_line_to_end(&new_line);
            0
        } else {
            invoke_saved_fallback(sym, count, key, Some(sym.rl_get_next_history), true)
        }
    }))
    .unwrap_or(0)
}

pub(super) unsafe extern "C" fn on_toggle_sudo(count: c_int, key: c_int) -> c_int {
    catch_unwind(AssertUnwindSafe(|| unsafe {
        let Some(sym) = symbols() else {
            return 0;
        };
        let primary = is_attached() && sym.is_primary_prompt();
        if !primary || !current_effective_config().features.sudo_toggle {
            return invoke_saved_fallback(sym, count, key, None, primary);
        }
        let Some((line, point)) = sym.current_buffer() else {
            return 0;
        };
        let (updated, new_point) = toggle_sudo(&line, point);
        if let Ok(c_updated) = CString::new(updated) {
            (sym.rl_replace_line)(c_updated.as_ptr(), 0);
            *sym.rl_point = c_int::try_from(new_point).unwrap_or(*sym.rl_end);
        }
        0
    }))
    .unwrap_or(0)
}

pub(super) unsafe extern "C" fn on_expand_line(count: c_int, key: c_int) -> c_int {
    catch_unwind(AssertUnwindSafe(|| unsafe {
        let Some(sym) = symbols() else {
            return 0;
        };
        let primary = is_attached() && sym.is_primary_prompt();
        if !primary {
            return invoke_saved_fallback(sym, count, key, None, false);
        }
        let Some((line, _)) = sym.current_buffer() else {
            return 0;
        };
        let cfg = current_effective_config();
        let live_aliases = sym.collect_aliases_map();
        let expanded = expand_line(&line, &live_aliases, &cfg);
        if expanded.changed && sym.replace_line_to_end(&expanded.line) {
            let mut st = lock_state();
            st.last_ghost.clear();
            st.last_ghost_line.clear();
            st.prefix_search.reset();
            if expanded.expanded_alias {
                st.last_expanded_prefix = Some(expanded.line);
            }
        }
        0
    }))
    .unwrap_or(0)
}

pub(super) unsafe extern "C" fn on_typo_fix(count: c_int, key: c_int) -> c_int {
    catch_unwind(AssertUnwindSafe(|| unsafe {
        let Some(sym) = symbols() else {
            return 0;
        };
        let primary = is_attached() && sym.is_primary_prompt();
        if !primary || !current_effective_config().features.typo_fix {
            return invoke_saved_fallback(sym, count, key, None, primary);
        }
        let Some((line, _)) = sym.current_buffer() else {
            return 0;
        };

        let replacement = {
            let mut st = lock_state();
            if line.is_empty() {
                st.post_fail_typo_fix.take()
            } else if st.typo_query == line && st.typo_suggestion.is_some() {
                st.typo_suggestion.take()
            } else {
                let cfg = effective_config(&st);
                refresh_caches(sym, &mut st, false);
                ensure_history_lines_cache(sym, &mut st, &cfg);
                let cwd = std::env::current_dir().ok();
                let now = now_epoch();
                let st_ref = &mut *st;
                let hist_refs: Vec<&str> = st_ref
                    .history_lines_cache
                    .iter()
                    .map(String::as_str)
                    .collect();
                suggest_typo_fix(
                    &TypoContext {
                        line: &line,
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
                .filter(|s| !has_terminal_control_chars(s))
            }
        };

        if let Some(fixed) = replacement
            && sym.replace_line_to_end(&fixed)
        {
            let mut st = lock_state();
            st.clear_suggestions();
            st.empty_prompt_prediction = None;
            st.post_fail_typo_fix = None;
        }
        0
    }))
    .unwrap_or(0)
}

#[derive(Debug, Clone, Copy)]
pub(super) enum LineEdge {
    Start,
    End,
}

fn set_point(sym: &Symbols, target: usize) -> bool {
    let Ok(point) = c_int::try_from(target) else {
        return false;
    };
    unsafe {
        *sym.rl_point = point;
    }
    true
}

/// Line-aware Home/End inside a multi-line buffer; `false` leaves single-line buffers to Readline.
fn move_to_line_edge(sym: &Symbols, edge: LineEdge) -> bool {
    let Some((line, point)) = sym.current_buffer() else {
        return false;
    };
    if !line.contains('\n') {
        return false;
    }
    let target = match edge {
        LineEdge::Start => line_start_target(&line, point),
        LineEdge::End => line_end_target(&line, point),
    };
    set_point(sym, target)
}

fn move_vertically(sym: &Symbols, dir: VerticalDir) -> bool {
    let Some((line, point)) = sym.current_buffer() else {
        return false;
    };
    vertical_move_target(&line, point, dir).is_some_and(|target| set_point(sym, target))
}

pub(super) unsafe extern "C" fn on_insert_newline(count: c_int, key: c_int) -> c_int {
    catch_unwind(AssertUnwindSafe(|| unsafe {
        let Some(sym) = symbols() else {
            return 0;
        };
        if !is_attached() || !sym.is_primary_prompt() {
            return invoke_saved_fallback(sym, count, key, None, false);
        }
        (sym.rl_insert_text)(c"\n".as_ptr());
        0
    }))
    .unwrap_or(0)
}

pub(super) unsafe extern "C" fn on_line_start(count: c_int, key: c_int) -> c_int {
    catch_unwind(AssertUnwindSafe(|| unsafe {
        let Some(sym) = symbols() else {
            return 0;
        };
        let primary = is_attached() && sym.is_primary_prompt();
        if primary && move_to_line_edge(sym, LineEdge::Start) {
            return 0;
        }
        invoke_saved_fallback(sym, count, key, sym.rl_beg_of_line, primary)
    }))
    .unwrap_or(0)
}

pub(super) unsafe extern "C" fn on_line_end(count: c_int, key: c_int) -> c_int {
    catch_unwind(AssertUnwindSafe(|| unsafe {
        let Some(sym) = symbols() else {
            return 0;
        };
        let primary = is_attached() && sym.is_primary_prompt();
        if primary && move_to_line_edge(sym, LineEdge::End) {
            return 0;
        }
        invoke_saved_fallback(sym, count, key, sym.rl_end_of_line, primary)
    }))
    .unwrap_or(0)
}

pub(super) unsafe extern "C" fn on_accept_line(count: c_int, key: c_int) -> c_int {
    accept_line(count, key, true)
}

pub(super) unsafe extern "C" fn on_run_now(count: c_int, key: c_int) -> c_int {
    accept_line(count, key, false)
}

/// Expand and run the line; with `may_continue`, smart Enter first adds a line to an unfinished
/// command instead.
fn accept_line(count: c_int, key: c_int, may_continue: bool) -> c_int {
    catch_unwind(AssertUnwindSafe(|| unsafe {
        let Some(sym) = symbols() else {
            return 0;
        };
        if !is_attached() || !sym.is_primary_prompt() {
            if let Some(mut st) = try_lock_state() {
                st.clear_suggestions();
                st.empty_prompt_prediction = None;
            }
            return (sym.rl_newline)(count, key);
        }
        let cfg = current_effective_config();
        let raw_line_opt = sym.current_buffer().map(|(l, _)| l);
        // Only Enter (`\r`) continues an unfinished command; Ctrl+J (`\n`) always runs it.
        if may_continue
            && key == c_int::from(b'\r')
            && cfg.features.smart_enter
            && raw_line_opt
                .as_deref()
                .is_some_and(|l| parse_shell(l).needs_continuation)
        {
            (sym.rl_insert_text)(c"\n".as_ptr());
            return 0;
        }
        let live_aliases = sym.collect_aliases_map();

        let (line_opt, mut expanded_alias) =
            expand_before_accept(sym, raw_line_opt.clone(), &live_aliases, &cfg);

        // Repaint once with ghost suppressed so the expanded line renders cleanly with no ghost residue.
        let prev_expanded_prefix = {
            let mut st = lock_state();
            st.clear_suggestions();
            st.empty_prompt_prediction = None;
            st.post_fail_typo_fix = None;
            st.synced_this_prompt = false;
            st.config_checked_at = None;
            st.last_expanded_prefix.take()
        };
        if prev_expanded_prefix
            .as_deref()
            .is_some_and(|p| line_opt.as_deref().is_some_and(|l| l.starts_with(p)))
        {
            expanded_alias = true;
        }
        end_multiline_hints();
        suppress_ghost_and_redisplay();

        let tip = compute_alias_tip(&cfg, expanded_alias, line_opt.as_deref(), &live_aliases);
        let rc = (sym.rl_newline)(count, key);

        if let Some(ref line) = line_opt
            && !line.is_empty()
        {
            record_accepted_command(raw_line_opt.as_deref().unwrap_or(line.as_str()), line, &cfg);
        }

        if let Some((alias_name, alias_val)) = tip {
            print_alias_tip(sym, &alias_name, &alias_val, cfg.colors.ghost.as_deref());
        }
        rc
    }))
    .unwrap_or(0)
}

fn expand_before_accept(
    sym: &Symbols,
    mut line_opt: Option<String>,
    live_aliases: &HashMap<String, String>,
    cfg: &LumosConfig,
) -> (Option<String>, bool) {
    let mut expanded_alias = false;
    if let Some(ref line) = line_opt {
        let trimmed = trim_trailing_unescaped_whitespace(line);
        let expanded = expand_line(trimmed, live_aliases, cfg);
        let updated = if expanded.changed {
            Some(expanded.line)
        } else if trimmed.len() != line.len() {
            Some(trimmed.to_string())
        } else {
            None
        };
        if let Some(new_line) = updated
            && sym.replace_line_to_end(&new_line)
        {
            line_opt = Some(new_line);
            expanded_alias = expanded.expanded_alias;
        }
    }
    (line_opt, expanded_alias)
}

fn compute_alias_tip(
    cfg: &LumosConfig,
    expanded_alias: bool,
    line_opt: Option<&str>,
    live_aliases: &HashMap<String, String>,
) -> Option<(String, String)> {
    if !cfg.features.alias_remind || expanded_alias {
        return None;
    }
    let line = line_opt?;
    let pairs: Vec<(&str, &str)> = live_aliases
        .iter()
        .map(|(n, v)| (n.as_str(), v.as_str()))
        .collect();
    find_alias_tip(line, &pairs).map(|(n, v)| (n.to_string(), v.to_string()))
}

fn record_accepted_command(raw_line: &str, line: &str, cfg: &LumosConfig) {
    let histcontrol = shell_var(c"HISTCONTROL").unwrap_or_default();
    let histignore = shell_var(c"HISTIGNORE").unwrap_or_default();
    let ignored = should_ignore_history_line(
        raw_line,
        line,
        &histcontrol,
        &histignore,
        &cfg.history.ignore,
    );
    let secret = cfg.history.scrub_secrets && (contains_secret(raw_line) || contains_secret(line));
    if ignored || secret {
        lock_state().pending_execution = None;
        return;
    }

    let now = now_epoch();
    let started_at = Instant::now();
    let cwd = std::env::current_dir().ok();
    let cwd_str = cwd
        .as_deref()
        .map(|d| d.to_string_lossy().into_owned())
        .unwrap_or_default();
    let (actor, agent) =
        resolve_actor_and_agent(|name| CString::new(name).ok().and_then(|cs| shell_var(&cs)));
    let raw_trimmed = trim_trailing_unescaped_whitespace(raw_line);
    let raw_if_different = (raw_trimmed != line).then_some(raw_trimmed);

    let mut st = lock_state();
    let (git_root, scope) = cwd
        .as_deref()
        .map_or_else(|| (None, String::new()), |d| st.cached_repo_context_for(d));

    st.record_session_command(line, now);
    st.scoped_suggest
        .record(line, cwd.as_deref(), git_root.as_deref(), now);
    if cfg.history.enabled {
        st.history
            .record_in_memory(line, raw_if_different, &scope, now, 0);
        st.push_history_line_cache(line);
    }
    if cfg.features.frecency {
        st.stats
            .record_with_scope(line, (!scope.is_empty()).then_some(scope.as_str()), now);
        st.stats_seeded = true;
    }

    let host = st.hostname.clone();
    let session_id = st.session_id.clone();
    let event_id = if let Some(ref mut db) = st.db {
        db.record_execution(
            &ExecutionRecord {
                timestamp: now,
                duration_ms: None,
                exit_code: None,
                cwd: &cwd_str,
                git_root: git_root.as_deref(),
                scope: &scope,
                host: &host,
                session_id: &session_id,
                actor: &actor,
                agent: agent.as_deref(),
                raw_cmd: Some(raw_trimmed),
                expanded_cmd: line,
            },
            cfg.history.enabled,
            cfg.features.frecency,
            cfg.history.max_entries,
        )
        .ok()
        .flatten()
    } else {
        None
    };

    st.pending_execution = Some(PendingExecution {
        event_id,
        expanded_cmd: line.to_string(),
        timestamp: now,
        started_at,
        cwd,
        git_root,
    });
}

unsafe fn print_alias_tip(
    sym: &Symbols,
    alias_name: &str,
    alias_val: &str,
    muted_sgr: Option<&str>,
) {
    let outstream = unsafe { *sym.rl_outstream };
    if outstream.is_null() {
        return;
    }
    let prefix = if term_is_linux() {
        "alias:"
    } else {
        "💡 alias:"
    };
    let safe_name = sanitize_for_terminal(alias_name);
    let safe_val = sanitize_for_terminal(alias_val);
    let msg = if no_color_enabled() {
        format!("{prefix} {safe_name}='{safe_val}'\r\n")
    } else {
        let sgr = muted_sgr.unwrap_or("38;5;242");
        format!("\x1b[{sgr}m{prefix} {safe_name}='{safe_val}'\x1b[0m\r\n")
    };
    unsafe {
        let _ = libc::fwrite(msg.as_ptr().cast(), 1, msg.len(), outstream);
        let _ = libc::fflush(outstream);
    }
}
