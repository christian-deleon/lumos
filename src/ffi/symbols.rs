//! Runtime `dlsym(RTLD_DEFAULT, ...)` symbol resolution and thin Readline/Bash wrappers.

#![allow(unsafe_code)]

use std::collections::HashMap;
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::os::unix::process::CommandExt;
use std::process::Command;
use std::sync::OnceLock;

use crate::keybindings::KeymapId;

pub(super) const EXECUTION_SUCCESS: c_int = 0;
pub(super) const EXECUTION_FAILURE: c_int = 1;

const RL_ISFUNC: c_int = 0;
const RL_ISKMAP: c_int = 1;
const RL_ISMACR: c_int = 2;

#[derive(Clone)]
pub(super) enum SavedBinding {
    Func(RlCommandFn),
    Macro(CString),
    Unbound,
}

pub(super) enum RawBinding {
    Saved(SavedBinding),
    Keymap,
}

// Readline state flags that own the prompt/message area; skip overpainting while active.
pub(super) const RL_STATE_MOREINPUT: libc::c_ulong = 0x0000_0040;
pub(super) const RL_STATE_ISEARCH: libc::c_ulong = 0x0000_0080;
pub(super) const RL_STATE_NSEARCH: libc::c_ulong = 0x0000_0100;
pub(super) const RL_STATE_SEARCH: libc::c_ulong = 0x0000_0200;
pub(super) const RL_STATE_NUMERICARG: libc::c_ulong = 0x0000_0400;
pub(super) const RL_STATE_SIGHANDLER: libc::c_ulong = 0x0000_8000;
pub(super) const RL_STATE_VIMOTION: libc::c_ulong = 0x0010_0000;
pub(super) const RL_STATE_REDISPLAYING: libc::c_ulong = 0x0100_0000;
pub(super) const RL_STATE_READSTR: libc::c_ulong = 0x1000_0000;

#[repr(C)]
pub(super) struct HistEntry {
    pub(super) line: *const c_char,
    pub(super) timestamp: *const c_char,
    pub(super) data: *mut c_void,
}

#[repr(C)]
pub(super) struct AliasEntry {
    pub(super) name: *const c_char,
    pub(super) value: *const c_char,
    pub(super) flags: c_char,
}

pub(super) type VoidFn = unsafe extern "C" fn();
pub(super) type VIntFn = unsafe extern "C" fn(c_int);
pub(super) type RlCommandFn = unsafe extern "C" fn(c_int, c_int) -> c_int;
pub(super) type DisplayMatchesFn = unsafe extern "C" fn(*mut *mut c_char, c_int, c_int);

/// Readline calls that replace the prompt in the middle of an edit (all in Readline 8.0+).
pub(super) struct PromptSwap {
    pub(super) set_prompt: unsafe extern "C" fn(*const c_char) -> c_int,
    /// Makes the next redisplay start over and print the whole prompt, header rows included.
    pub(super) reset_line_state: unsafe extern "C" fn() -> c_int,
    /// Erases the rows Readline drew for the buffer and leaves the cursor on the prompt's last row.
    pub(super) clear_visible_line: unsafe extern "C" fn() -> c_int,
}

pub(super) struct Symbols {
    pub(super) rl_redisplay_function: *mut Option<VoidFn>,
    pub(super) rl_redisplay: VoidFn,
    pub(super) rl_redisplay_after_sigwinch: Option<VoidFn>,
    pub(super) rl_handling_signal: Option<*mut c_int>,
    pub(super) rl_library_version: Option<*mut *const c_char>,
    pub(super) rl_forced_update_display: unsafe extern "C" fn() -> c_int,
    pub(super) rl_line_buffer: *mut *mut c_char,
    pub(super) rl_point: *mut c_int,
    pub(super) rl_end: *mut c_int,
    pub(super) rl_prompt: *mut *const c_char,
    pub(super) rl_display_prompt: *mut *const c_char,
    pub(super) rl_readline_state: *mut libc::c_ulong,
    pub(super) rl_pending_input: Option<*mut c_int>,
    pub(super) rl_outstream: *mut *mut libc::FILE,
    pub(super) rl_screenwidth: *mut c_int,
    pub(super) rl_screenheight: Option<*mut c_int>,
    pub(super) prompt_swap: Option<PromptSwap>,
    pub(super) rl_editing_mode: Option<*const c_int>,
    /// Screen row of the cursor within Readline's display; row 0 is the prompt's last row.
    pub(super) rl_last_v_pos: Option<*const c_int>,
    pub(super) rl_insert_text: unsafe extern "C" fn(*const c_char) -> c_int,
    pub(super) rl_delete_text: unsafe extern "C" fn(c_int, c_int) -> c_int,
    pub(super) rl_replace_line: unsafe extern "C" fn(*const c_char, c_int),
    pub(super) rl_bind_keyseq: unsafe extern "C" fn(*const c_char, RlCommandFn) -> c_int,
    pub(super) rl_get_keymap_by_name: Option<unsafe extern "C" fn(*const c_char) -> *mut c_void>,
    pub(super) rl_get_keymap: Option<unsafe extern "C" fn() -> *mut c_void>,
    pub(super) rl_bind_keyseq_in_map:
        Option<unsafe extern "C" fn(*const c_char, RlCommandFn, *mut c_void) -> c_int>,
    pub(super) rl_generic_bind:
        Option<unsafe extern "C" fn(c_int, *const c_char, *mut c_char, *mut c_void) -> c_int>,
    pub(super) rl_function_of_keyseq_len:
        Option<unsafe extern "C" fn(*const c_char, usize, *mut c_void, *mut c_int) -> *mut c_void>,
    pub(super) rl_function_of_keyseq:
        Option<unsafe extern "C" fn(*const c_char, *mut c_void, *mut c_int) -> *mut c_void>,
    pub(super) rl_executing_keyseq: Option<*const *const c_char>,
    pub(super) rl_key_sequence_length: Option<*const c_int>,
    pub(super) rl_trim_arg_from_keyseq:
        Option<unsafe extern "C" fn(*const c_char, usize, *mut c_void) -> c_int>,
    pub(super) rl_insert: Option<RlCommandFn>,
    pub(super) rl_push_macro_input: Option<unsafe extern "C" fn(*mut c_char)>,
    pub(super) rl_forward_char: RlCommandFn,
    pub(super) rl_forward_word: RlCommandFn,
    pub(super) rl_beg_of_line: Option<RlCommandFn>,
    pub(super) rl_end_of_line: Option<RlCommandFn>,
    pub(super) rl_newline: RlCommandFn,
    pub(super) rl_get_previous_history: RlCommandFn,
    pub(super) rl_get_next_history: RlCommandFn,
    pub(super) rl_reverse_search_history: Option<RlCommandFn>,
    pub(super) rl_complete: RlCommandFn,
    pub(super) rl_last_func: Option<*mut Option<RlCommandFn>>,
    pub(super) rl_completion_display_matches_hook: *mut Option<DisplayMatchesFn>,
    pub(super) rl_display_match_list: DisplayMatchesFn,
    pub(super) rl_filename_completion_desired: *mut c_int,
    pub(super) rl_deprep_term_function: *mut Option<VoidFn>,
    pub(super) rl_deprep_terminal: VoidFn,
    pub(super) rl_prep_term_function: *mut Option<VIntFn>,
    pub(super) rl_prep_terminal: VIntFn,
    pub(super) history_list: unsafe extern "C" fn() -> *const *const HistEntry,
    pub(super) remove_history: Option<unsafe extern "C" fn(c_int) -> *mut HistEntry>,
    pub(super) free_history_entry: Option<unsafe extern "C" fn(*mut HistEntry) -> *mut c_void>,
    pub(super) bash_readline_initialized: *mut c_int,
    pub(super) initialize_readline: VoidFn,
    pub(super) find_shell_builtin: unsafe extern "C" fn(*const c_char) -> *const c_void,
    pub(super) find_function: unsafe extern "C" fn(*const c_char) -> *const c_void,
    pub(super) find_alias: unsafe extern "C" fn(*const c_char) -> *const AliasEntry,
    pub(super) all_aliases: Option<unsafe extern "C" fn() -> *mut *const AliasEntry>,
    pub(super) xmalloc: Option<unsafe extern "C" fn(usize) -> *mut c_void>,
    pub(super) xfree: Option<unsafe extern "C" fn(*mut c_void)>,
    pub(super) get_string_value: unsafe extern "C" fn(*const c_char) -> *const c_char,
    pub(super) last_command_exit_value: Option<*mut c_int>,
    pub(super) executing_builtin: Option<*const c_int>,
    pub(super) need_here_doc: Option<*const c_int>,
    pub(super) here_doc_first_line: Option<*const c_int>,
    pub(super) current_prompt_string: Option<*const *const c_char>,
    pub(super) ps1_prompt: Option<*const *const c_char>,
    pub(super) ps2_prompt: Option<*const *const c_char>,
}

unsafe impl Send for Symbols {}
unsafe impl Sync for Symbols {}

static SYMBOLS: OnceLock<Option<Symbols>> = OnceLock::new();

pub(super) fn symbols() -> Option<&'static Symbols> {
    SYMBOLS
        .get_or_init(|| unsafe { resolve_symbols() })
        .as_ref()
}

unsafe fn lookup(name: &CStr) -> Option<*mut c_void> {
    let ptr = unsafe { libc::dlsym(libc::RTLD_DEFAULT, name.as_ptr()) };
    (!ptr.is_null()).then_some(ptr)
}

macro_rules! sym_ptr {
    ($cstr:literal, $ty:ty) => {
        unsafe { lookup($cstr)?.cast::<$ty>() }
    };
}

macro_rules! sym_fn {
    ($cstr:literal, $ty:ty) => {
        unsafe { std::mem::transmute::<*mut c_void, $ty>(lookup($cstr)?) }
    };
}

macro_rules! opt_sym_fn {
    ($cstr:literal, $ty:ty) => {
        unsafe { lookup($cstr).map(|p| std::mem::transmute::<*mut c_void, $ty>(p)) }
    };
}

unsafe fn resolve_prompt_swap() -> Option<PromptSwap> {
    Some(PromptSwap {
        set_prompt: sym_fn!(
            c"rl_set_prompt",
            unsafe extern "C" fn(*const c_char) -> c_int
        ),
        reset_line_state: sym_fn!(c"rl_reset_line_state", unsafe extern "C" fn() -> c_int),
        clear_visible_line: sym_fn!(c"rl_clear_visible_line", unsafe extern "C" fn() -> c_int),
    })
}

#[allow(clippy::too_many_lines)]
unsafe fn resolve_symbols() -> Option<Symbols> {
    Some(Symbols {
        rl_redisplay_function: sym_ptr!(c"rl_redisplay_function", Option<VoidFn>),
        rl_redisplay: sym_fn!(c"rl_redisplay", VoidFn),
        rl_redisplay_after_sigwinch: opt_sym_fn!(c"_rl_redisplay_after_sigwinch", VoidFn),
        rl_handling_signal: unsafe {
            lookup(c"_rl_handling_signal").map(<*mut c_void>::cast::<c_int>)
        },
        rl_library_version: unsafe {
            lookup(c"rl_library_version").map(<*mut c_void>::cast::<*const c_char>)
        },
        rl_forced_update_display: sym_fn!(
            c"rl_forced_update_display",
            unsafe extern "C" fn() -> c_int
        ),
        rl_line_buffer: sym_ptr!(c"rl_line_buffer", *mut c_char),
        rl_point: sym_ptr!(c"rl_point", c_int),
        rl_end: sym_ptr!(c"rl_end", c_int),
        rl_prompt: sym_ptr!(c"rl_prompt", *const c_char),
        rl_display_prompt: sym_ptr!(c"rl_display_prompt", *const c_char),
        rl_readline_state: sym_ptr!(c"rl_readline_state", libc::c_ulong),
        rl_pending_input: unsafe { lookup(c"rl_pending_input").map(<*mut c_void>::cast::<c_int>) },
        rl_outstream: sym_ptr!(c"rl_outstream", *mut libc::FILE),
        rl_screenwidth: sym_ptr!(c"_rl_screenwidth", c_int),
        rl_screenheight: unsafe { lookup(c"_rl_screenheight").map(<*mut c_void>::cast::<c_int>) },
        prompt_swap: unsafe { resolve_prompt_swap() },
        rl_last_v_pos: unsafe { lookup(c"_rl_last_v_pos").map(|p| p.cast::<c_int>().cast_const()) },
        rl_editing_mode: unsafe {
            lookup(c"rl_editing_mode").map(|p| p.cast::<c_int>().cast_const())
        },
        rl_insert_text: sym_fn!(
            c"rl_insert_text",
            unsafe extern "C" fn(*const c_char) -> c_int
        ),
        rl_delete_text: sym_fn!(
            c"rl_delete_text",
            unsafe extern "C" fn(c_int, c_int) -> c_int
        ),
        rl_replace_line: sym_fn!(
            c"rl_replace_line",
            unsafe extern "C" fn(*const c_char, c_int)
        ),
        rl_bind_keyseq: sym_fn!(
            c"rl_bind_keyseq",
            unsafe extern "C" fn(*const c_char, RlCommandFn) -> c_int
        ),
        rl_get_keymap_by_name: opt_sym_fn!(
            c"rl_get_keymap_by_name",
            unsafe extern "C" fn(*const c_char) -> *mut c_void
        ),
        rl_get_keymap: opt_sym_fn!(c"rl_get_keymap", unsafe extern "C" fn() -> *mut c_void),
        rl_bind_keyseq_in_map: opt_sym_fn!(
            c"rl_bind_keyseq_in_map",
            unsafe extern "C" fn(*const c_char, RlCommandFn, *mut c_void) -> c_int
        ),
        rl_generic_bind: opt_sym_fn!(
            c"rl_generic_bind",
            unsafe extern "C" fn(c_int, *const c_char, *mut c_char, *mut c_void) -> c_int
        ),
        rl_function_of_keyseq_len: opt_sym_fn!(
            c"rl_function_of_keyseq_len",
            unsafe extern "C" fn(*const c_char, usize, *mut c_void, *mut c_int) -> *mut c_void
        ),
        rl_function_of_keyseq: opt_sym_fn!(
            c"rl_function_of_keyseq",
            unsafe extern "C" fn(*const c_char, *mut c_void, *mut c_int) -> *mut c_void
        ),
        rl_executing_keyseq: unsafe {
            lookup(c"rl_executing_keyseq").map(|p| p.cast_const().cast::<*const c_char>())
        },
        rl_key_sequence_length: unsafe {
            lookup(c"rl_key_sequence_length").map(|p| p.cast_const().cast::<c_int>())
        },
        rl_trim_arg_from_keyseq: opt_sym_fn!(
            c"rl_trim_arg_from_keyseq",
            unsafe extern "C" fn(*const c_char, usize, *mut c_void) -> c_int
        ),
        rl_insert: opt_sym_fn!(c"rl_insert", RlCommandFn),
        rl_push_macro_input: opt_sym_fn!(c"rl_push_macro_input", unsafe extern "C" fn(*mut c_char)),
        rl_forward_char: sym_fn!(c"rl_forward_char", RlCommandFn),
        rl_forward_word: sym_fn!(c"rl_forward_word", RlCommandFn),
        rl_beg_of_line: opt_sym_fn!(c"rl_beg_of_line", RlCommandFn),
        rl_end_of_line: opt_sym_fn!(c"rl_end_of_line", RlCommandFn),
        rl_newline: sym_fn!(c"rl_newline", RlCommandFn),
        rl_get_previous_history: sym_fn!(c"rl_get_previous_history", RlCommandFn),
        rl_get_next_history: sym_fn!(c"rl_get_next_history", RlCommandFn),
        rl_reverse_search_history: opt_sym_fn!(c"rl_reverse_search_history", RlCommandFn),
        rl_complete: sym_fn!(c"rl_complete", RlCommandFn),
        rl_last_func: unsafe {
            lookup(c"rl_last_func").map(<*mut c_void>::cast::<Option<RlCommandFn>>)
        },
        rl_completion_display_matches_hook: sym_ptr!(
            c"rl_completion_display_matches_hook",
            Option<DisplayMatchesFn>
        ),
        rl_display_match_list: sym_fn!(c"rl_display_match_list", DisplayMatchesFn),
        rl_filename_completion_desired: sym_ptr!(c"rl_filename_completion_desired", c_int),
        rl_deprep_term_function: sym_ptr!(c"rl_deprep_term_function", Option<VoidFn>),
        rl_deprep_terminal: sym_fn!(c"rl_deprep_terminal", VoidFn),
        rl_prep_term_function: sym_ptr!(c"rl_prep_term_function", Option<VIntFn>),
        rl_prep_terminal: sym_fn!(c"rl_prep_terminal", VIntFn),
        history_list: sym_fn!(
            c"history_list",
            unsafe extern "C" fn() -> *const *const HistEntry
        ),
        remove_history: opt_sym_fn!(
            c"remove_history",
            unsafe extern "C" fn(c_int) -> *mut HistEntry
        ),
        free_history_entry: opt_sym_fn!(
            c"free_history_entry",
            unsafe extern "C" fn(*mut HistEntry) -> *mut c_void
        ),
        bash_readline_initialized: sym_ptr!(c"bash_readline_initialized", c_int),
        initialize_readline: sym_fn!(c"initialize_readline", VoidFn),
        find_shell_builtin: sym_fn!(
            c"find_shell_builtin",
            unsafe extern "C" fn(*const c_char) -> *const c_void
        ),
        find_function: sym_fn!(
            c"find_function",
            unsafe extern "C" fn(*const c_char) -> *const c_void
        ),
        find_alias: sym_fn!(
            c"find_alias",
            unsafe extern "C" fn(*const c_char) -> *const AliasEntry
        ),
        all_aliases: opt_sym_fn!(
            c"all_aliases",
            unsafe extern "C" fn() -> *mut *const AliasEntry
        ),
        xmalloc: opt_sym_fn!(c"xmalloc", unsafe extern "C" fn(usize) -> *mut c_void),
        xfree: opt_sym_fn!(c"xfree", unsafe extern "C" fn(*mut c_void)),
        get_string_value: sym_fn!(
            c"get_string_value",
            unsafe extern "C" fn(*const c_char) -> *const c_char
        ),
        last_command_exit_value: unsafe {
            lookup(c"last_command_exit_value").map(<*mut c_void>::cast::<c_int>)
        },
        executing_builtin: unsafe {
            lookup(c"executing_builtin").map(|p| p.cast_const().cast::<c_int>())
        },
        need_here_doc: unsafe { lookup(c"need_here_doc").map(|p| p.cast_const().cast::<c_int>()) },
        here_doc_first_line: unsafe {
            lookup(c"here_doc_first_line").map(|p| p.cast_const().cast::<c_int>())
        },
        current_prompt_string: unsafe {
            lookup(c"current_prompt_string").map(|p| p.cast_const().cast::<*const c_char>())
        },
        ps1_prompt: unsafe {
            lookup(c"ps1_prompt").map(|p| p.cast_const().cast::<*const c_char>())
        },
        ps2_prompt: unsafe {
            lookup(c"ps2_prompt").map(|p| p.cast_const().cast::<*const c_char>())
        },
    })
}

/// Pin this shared object in process memory so `enable -d lumos` cannot unmap code pages
/// while Readline still holds any keymap or callback references.
pub(super) fn pin_self_dso() {
    let mut info: libc::Dl_info = unsafe { std::mem::zeroed() };
    let addr = (pin_self_dso as *const ()).cast::<c_void>();
    if unsafe { libc::dladdr(addr, &raw mut info) } != 0 && !info.dli_fname.is_null() {
        unsafe {
            let _ = libc::dlopen(info.dli_fname, libc::RTLD_NOLOAD | libc::RTLD_NODELETE);
        }
    }
}

pub(super) fn effective_uid() -> u32 {
    unsafe { libc::geteuid() }
}

pub(super) fn is_effective_root() -> bool {
    effective_uid() == 0
}

/// Run `f` while blocking asynchronous process signals on the calling thread so spawned worker
/// threads inherit a masked signal set and Bash's single-threaded signal handlers only run on the
/// main thread.
pub(super) fn with_blocked_async_signals<T>(f: impl FnOnce() -> T) -> T {
    struct MaskGuard {
        old: libc::sigset_t,
        active: bool,
    }
    impl Drop for MaskGuard {
        fn drop(&mut self) {
            if self.active {
                unsafe {
                    libc::pthread_sigmask(
                        libc::SIG_SETMASK,
                        &raw const self.old,
                        std::ptr::null_mut(),
                    );
                }
            }
        }
    }

    let mut block: libc::sigset_t = unsafe { std::mem::zeroed() };
    let mut old: libc::sigset_t = unsafe { std::mem::zeroed() };
    let active = unsafe {
        libc::sigfillset(&raw mut block);
        libc::sigdelset(&raw mut block, libc::SIGBUS);
        libc::sigdelset(&raw mut block, libc::SIGFPE);
        libc::sigdelset(&raw mut block, libc::SIGILL);
        libc::sigdelset(&raw mut block, libc::SIGSEGV);
        libc::pthread_sigmask(libc::SIG_BLOCK, &raw const block, &raw mut old) == 0
    };
    let _guard = MaskGuard { old, active };
    f()
}

pub(super) fn spawn_masked_thread<F, T>(
    name: &str,
    f: F,
) -> std::io::Result<std::thread::JoinHandle<T>>
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    with_blocked_async_signals(|| std::thread::Builder::new().name(name.to_string()).spawn(f))
}

/// Configure a probe child process to run with an unblocked signal mask in its own detached
/// session/process group (no `/dev/tty` access, killable as a group).
pub(super) fn configure_isolated_probe_command(cmd: &mut Command) {
    unsafe {
        cmd.pre_exec(|| {
            let mut empty: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&raw mut empty);
            libc::pthread_sigmask(libc::SIG_SETMASK, &raw const empty, std::ptr::null_mut());
            let _ = libc::setsid();
            Ok(())
        });
    }
}

pub(super) fn kill_process_group(pgid: u32) {
    if let Ok(pid) = libc::pid_t::try_from(pgid)
        && pid > 0
    {
        unsafe {
            let _ = libc::kill(-pid, libc::SIGKILL);
        }
    }
}

pub(super) fn is_interactive_tty() -> bool {
    unsafe { libc::isatty(libc::STDIN_FILENO) != 0 && libc::isatty(libc::STDOUT_FILENO) != 0 }
}

/// Non-blocking check for queued input (fast typing bursts or pastes) so redisplay can skip
/// intermediate overlay work until Readline finishes draining pending bytes.
pub(super) fn has_pending_input(sym: &Symbols) -> bool {
    if let Some(ptr) = sym.rl_pending_input
        && unsafe { *ptr != 0 }
    {
        return true;
    }
    let mut pfd = libc::pollfd {
        fd: libc::STDIN_FILENO,
        events: libc::POLLIN,
        revents: 0,
    };
    let rc = unsafe { libc::poll(&raw mut pfd, 1, 0) };
    rc > 0 && (pfd.revents & libc::POLLIN) != 0
}

pub(super) fn term_is_dumb() -> bool {
    shell_var(c"TERM").is_some_and(|t| t.eq_ignore_ascii_case("dumb"))
}

pub(super) fn term_is_linux() -> bool {
    shell_var(c"TERM").is_some_and(|t| t.eq_ignore_ascii_case("linux"))
}

pub(super) fn no_color_enabled() -> bool {
    shell_var(c"NO_COLOR").is_some_and(|v| !v.is_empty())
}

pub(super) fn shell_var(name: &CStr) -> Option<String> {
    if let Some(sym) = symbols() {
        let ptr = unsafe { (sym.get_string_value)(name.as_ptr()) };
        if !ptr.is_null() {
            return Some(
                unsafe { CStr::from_ptr(ptr) }
                    .to_string_lossy()
                    .into_owned(),
            );
        }
    }
    name.to_str().ok().and_then(|k| std::env::var(k).ok())
}

pub(super) fn current_hostname() -> String {
    let mut buf = [0u8; 256];
    let rc = unsafe { libc::gethostname(buf.as_mut_ptr().cast::<c_char>(), buf.len()) };
    if rc == 0 {
        buf[255] = 0;
        if let Ok(cstr) = CStr::from_bytes_until_nul(&buf)
            && let Ok(name) = cstr.to_str()
            && !name.is_empty()
        {
            return name.to_string();
        }
    }
    shell_var(c"HOSTNAME").unwrap_or_default()
}

impl Symbols {
    /// Returns `true` only when Bash is reading a top-level command at the primary `PS1` prompt
    /// (not `read -e`, heredoc bodies, or `PS2` continuation lines).
    pub(super) fn is_primary_prompt(&self) -> bool {
        let rl_state = unsafe { *self.rl_readline_state };
        if (rl_state & RL_STATE_READSTR) != 0 {
            return false;
        }
        if self.executing_builtin.is_some_and(|p| unsafe { *p != 0 }) {
            return false;
        }
        if self.need_here_doc.is_some_and(|p| unsafe { *p != 0 })
            || self.here_doc_first_line.is_some_and(|p| unsafe { *p != 0 })
        {
            return false;
        }
        if let (Some(cur_p), Some(ps1_p), Some(ps2_p)) =
            (self.current_prompt_string, self.ps1_prompt, self.ps2_prompt)
        {
            let (cur, p1, p2) = unsafe { (*cur_p, *ps1_p, *ps2_p) };
            if !cur.is_null() && !p2.is_null() && cur == p2 && p1 != p2 {
                return false;
            }
            if !p1.is_null() && cur != p1 {
                return false;
            }
        }
        true
    }

    pub(super) fn readline_version(&self) -> Option<String> {
        let ptr = unsafe { *self.rl_library_version? };
        if ptr.is_null() {
            return None;
        }
        Some(
            unsafe { CStr::from_ptr(ptr) }
                .to_string_lossy()
                .into_owned(),
        )
    }

    pub(super) fn is_redisplay_hook_active(&self, expected: VoidFn) -> bool {
        let cur = unsafe { *self.rl_redisplay_function };
        cur.is_some_and(|f| std::ptr::fn_addr_eq(f, expected))
    }

    pub(super) fn get_var(&self, name: &CStr) -> String {
        let p = unsafe { (self.get_string_value)(name.as_ptr()) };
        if p.is_null() {
            String::new()
        } else {
            unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned()
        }
    }

    pub(super) fn has_alias(&self, word: &CStr) -> bool {
        unsafe { !(self.find_alias)(word.as_ptr()).is_null() }
    }

    pub(super) fn has_function(&self, word: &CStr) -> bool {
        unsafe { !(self.find_function)(word.as_ptr()).is_null() }
    }

    pub(super) fn has_builtin(&self, word: &CStr) -> bool {
        unsafe { !(self.find_shell_builtin)(word.as_ptr()).is_null() }
    }

    pub(super) fn ensure_readline_initialized(&self) {
        unsafe {
            if *self.bash_readline_initialized == 0 {
                (self.initialize_readline)();
            }
        }
    }

    pub(super) fn install_hooks(&self, redisplay: VoidFn, display_matches: DisplayMatchesFn) {
        unsafe {
            *self.rl_redisplay_function = Some(redisplay);
            *self.rl_completion_display_matches_hook = Some(display_matches);
        }
    }

    pub(super) fn uninstall_hooks(&self) {
        unsafe {
            *self.rl_redisplay_function = Some(self.rl_redisplay);
            *self.rl_completion_display_matches_hook = None;
        }
    }

    pub(super) fn bind_keyseq(&self, seq: &CStr, handler: RlCommandFn) {
        unsafe {
            (self.rl_bind_keyseq)(seq.as_ptr(), handler);
        }
    }

    pub(super) fn bind_keyseq_in_map(&self, map_name: &CStr, seq: &CStr, handler: RlCommandFn) {
        if let (Some(get_map), Some(bind_in_map)) =
            (self.rl_get_keymap_by_name, self.rl_bind_keyseq_in_map)
        {
            let map = unsafe { get_map(map_name.as_ptr()) };
            if !map.is_null() {
                unsafe {
                    bind_in_map(seq.as_ptr(), handler, map);
                }
                return;
            }
        }
        self.bind_keyseq(seq, handler);
    }

    pub(super) fn supports_nul_keyseq_query(&self) -> bool {
        self.rl_function_of_keyseq_len.is_some()
    }

    fn keymap_ptr(&self, map: KeymapId) -> Option<*mut c_void> {
        let get_map = self.rl_get_keymap_by_name?;
        let ptr = unsafe { get_map(map.c_name().as_ptr()) };
        (!ptr.is_null()).then_some(ptr)
    }

    fn alloc_readline_cstr(&self, cstr: &CStr) -> Option<*mut c_char> {
        let bytes = cstr.to_bytes_with_nul();
        let raw = if let Some(xm) = self.xmalloc {
            unsafe { xm(bytes.len()) }
        } else {
            unsafe { libc::malloc(bytes.len()) }
        };
        if raw.is_null() {
            return None;
        }
        unsafe {
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), raw.cast::<u8>(), bytes.len());
        }
        Some(raw.cast::<c_char>())
    }

    pub(super) fn read_binding_in_map(
        &self,
        map: KeymapId,
        raw_bytes: &[u8],
    ) -> Option<RawBinding> {
        let map_ptr = self.keymap_ptr(map)?;
        let mut entry_type: c_int = -1;
        let ptr = if let Some(fn_len) = self.rl_function_of_keyseq_len {
            unsafe {
                fn_len(
                    raw_bytes.as_ptr().cast::<c_char>(),
                    raw_bytes.len(),
                    map_ptr,
                    &raw mut entry_type,
                )
            }
        } else {
            let fn_cstr = self.rl_function_of_keyseq?;
            let cstr = CString::new(raw_bytes).ok()?;
            unsafe { fn_cstr(cstr.as_ptr(), map_ptr, &raw mut entry_type) }
        };

        if ptr.is_null() {
            return if entry_type == RL_ISKMAP {
                Some(RawBinding::Keymap)
            } else {
                Some(RawBinding::Saved(SavedBinding::Unbound))
            };
        }

        match entry_type {
            RL_ISKMAP => Some(RawBinding::Keymap),
            RL_ISMACR => {
                let cstr = unsafe { CStr::from_ptr(ptr.cast::<c_char>()) }.to_owned();
                Some(RawBinding::Saved(SavedBinding::Macro(cstr)))
            }
            _ => {
                let func = unsafe { std::mem::transmute::<*mut c_void, RlCommandFn>(ptr) };
                Some(RawBinding::Saved(SavedBinding::Func(func)))
            }
        }
    }

    pub(super) fn restore_binding_in_map(
        &self,
        map: KeymapId,
        rl_keyseq: &str,
        saved: &SavedBinding,
    ) -> bool {
        let Ok(c_seq) = CString::new(rl_keyseq) else {
            return false;
        };
        if let (Some(map_ptr), Some(generic_bind)) = (self.keymap_ptr(map), self.rl_generic_bind) {
            return match saved {
                SavedBinding::Func(func) => unsafe {
                    generic_bind(
                        RL_ISFUNC,
                        c_seq.as_ptr(),
                        (*func as *const ()).cast_mut().cast::<c_char>(),
                        map_ptr,
                    ) == 0
                },
                SavedBinding::Unbound => unsafe {
                    generic_bind(RL_ISFUNC, c_seq.as_ptr(), std::ptr::null_mut(), map_ptr) == 0
                },
                SavedBinding::Macro(cstr) => {
                    let Some(buf) = self.alloc_readline_cstr(cstr) else {
                        return false;
                    };
                    // `rl_generic_bind(ISMACR, ...)` takes ownership of `buf` and calls `xfree(buf)`
                    // even if keyseq translation fails (-1).
                    unsafe { generic_bind(RL_ISMACR, c_seq.as_ptr(), buf, map_ptr) == 0 }
                }
            };
        }
        if let SavedBinding::Func(func) = saved {
            self.bind_keyseq_in_map(map.c_name(), &c_seq, *func);
            return true;
        }
        false
    }

    pub(super) fn push_macro(&self, cstr: &CStr) {
        if let Some(push_fn) = self.rl_push_macro_input
            && let Some(buf) = self.alloc_readline_cstr(cstr)
        {
            unsafe {
                push_fn(buf);
            }
        }
    }

    pub(super) fn is_self_insert(&self, func: RlCommandFn) -> bool {
        self.rl_insert
            .is_some_and(|ins| std::ptr::fn_addr_eq(func, ins))
    }

    /// Map Readline's own beginning/end-of-line commands to the line-aware motion Lumos applies
    /// in multi-line buffers.
    pub(super) fn line_edge_motion(&self, func: RlCommandFn) -> Option<super::keys::LineEdge> {
        let is = |cand: Option<RlCommandFn>| cand.is_some_and(|c| std::ptr::fn_addr_eq(func, c));
        if is(self.rl_beg_of_line) {
            Some(super::keys::LineEdge::Start)
        } else if is(self.rl_end_of_line) {
            Some(super::keys::LineEdge::End)
        } else {
            None
        }
    }

    pub(super) fn reset_last_func(&self) {
        if let Some(last_ptr) = self.rl_last_func {
            unsafe {
                *last_ptr = None;
            }
        }
    }

    pub(super) fn executing_key_context(&self) -> Option<(KeymapId, Vec<u8>)> {
        let active_map = unsafe { (self.rl_get_keymap?)() };
        if active_map.is_null() {
            return None;
        }
        let keymap = KeymapId::ALL
            .iter()
            .copied()
            .find(|&id| self.keymap_ptr(id) == Some(active_map))?;

        let seq_ptr = unsafe { *self.rl_executing_keyseq? };
        let len_raw = unsafe { *self.rl_key_sequence_length? };
        if seq_ptr.is_null() || len_raw <= 0 {
            return None;
        }
        let len = usize::try_from(len_raw).ok()?;
        let slice = unsafe { std::slice::from_raw_parts(seq_ptr.cast::<u8>(), len) };
        let start = self
            .rl_trim_arg_from_keyseq
            .and_then(|trim_fn| {
                let offset = unsafe { trim_fn(seq_ptr, len, active_map) };
                usize::try_from(offset).ok().filter(|&o| o < len)
            })
            .unwrap_or(0);
        Some((keymap, slice[start..len].to_vec()))
    }

    pub(super) fn current_buffer(&self) -> Option<(String, usize)> {
        let buf_ptr = unsafe { *self.rl_line_buffer };
        if buf_ptr.is_null() {
            return None;
        }
        let end = usize::try_from(unsafe { (*self.rl_end).max(0) }).unwrap_or(0);
        let point = usize::try_from(unsafe { (*self.rl_point).max(0) })
            .unwrap_or(0)
            .min(end);
        let slice = unsafe { std::slice::from_raw_parts(buf_ptr.cast::<u8>(), end) };
        let line = std::str::from_utf8(slice).ok()?.to_string();
        if !line.is_char_boundary(point) {
            return None;
        }
        Some((line, point))
    }

    pub(super) fn replace_line_to_end(&self, line: &str) -> bool {
        let Ok(c_line) = CString::new(line) else {
            return false;
        };
        unsafe {
            (self.rl_replace_line)(c_line.as_ptr(), 0);
            *self.rl_point = *self.rl_end;
        }
        true
    }

    pub(super) fn collect_history(&self) -> Vec<String> {
        let list_ptr = unsafe { (self.history_list)() };
        if list_ptr.is_null() {
            return Vec::new();
        }
        let mut out = Vec::new();
        let mut idx = 0usize;
        loop {
            let entry_ptr = unsafe { *list_ptr.add(idx) };
            if entry_ptr.is_null() {
                break;
            }
            let line_ptr = unsafe { (*entry_ptr).line };
            if !line_ptr.is_null()
                && let Ok(s) = unsafe { CStr::from_ptr(line_ptr) }.to_str()
            {
                out.push(s.to_string());
            }
            idx += 1;
        }
        out
    }

    pub(super) fn collect_history_with_timestamps(&self) -> Vec<(String, Option<u64>)> {
        let list_ptr = unsafe { (self.history_list)() };
        if list_ptr.is_null() {
            return Vec::new();
        }
        let mut out = Vec::new();
        let mut idx = 0usize;
        loop {
            let entry_ptr = unsafe { *list_ptr.add(idx) };
            if entry_ptr.is_null() {
                break;
            }
            let line_ptr = unsafe { (*entry_ptr).line };
            if !line_ptr.is_null()
                && let Ok(s) = unsafe { CStr::from_ptr(line_ptr) }.to_str()
            {
                let ts_ptr = unsafe { (*entry_ptr).timestamp };
                let ts = if ts_ptr.is_null() {
                    None
                } else {
                    unsafe { CStr::from_ptr(ts_ptr) }
                        .to_str()
                        .ok()
                        .and_then(|raw| {
                            raw.strip_prefix('#')
                                .unwrap_or(raw)
                                .trim()
                                .parse::<u64>()
                                .ok()
                        })
                };
                out.push((s.to_string(), ts));
            }
            idx += 1;
        }
        out
    }

    pub(super) fn remove_from_bash_history_list(&self, needle: &str) {
        let Some(remove_fn) = self.remove_history else {
            return;
        };
        let list_ptr = unsafe { (self.history_list)() };
        if list_ptr.is_null() {
            return;
        }
        let mut indices = Vec::new();
        let mut idx = 0usize;
        loop {
            let entry_ptr = unsafe { *list_ptr.add(idx) };
            if entry_ptr.is_null() {
                break;
            }
            let line_ptr = unsafe { (*entry_ptr).line };
            if !line_ptr.is_null()
                && let Ok(s) = unsafe { CStr::from_ptr(line_ptr) }.to_str()
                && s.trim_end_matches([' ', '\t']) == needle
            {
                indices.push(idx);
            }
            idx += 1;
        }
        for del_idx in indices.into_iter().rev() {
            if let Ok(pos) = c_int::try_from(del_idx) {
                let removed = unsafe { remove_fn(pos) };
                if !removed.is_null()
                    && let Some(free_fn) = self.free_history_entry
                {
                    unsafe {
                        let _ = free_fn(removed);
                    }
                }
            }
        }
    }

    pub(super) fn collect_aliases_map(&self) -> HashMap<String, String> {
        let mut map = HashMap::new();
        let Some(all_fn) = self.all_aliases else {
            return map;
        };
        let arr = unsafe { all_fn() };
        if arr.is_null() {
            return map;
        }
        let mut i = 0usize;
        loop {
            let entry = unsafe { *arr.add(i) };
            if entry.is_null() {
                break;
            }
            let name_ptr = unsafe { (*entry).name };
            let val_ptr = unsafe { (*entry).value };
            if !name_ptr.is_null() && !val_ptr.is_null() {
                let name = unsafe { CStr::from_ptr(name_ptr) }
                    .to_string_lossy()
                    .into_owned();
                let val = unsafe { CStr::from_ptr(val_ptr) }
                    .to_string_lossy()
                    .into_owned();
                map.insert(name, val);
            }
            i += 1;
        }
        unsafe {
            if let Some(xf) = self.xfree {
                xf(arr.cast());
            } else {
                libc::free(arr.cast());
            }
        }
        map
    }
}
