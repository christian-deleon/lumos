//! End-to-end PTY integration test driving a real interactive Bash 5+ process with `enable -f`.

#![cfg(unix)]
#![allow(unsafe_code)]

use std::fs;
use std::io::{Read, Write};
use std::os::fd::FromRawFd;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

fn shared_lib_path() -> PathBuf {
    let status = Command::new(env!("CARGO"))
        .args(["build", "--lib", "--quiet"])
        .status()
        .expect("cargo build --lib");
    assert!(status.success(), "cargo build --lib failed");

    let target_dir = std::env::var_os("CARGO_TARGET_DIR").map_or_else(
        || PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target"),
        PathBuf::from,
    );
    let debug_dir = target_dir.join("debug");

    for candidate in ["liblumos.so", "liblumos.dylib"] {
        let p = debug_dir.join(candidate);
        if p.exists() {
            return p;
        }
    }
    panic!("shared library not found in {}", debug_dir.display());
}

fn find_modern_bash() -> Option<PathBuf> {
    for candidate in [
        "/opt/homebrew/bin/bash",
        "/usr/local/bin/bash",
        "/usr/bin/bash",
        "/bin/bash",
    ] {
        let path = Path::new(candidate);
        if !path.exists() {
            continue;
        }
        let out = Command::new(path)
            .args(["-c", "printf '%s' \"${BASH_VERSINFO[0]}\""])
            .output()
            .ok()?;
        if let Ok(major_str) = std::str::from_utf8(&out.stdout)
            && let Ok(major) = major_str.trim().parse::<u32>()
            && major >= 5
        {
            return Some(path.to_path_buf());
        }
    }
    None
}

/// Shared CI runners can stall a freshly spawned bash for several seconds;
/// the wait returns as soon as the needle appears, so only failures pay for it.
const EXPECT_OUT_TIMEOUT: Duration = Duration::from_secs(15);

fn expect_out(master: &mut fs::File, transcript: &mut String, needle: &str) {
    let deadline = Instant::now() + EXPECT_OUT_TIMEOUT;
    let mut buf = [0u8; 4096];
    while Instant::now() < deadline {
        if transcript.contains(needle) {
            return;
        }
        let fd = std::os::fd::AsRawFd::as_raw_fd(master);
        let mut pfd = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        let ready = unsafe { libc::poll(&raw mut pfd, 1, 50) };
        if ready > 0 && (pfd.revents & libc::POLLIN) != 0 {
            match master.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => transcript.push_str(&String::from_utf8_lossy(&buf[..n])),
            }
        }
    }
    panic!("timed out waiting for {needle:?} in PTY transcript:\n{transcript}");
}

/// Wait for `output`, then for `prompt` after it: running a multi-line command reprints the
/// prompt row ahead of the output, so that earlier copy must not count as the next prompt.
fn expect_prompt_after(master: &mut fs::File, transcript: &mut String, output: &str, prompt: &str) {
    expect_out(master, transcript, output);
    let end = transcript.find(output).expect("output present") + output.len();
    transcript.drain(..end);
    expect_out(master, transcript, prompt);
}

/// Read whatever output is pending until the PTY has been quiet for 100ms.
fn drain_pending(master: &mut fs::File, transcript: &mut String) {
    let fd = std::os::fd::AsRawFd::as_raw_fd(master);
    let mut buf = [0u8; 4096];
    loop {
        let mut pfd = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        if unsafe { libc::poll(&raw mut pfd, 1, 100) } <= 0 || (pfd.revents & libc::POLLIN) == 0 {
            return;
        }
        match master.read(&mut buf) {
            Ok(0) | Err(_) => return,
            Ok(n) => transcript.push_str(&String::from_utf8_lossy(&buf[..n])),
        }
    }
}

fn spawn_pty_bash(bash: &Path, rc: &Path, home: &Path) -> (fs::File, std::process::Child) {
    let mut master_fd: libc::c_int = 0;
    let mut slave_fd: libc::c_int = 0;
    let mut ws = libc::winsize {
        ws_row: 24,
        ws_col: 100,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    let rc_pty = unsafe {
        libc::openpty(
            &raw mut master_fd,
            &raw mut slave_fd,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &raw mut ws,
        )
    };
    assert_eq!(rc_pty, 0, "openpty failed");

    let mut cmd = Command::new(bash);
    cmd.args(["--noprofile", "--rcfile"])
        .arg(rc)
        .arg("-i")
        .env("TERM", "xterm-256color")
        .env("HOME", home)
        .env("INPUTRC", "/dev/null")
        .env_remove("XDG_STATE_HOME")
        .env_remove("XDG_CONFIG_HOME")
        .env_remove("LUMOS_STATE_DIR")
        .env_remove("LUMOS_CONFIG");

    unsafe {
        cmd.pre_exec(move || {
            libc::close(master_fd);
            if libc::setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            #[allow(clippy::unnecessary_cast, clippy::cast_lossless)]
            let tiocsctty = libc::TIOCSCTTY as _;
            if libc::ioctl(slave_fd, tiocsctty, 0) == -1 {
                return Err(std::io::Error::last_os_error());
            }
            libc::dup2(slave_fd, 0);
            libc::dup2(slave_fd, 1);
            libc::dup2(slave_fd, 2);
            if slave_fd > 2 {
                libc::close(slave_fd);
            }
            Ok(())
        });
    }

    let child = cmd.spawn().expect("spawn bash");
    unsafe {
        libc::close(slave_fd);
    }
    let master = unsafe { fs::File::from_raw_fd(master_fd) };
    (master, child)
}

#[test]
fn interactive_bash_loads_lumos_and_exercises_ghost_prefix_and_alias_tip() {
    let Some(bash) = find_modern_bash() else {
        eprintln!("skipping PTY test: Bash 5+ not found");
        return;
    };
    let lib = shared_lib_path();
    let tmp = tempfile::tempdir().expect("tempdir");
    let hist = tmp.path().join("history");
    fs::write(&hist, "echo alpha_bravo_charlie\npwd\n").expect("seed history");

    let rc = tmp.path().join("bashrc");
    fs::write(
        &rc,
        format!(
            "PS1='LUMOS_PROMPT> '\n\
             HISTFILE='{}'\n\
             history -r\n\
             alias ehw='echo hello_world_alias'\n\
             enable -f '{}' lumos\n\
             lumos init\n\
             lumos status\n",
            hist.display(),
            lib.display()
        ),
    )
    .expect("write rc");

    let (mut master, mut child) = spawn_pty_bash(&bash, &rc, tmp.path());
    let mut transcript = String::new();

    expect_out(&mut master, &mut transcript, "attached=true");
    expect_out(&mut master, &mut transcript, "LUMOS_PROMPT> ");

    transcript.clear();
    master.write_all(b"echo alpha_").expect("type prefix");
    expect_out(&mut master, &mut transcript, "bravo_charlie");

    transcript.clear();
    master.write_all(b"\x1b[C\r").expect("accept ghost + enter");
    expect_out(&mut master, &mut transcript, "alpha_bravo_charlie\r\n");
    expect_out(&mut master, &mut transcript, "LUMOS_PROMPT> ");

    transcript.clear();
    master.write_all(b"pwd\r").expect("run pwd");
    expect_out(&mut master, &mut transcript, "LUMOS_PROMPT> ");
    transcript.clear();
    master.write_all(b"echo \x1b[A\r").expect("prefix up");
    expect_out(&mut master, &mut transcript, "alpha_bravo_charlie\r\n");
    expect_out(&mut master, &mut transcript, "LUMOS_PROMPT> ");

    transcript.clear();
    master.write_all(b"id\x1bs").expect("type id + Alt+S");
    expect_out(&mut master, &mut transcript, "sudo");
    master
        .write_all(b"\x1bs\x15")
        .expect("toggle sudo off + Ctrl-U");

    transcript.clear();
    master
        .write_all(b"echo hello_world_alias\r")
        .expect("run aliased cmd");
    expect_out(
        &mut master,
        &mut transcript,
        "alias: ehw='echo hello_world_alias'",
    );
    expect_out(&mut master, &mut transcript, "LUMOS_PROMPT> ");

    for forbidden in ["\x1b[>c", "\x1b[c", "\x1b[6n", "\x1bPtmux;"] {
        assert!(
            !transcript.contains(forbidden),
            "forbidden terminal query {forbidden:?} emitted!"
        );
    }

    let _ = master.write_all(b"exit\r");
    drop(master);
    let _ = child.kill();
    let _ = child.wait();
}

#[test]
fn interactive_bash_suggests_commands_subcommands_and_persists_frecency_stats() {
    let Some(bash) = find_modern_bash() else {
        eprintln!("skipping PTY test: Bash 5+ not found");
        return;
    };
    let lib = shared_lib_path();
    let tmp = tempfile::tempdir().expect("tempdir");
    let state_dir = tmp.path().join("state");
    let trees_dir = state_dir.join("trees");
    fs::create_dir_all(&trees_dir).expect("mkdir trees");
    fs::write(
        trees_dir.join("kubectl.tsv"),
        "# v2 mtime=1 size=1\nget\tDisplay resources\n",
    )
    .expect("seed kubectl tree");
    fs::write(
        trees_dir.join("flux.tsv"),
        "# v2 mtime=1 size=1\nresume\tResume resources\nresume kustomization\tResume kustomization\n",
    )
    .expect("seed flux tree");
    let rc = tmp.path().join("bashrc");
    fs::write(
        &rc,
        format!(
            "PS1='LUMOS_PROMPT> '\n\
             HISTFILE='{}'\n\
             export LUMOS_STATE_DIR='{}'\n\
             bind '\"\\C-i\": menu-complete'\n\
             enable -f '{}' lumos\n\
             lumos init\n\
             lumos status\n\
             bind -q menu-complete\n",
            tmp.path().join("empty_history").display(),
            state_dir.display(),
            lib.display()
        ),
    )
    .expect("write rc");

    let (mut master, mut child) = spawn_pty_bash(&bash, &rc, tmp.path());
    let mut transcript = String::new();

    expect_out(&mut master, &mut transcript, "frecency=true");
    // Lumos takes Tab over from the user's `menu-complete` so it can indent or open the picker.
    expect_out(
        &mut master,
        &mut transcript,
        "menu-complete is not bound to any keys",
    );
    expect_out(&mut master, &mut transcript, "LUMOS_PROMPT> ");

    // Cold-start command fallback: `print` -> `f` (`printf` builtin).
    transcript.clear();
    master.write_all(b"print").expect("type print");
    expect_out(&mut master, &mut transcript, "\x1b[0;38;5;242mf\x1b[0m");
    master.write_all(b"\x15").expect("clear line");

    // Cold-start subcommand fallback: `kubectl g` -> `et`.
    transcript.clear();
    master.write_all(b"kubectl g").expect("type kubectl g");
    expect_out(&mut master, &mut transcript, "\x1b[0;38;5;242met\x1b[0m");
    master.write_all(b"\x15").expect("clear line");

    // Cold-start nested subcommand fallback: `flux resume kus` -> `tomization`.
    transcript.clear();
    master
        .write_all(b"flux resume kus")
        .expect("type flux resume kus");
    expect_out(
        &mut master,
        &mut transcript,
        "\x1b[0;38;5;242mtomization\x1b[0m",
    );
    master.write_all(b"\x15").expect("clear line");

    // Execute a command and verify lumos.db records both history and frecency stats.
    transcript.clear();
    master
        .write_all(b"echo frecency_probe\r")
        .expect("run echo");
    expect_out(&mut master, &mut transcript, "frecency_probe\r\n");
    expect_out(&mut master, &mut transcript, "LUMOS_PROMPT> ");

    let mut db = lumos::db::StateDb::open(&state_dir.join("lumos.db")).expect("lumos.db persisted");
    let (hist, stats) = db.load_hot_cache().expect("load hot cache");
    assert!(hist.get("echo frecency_probe").is_some());
    assert!(
        stats
            .line_score("echo frecency_probe", lumos::stats::now_epoch())
            .is_some()
    );
    let events = db.recent_events(5).expect("recent events");
    let ev = events
        .iter()
        .find(|e| e.expanded_cmd == "echo frecency_probe")
        .expect("frecency_probe event");
    assert_eq!(ev.exit_code, Some(0));
    assert!(ev.duration_ms.is_some());
    assert_ne!(ev.session_id, "");
    assert_eq!(ev.actor, "human");
    assert!(ev.agent.is_none());

    let _ = master.write_all(b"exit\r");
    drop(master);
    let _ = child.kill();
    let _ = child.wait();
}

#[test]
fn interactive_bash_runs_structured_history_hygiene_and_exit_127_pruning() {
    let Some(bash) = find_modern_bash() else {
        eprintln!("skipping PTY test: Bash 5+ not found");
        return;
    };
    let lib = shared_lib_path();
    let tmp = tempfile::tempdir().expect("tempdir");
    let state_dir = tmp.path().join("state");
    let hist = tmp.path().join("bash_history");
    fs::write(&hist, "#100\nmyecho seeded_target\n").expect("seed bash_history");

    let rc = tmp.path().join("bashrc");
    fs::write(
        &rc,
        format!(
            "PS1='LUMOS_PROMPT> '\n\
             HISTFILE='{}'\n\
             export LUMOS_STATE_DIR='{}'\n\
             alias myecho='echo expanded_prefix'\n\
             enable -f '{}' lumos\n\
             lumos init\n\
             lumos status\n",
            hist.display(),
            state_dir.display(),
            lib.display()
        ),
    )
    .expect("write rc");

    let (mut master, mut child) = spawn_pty_bash(&bash, &rc, tmp.path());
    let mut transcript = String::new();

    expect_out(&mut master, &mut transcript, "history=1");
    expect_out(&mut master, &mut transcript, "LUMOS_PROMPT> ");

    // 1. Imported & expanded entry is persisted in lumos.db.
    let mut db = lumos::db::StateDb::open(&state_dir.join("lumos.db")).expect("lumos.db migrated");
    let (initial_hist, _) = db.load_hot_cache().expect("initial hot cache");
    assert!(
        initial_hist
            .get("echo expanded_prefix seeded_target")
            .is_some()
    );

    // 2. Alias-aware ghost suggestion: typing `myecho seed` suggests `ed_target`.
    transcript.clear();
    master.write_all(b"myecho seed").expect("type alias prefix");
    expect_out(&mut master, &mut transcript, "ed_target");
    master.write_all(b"\x15").expect("clear line");

    // 3. Running a nonexistent command (exit 127) auto-prunes it from lumos.db.
    transcript.clear();
    master
        .write_all(b"nonexistent_lumos_typo_999\r")
        .expect("run typo");
    expect_out(&mut master, &mut transcript, "LUMOS_PROMPT> ");

    // 4. Running a command with a literal secret executes cleanly but never lands in lumos.db.
    transcript.clear();
    master
        .write_all(b"GITHUB_TOKEN=ghp_1234567890abcdefghijklmnopqrstuvwx echo secret_ok\r")
        .expect("run secret cmd");
    expect_out(&mut master, &mut transcript, "secret_ok\r\n");
    expect_out(&mut master, &mut transcript, "LUMOS_PROMPT> ");

    // 5. Running a normal command persists to lumos.db with trailing whitespace trimmed.
    transcript.clear();
    master
        .write_all(b"echo kept_clean_cmd   \r")
        .expect("run clean cmd");
    expect_out(&mut master, &mut transcript, "kept_clean_cmd\r\n");
    expect_out(&mut master, &mut transcript, "LUMOS_PROMPT> ");

    let (final_hist, final_stats) = db.load_hot_cache().expect("final hot cache");
    assert!(final_hist.get("echo kept_clean_cmd").is_some());
    assert!(final_hist.get("nonexistent_lumos_typo_999").is_none());
    let events = db.recent_events(20).expect("events");
    assert!(
        !events
            .iter()
            .any(|e| e.expanded_cmd.contains("nonexistent_lumos_typo_999"))
    );
    assert!(
        !events
            .iter()
            .any(|e| e.expanded_cmd.contains("ghp_1234567890"))
    );
    assert!(
        !final_stats
            .iter_lines()
            .any(|(line, _)| line.contains("ghp_1234567890"))
    );

    let _ = master.write_all(b"exit\r");
    drop(master);
    let _ = child.kill();
    let _ = child.wait();
}

#[test]
fn enable_unload_and_vi_mode_do_not_crash_or_lose_keybindings() {
    let Some(bash) = find_modern_bash() else {
        eprintln!("skipping PTY test: Bash 5+ not found");
        return;
    };
    let lib = shared_lib_path();
    let tmp = tempfile::tempdir().expect("tempdir");

    // 1. `enable -d lumos` after `lumos init` must cleanly restore Readline without SIGSEGV.
    let rc_unload = tmp.path().join("bashrc_unload");
    fs::write(
        &rc_unload,
        format!(
            "PS1='UNLOAD_PROMPT> '\n\
             enable -f '{}' lumos\n\
             lumos init\n",
            lib.display()
        ),
    )
    .expect("write rc_unload");
    let (mut master, mut child) = spawn_pty_bash(&bash, &rc_unload, tmp.path());
    let mut transcript = String::new();
    expect_out(&mut master, &mut transcript, "UNLOAD_PROMPT> ");
    transcript.clear();
    master
        .write_all(b"enable -d lumos\recho ALIVE_AFTER_UNLOAD\r")
        .expect("unload + echo");
    expect_out(&mut master, &mut transcript, "ALIVE_AFTER_UNLOAD\r\n");
    let _ = master.write_all(b"exit\r");
    drop(master);
    let _ = child.kill();
    let _ = child.wait();

    // 2. Vi mode (even enabled after `lumos init`) must still bind Lumos in vi-insert & vi-command.
    let state_dir = tmp.path().join("vi_state");
    let rc_vi = tmp.path().join("bashrc_vi");
    fs::write(
        &rc_vi,
        format!(
            "PS1='VI_PROMPT> '\n\
             HISTFILE='{}'\n\
             export LUMOS_STATE_DIR='{}'\n\
             alias viexp='echo VI_EXPANDED_OK'\n\
             enable -f '{}' lumos\n\
             lumos init\n\
             set -o vi\n",
            tmp.path().join("vi_hist").display(),
            state_dir.display(),
            lib.display()
        ),
    )
    .expect("write rc_vi");
    let (mut master, mut child) = spawn_pty_bash(&bash, &rc_vi, tmp.path());
    let mut transcript = String::new();
    expect_out(&mut master, &mut transcript, "VI_PROMPT> ");
    transcript.clear();
    // Type alias, press Esc to enter vi-command mode, then press Enter.
    master.write_all(b"viexp\x1b\r").expect("vi normal enter");
    expect_out(&mut master, &mut transcript, "VI_EXPANDED_OK\r\n");
    expect_out(&mut master, &mut transcript, "VI_PROMPT> ");
    let mut vi_db = lumos::db::StateDb::open(&state_dir.join("lumos.db"))
        .expect("lumos.db recorded in vi mode");
    let (vi_hist, _) = vi_db.load_hot_cache().expect("vi hot cache");
    assert!(
        vi_hist.get("echo VI_EXPANDED_OK").is_some(),
        "expected vi-command Enter to expand and record command"
    );

    let _ = master.write_all(b"exit\r");
    drop(master);
    let _ = child.kill();
    let _ = child.wait();
}

#[test]
fn sigwinch_resize_redraws_multiline_prompt_in_place_without_extra_lines() {
    let Some(bash) = find_modern_bash() else {
        eprintln!("skipping PTY test: Bash 5+ not found");
        return;
    };
    let lib = shared_lib_path();
    let tmp = tempfile::tempdir().expect("tempdir");
    let rc = tmp.path().join("bashrc_sigwinch");
    fs::write(
        &rc,
        format!(
            "PS1=$'\\n\\001\\033[1;36m\\002SIGWINCH_PROMPT>\\001\\033[0m\\002 '\n\
             enable -f '{}' lumos\n\
             lumos init\n",
            lib.display()
        ),
    )
    .expect("write rc_sigwinch");

    let (mut master, mut child) = spawn_pty_bash(&bash, &rc, tmp.path());
    let mut transcript = String::new();
    expect_out(&mut master, &mut transcript, "SIGWINCH_PROMPT>");

    transcript.clear();
    let fd = std::os::fd::AsRawFd::as_raw_fd(&master);
    let ws = libc::winsize {
        ws_row: 24,
        ws_col: 80,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    #[allow(clippy::unnecessary_cast, clippy::cast_lossless)]
    let tiocswinsz = libc::TIOCSWINSZ as _;
    assert_eq!(unsafe { libc::ioctl(fd, tiocswinsz, &raw const ws) }, 0);
    let pgid = i32::try_from(child.id()).expect("child pid fits i32");
    assert_eq!(unsafe { libc::kill(-pgid, libc::SIGWINCH) }, 0);

    expect_out(&mut master, &mut transcript, "SIGWINCH_PROMPT>");
    assert!(
        !transcript.contains('\n'),
        "SIGWINCH redraw must not emit a newline (duplicating the prompt); got: {transcript:?}"
    );

    let _ = master.write_all(b"exit\r");
    drop(master);
    let _ = child.kill();
    let _ = child.wait();
}

#[test]
fn multiline_buffers_move_below_the_prompt_row_which_shows_key_hints_until_the_command_runs() {
    let Some(bash) = find_modern_bash() else {
        eprintln!("skipping PTY test: Bash 5+ not found");
        return;
    };
    let lib = shared_lib_path();
    let tmp = tempfile::tempdir().expect("tempdir");
    let rc = tmp.path().join("bashrc_ml_prompt");
    fs::write(
        &rc,
        format!(
            "PS1='MLP> '\n\
             enable -f '{}' lumos\n\
             lumos init\n",
            lib.display()
        ),
    )
    .expect("write rc");

    let (mut master, mut child) = spawn_pty_bash(&bash, &rc, tmp.path());
    let mut transcript = String::new();
    expect_out(&mut master, &mut transcript, "MLP> ");

    // 1. A second line moves the buffer below a prompt row that names the mode and its keys.
    transcript.clear();
    master.write_all(b"echo aa\x1b\r").expect("alt+enter");
    expect_out(&mut master, &mut transcript, "Alt+Enter new line");
    assert!(
        transcript.contains("MLP>  \x1b[38;5;242m[multi-line] Enter run"),
        "expected hints on the prompt row; got: {transcript:?}"
    );

    // 2. Joining the lines again restores the original prompt with the buffer beside it.
    transcript.clear();
    master.write_all(b"echo bb\x01\x7f").expect("join lines");
    expect_out(&mut master, &mut transcript, "MLP> echo aaecho bb");

    // 3. Running a multi-line command keeps the layout but drops the hints from the scrollback.
    master.write_all(b"\x1b\r").expect("split again");
    expect_out(&mut master, &mut transcript, "[multi-line]");
    transcript.clear();
    master.write_all(b"\r").expect("run");
    expect_out(&mut master, &mut transcript, "aa\r\nbb\r\n");
    let output_at = transcript.find("aa\r\nbb").expect("output");
    let before_output = &transcript[..output_at];
    assert!(
        before_output.contains("MLP> \r\n") && !before_output.contains("[multi-line]"),
        "expected the hint-free prompt row before the output; got: {transcript:?}"
    );

    let _ = master.write_all(b"exit\r");
    drop(master);
    let _ = child.kill();
    let _ = child.wait();
}

#[test]
fn sigwinch_resize_redraws_a_multiline_buffer_from_its_first_row() {
    let Some(bash) = find_modern_bash() else {
        eprintln!("skipping PTY test: Bash 5+ not found");
        return;
    };
    let lib = shared_lib_path();
    let tmp = tempfile::tempdir().expect("tempdir");
    let rc = tmp.path().join("bashrc_sigwinch_ml");
    fs::write(
        &rc,
        format!(
            "PS1='WML> '\n\
             enable -f '{}' lumos\n\
             lumos init\n",
            lib.display()
        ),
    )
    .expect("write rc");

    let (mut master, mut child) = spawn_pty_bash(&bash, &rc, tmp.path());
    let mut transcript = String::new();
    expect_out(&mut master, &mut transcript, "WML> ");
    master
        .write_all(b"echo first_row\x1b\recho second_row")
        .expect("type two lines");
    expect_out(&mut master, &mut transcript, "second_row");
    std::thread::sleep(Duration::from_millis(300));
    drain_pending(&mut master, &mut transcript);

    transcript.clear();
    let fd = std::os::fd::AsRawFd::as_raw_fd(&master);
    let ws = libc::winsize {
        ws_row: 24,
        ws_col: 80,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    #[allow(clippy::unnecessary_cast, clippy::cast_lossless)]
    let tiocswinsz = libc::TIOCSWINSZ as _;
    assert_eq!(unsafe { libc::ioctl(fd, tiocswinsz, &raw const ws) }, 0);
    let pgid = i32::try_from(child.id()).expect("child pid fits i32");
    assert_eq!(unsafe { libc::kill(-pgid, libc::SIGWINCH) }, 0);

    expect_out(&mut master, &mut transcript, "second_row");
    // The cursor sits on the second row; repainting without first moving up one row leaves the
    // old first row on screen above the new one.
    let first_row_at = transcript.find("first_row").expect("first row redrawn");
    let before = &transcript[..first_row_at];
    assert!(
        before.contains("\x1b[1A") || before.contains("\x1b[A"),
        "resize must move up to the first row before redrawing; got: {transcript:?}"
    );

    let _ = master.write_all(b"\x03exit\r");
    drop(master);
    let _ = child.kill();
    let _ = child.wait();
}

#[test]
fn tab_picker_and_path_ghosts_shell_quote_hostile_filenames_without_executing() {
    let Some(bash) = find_modern_bash() else {
        eprintln!("skipping PTY test: Bash 5+ not found");
        return;
    };
    let lib = shared_lib_path();
    let tmp = tempfile::tempdir().expect("tempdir");
    let work = tmp.path().join("work");
    fs::create_dir(&work).expect("mkdir work");
    let marker_subst = work.join("pwn_subst");
    let marker_nl = work.join("pwn_nl");
    let marker_semi = work.join("pwn_semi");

    fs::write(work.join("rep1.txt"), "ok1\n").expect("rep1");
    fs::write(work.join("rep$(touch pwn_subst).txt"), "ok_subst\n").expect("rep_subst");
    fs::write(work.join("aa1.txt"), "a1\n").expect("aa1");
    fs::write(work.join("aa2.txt\ntouch pwn_nl"), "a2\n").expect("aa2");
    fs::write(work.join("notes; touch pwn_semi"), "semi\n").expect("semi");

    let rc = tmp.path().join("bashrc_quote");
    fs::write(
        &rc,
        format!(
            "PS1='Q_PROMPT> '\n\
             export LUMOS_STATE_DIR='{}'\n\
             cd '{}'\n\
             enable -f '{}' lumos\n\
             lumos init\n",
            tmp.path().join("state").display(),
            work.display(),
            lib.display()
        ),
    )
    .expect("write rc");

    let (mut master, mut child) = spawn_pty_bash(&bash, &rc, tmp.path());
    let mut transcript = String::new();
    expect_out(&mut master, &mut transcript, "Q_PROMPT> ");

    // D1: double-quoted Tab picker completion must escape $(...) and never execute it.
    transcript.clear();
    master.write_all(b"cat \"rep\t\t").expect("open tab picker");
    expect_out(&mut master, &mut transcript, "COMPLETE");
    master.write_all(b"\x1b[B\r").expect("pick second item");
    expect_out(&mut master, &mut transcript, ".txt");
    transcript.clear();
    master.write_all(b"\r").expect("execute quoted cat");
    expect_out(&mut master, &mut transcript, "Q_PROMPT> ");
    assert!(
        !marker_subst.exists(),
        "double-quoted Tab completion executed embedded command substitution!"
    );

    // D2: unquoted Tab picker completion on filename with newline must not run second line.
    transcript.clear();
    master.write_all(b"cat aa\t\t").expect("open aa picker");
    expect_out(&mut master, &mut transcript, "COMPLETE");
    master.write_all(b"\x1b[B\r").expect("pick aa2");
    expect_out(&mut master, &mut transcript, "aa2.txt");
    transcript.clear();
    master.write_all(b"\r").expect("execute newline cat");
    expect_out(&mut master, &mut transcript, "Q_PROMPT> ");
    assert!(
        !marker_nl.exists(),
        "newline filename in Tab completion executed second command!"
    );

    // E1: path ghost suggestion on filename with semicolon must be quoted.
    transcript.clear();
    master.write_all(b"cat no").expect("type cat no");
    expect_out(&mut master, &mut transcript, "tes");
    transcript.clear();
    master.write_all(b"\x1b[C\r").expect("accept ghost + enter");
    expect_out(&mut master, &mut transcript, "Q_PROMPT> ");
    assert!(
        !marker_semi.exists(),
        "path ghost suggestion executed unquoted semicolon command!"
    );

    let _ = master.write_all(b"exit\r");
    drop(master);
    let _ = child.kill();
    let _ = child.wait();
}

#[test]
#[allow(clippy::too_many_lines)]
fn read_e_heredocs_multiline_strings_and_unload_are_isolated_from_lumos() {
    let Some(bash) = find_modern_bash() else {
        eprintln!("skipping PTY test: Bash 5+ not found");
        return;
    };
    let lib = shared_lib_path();
    let tmp = tempfile::tempdir().expect("tempdir");
    let state_dir = tmp.path().join("state");
    let out_read = tmp.path().join("read_val");
    let out_heredoc = tmp.path().join("heredoc_val");
    let out_multi = tmp.path().join("multi_val");

    let rc = tmp.path().join("bashrc_primary");
    fs::write(
        &rc,
        format!(
            "PS1='PRIM_PROMPT> '\n\
             export LUMOS_STATE_DIR='{}'\n\
             alias k='kubectl'\n\
             enable -f '{}' lumos\n\
             lumos init\n",
            state_dir.display(),
            lib.display()
        ),
    )
    .expect("write rc");

    let (mut master, mut child) = spawn_pty_bash(&bash, &rc, tmp.path());
    let mut transcript = String::new();
    expect_out(&mut master, &mut transcript, "PRIM_PROMPT> ");

    // B: `read -e` must neither expand aliases nor record input to history.tsv/stats.tsv.
    transcript.clear();
    master
        .write_all(
            format!(
                "read -e -p 'PW: ' pw && printf '%s' \"$pw\" > '{}'\r",
                out_read.display()
            )
            .as_bytes(),
        )
        .expect("start read -e");
    expect_out(&mut master, &mut transcript, "PW: ");
    master
        .write_all(b"k correct horse battery\r")
        .expect("type read -e input");
    expect_out(&mut master, &mut transcript, "PRIM_PROMPT> ");
    assert_eq!(
        fs::read_to_string(&out_read).expect("read_val"),
        "k correct horse battery"
    );

    // C: heredoc body and multi-line double-quoted string must not expand aliases or dot-paths.
    transcript.clear();
    master
        .write_all(
            format!(
                "cat <<'EOF' > '{}'\rk is a letter\rsee ... for details\rEOF\r",
                out_heredoc.display()
            )
            .as_bytes(),
        )
        .expect("run heredoc");
    expect_out(&mut master, &mut transcript, "PRIM_PROMPT> ");
    assert_eq!(
        fs::read_to_string(&out_heredoc).expect("heredoc_val"),
        "k is a letter\nsee ... for details\n"
    );

    transcript.clear();
    master
        .write_all(
            format!(
                "printf '%s' \"first\rk second\" > '{}'\r",
                out_multi.display()
            )
            .as_bytes(),
        )
        .expect("run multiline quote");
    expect_out(&mut master, &mut transcript, "PRIM_PROMPT> ");
    assert_eq!(
        fs::read_to_string(&out_multi).expect("multi_val"),
        "first\nk second"
    );

    if state_dir.join("lumos.db").exists() {
        let mut db = lumos::db::StateDb::open(&state_dir.join("lumos.db")).expect("open lumos.db");
        let events = db.recent_events(50).expect("events");
        assert!(
            !events
                .iter()
                .any(|e| e.expanded_cmd.contains("correct horse battery")),
            "read -e input leaked into lumos.db: {events:?}"
        );
        assert!(
            !events
                .iter()
                .any(|e| e.expanded_cmd.contains("k is a letter")),
            "heredoc body leaked into lumos.db: {events:?}"
        );
        let (_, stats) = db.load_hot_cache().expect("stats");
        assert!(
            !stats
                .iter_lines()
                .any(|(line, _)| line.contains("correct horse battery")),
            "read -e input leaked into frecency_stats"
        );
    }

    // T3: `enable -d lumos` must disable Alt+S and Shift+Tab callbacks too.
    transcript.clear();
    master
        .write_all(b"enable -d lumos\r")
        .expect("unload lumos");
    expect_out(&mut master, &mut transcript, "PRIM_PROMPT> ");
    transcript.clear();
    master
        .write_all(b"echo unloaded_ok\x1bs\r")
        .expect("Alt+S after unload must not insert sudo");
    expect_out(&mut master, &mut transcript, "unloaded_ok\r\n");
    expect_out(&mut master, &mut transcript, "PRIM_PROMPT> ");

    let _ = master.write_all(b"exit\r");
    drop(master);
    let _ = child.kill();
    let _ = child.wait();
}

#[test]
#[allow(clippy::too_many_lines)]
fn auto_probe_is_disabled_by_default_and_shift_tab_survives_flood_and_grandchild() {
    use std::os::unix::fs::PermissionsExt;

    let Some(bash) = find_modern_bash() else {
        return;
    };
    let lib = shared_lib_path();
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    let bin_dir = tmp.path().join("bin");
    fs::create_dir_all(&home).expect("mkdir home");
    fs::create_dir_all(&bin_dir).expect("mkdir bin");
    fs::set_permissions(&bin_dir, fs::Permissions::from_mode(0o755)).expect("chmod bin");

    let true_bin = Path::new("/usr/bin/true");
    let canary_cmd = if true_bin.exists() {
        let dst = bin_dir.join("lumos_probe_canary");
        fs::copy(true_bin, &dst).expect("copy true");
        fs::set_permissions(&dst, fs::Permissions::from_mode(0o755)).expect("chmod canary");
        Some("lumos_probe_canary")
    } else {
        None
    };

    let flood_cli = bin_dir.join("lumos_flood_cli");
    fs::write(
        &flood_cli,
        "#!/bin/sh\n(sleep 30) &\nhead -c 1048576 /dev/zero | tr '\\0' 'A'\n",
    )
    .expect("write flood_cli");
    fs::set_permissions(&flood_cli, fs::Permissions::from_mode(0o755)).expect("chmod flood_cli");

    let rc = tmp.path().join("bashrc");
    fs::write(
        &rc,
        format!(
            "export PATH=\"{}:$PATH\"\nexport PS1='LUMOS_PROMPT$ '\nenable -f '{}' lumos\nlumos init\n",
            bin_dir.display(),
            lib.display()
        ),
    )
    .expect("write rc");

    let (mut master, mut child) = spawn_pty_bash(&bash, &rc, &home);
    let mut transcript = String::new();
    expect_out(&mut master, &mut transcript, "LUMOS_PROMPT$ ");
    // Allow initial background PATH scan to populate `path_bins`.
    std::thread::sleep(Duration::from_millis(250));
    master.write_all(b"\r").expect("refresh prompt");
    transcript.clear();
    expect_out(&mut master, &mut transcript, "LUMOS_PROMPT$ ");

    // 1. Typing `<cmd> ` with default config must NOT background-probe or write a tree cache file.
    if let Some(cmd) = canary_cmd {
        master
            .write_all(format!("{cmd} ").as_bytes())
            .expect("type canary");
        std::thread::sleep(Duration::from_millis(500));
        master.write_all(b"\x15").expect("ctrl-u");
        std::thread::sleep(Duration::from_millis(100));
        let tree_cache = home
            .join(".local")
            .join("state")
            .join("lumos")
            .join("trees")
            .join(format!("{cmd}.tsv"));
        assert!(
            !tree_cache.exists(),
            "auto_probe must be off by default; unexpected cache file at {}",
            tree_cache.display()
        );
    }

    // 2. Shift+Tab on a hostile CLI that floods stdout and spawns a grandchild holding stdout open
    // must terminate promptly without hanging the shell.
    let start = Instant::now();
    master.write_all(b"lumos_flood_cli ").expect("type flood");
    std::thread::sleep(Duration::from_millis(100));
    transcript.clear();
    master.write_all(b"\x1b[Z").expect("shift-tab");
    expect_out(&mut master, &mut transcript, "0/0 [TREE]\x1b[0m");
    master.write_all(b"\x1b").expect("esc");
    std::thread::sleep(Duration::from_millis(150));
    master
        .write_all(b"\x15echo ALIVE_AFTER_FLOOD\r")
        .expect("echo alive");
    expect_out(&mut master, &mut transcript, "ALIVE_AFTER_FLOOD");
    assert!(
        start.elapsed() < Duration::from_secs(6),
        "Shift+Tab flood + grandchild hung too long: {:?}",
        start.elapsed()
    );

    let _ = master.write_all(b"exit\r");
    drop(master);
    let _ = child.kill();
    let _ = child.wait();
}

#[test]
fn history_store_disabled_still_filters_secrets_from_ghost_and_stats_seeding() {
    let Some(bash) = find_modern_bash() else {
        return;
    };
    let lib = shared_lib_path();
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    fs::create_dir_all(&home).expect("mkdir home");

    let secret_token = "ghp_1234567890abcdefghijklmnopqrstuvwx";
    let histfile = home.join(".bash_history");
    fs::write(
        &histfile,
        format!("export GITHUB_TOKEN={secret_token}\necho normal_entry\n"),
    )
    .expect("write histfile");

    let rc = tmp.path().join("bashrc");
    fs::write(
        &rc,
        format!(
            "export HISTFILE='{}'\nhistory -r\nexport LUMOS_HISTORY_STORE=0\nexport PS1='SEC_PROMPT$ '\nenable -f '{}' lumos\nlumos init\n",
            histfile.display(),
            lib.display()
        ),
    )
    .expect("write rc");

    let (mut master, mut child) = spawn_pty_bash(&bash, &rc, &home);
    let mut transcript = String::new();
    expect_out(&mut master, &mut transcript, "SEC_PROMPT$ ");

    transcript.clear();
    master.write_all(b"export GITHUB_TOK").expect("type prefix");
    std::thread::sleep(Duration::from_millis(250));
    // Press Right Arrow to accept any ghost suggestion, then run a harmless echo.
    master
        .write_all(b"\x1b[C\x15echo DONE_SECRET_CHECK\r")
        .expect("check");
    expect_out(&mut master, &mut transcript, "DONE_SECRET_CHECK");
    assert!(
        !transcript.contains(secret_token),
        "secret from HISTFILE leaked into ghost suggestion when LUMOS_HISTORY_STORE=0: {transcript:?}"
    );

    let _ = master.write_all(b"exit\r");
    drop(master);
    let _ = child.kill();
    let _ = child.wait();
}

#[test]
fn lumos_bash_loader_refuses_world_writable_shared_object() {
    use std::os::unix::fs::PermissionsExt;

    let Some(bash) = find_modern_bash() else {
        return;
    };
    let lib = shared_lib_path();
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    let lib_dir = tmp.path().join("lib");
    fs::create_dir_all(&home).expect("mkdir home");
    fs::create_dir_all(&lib_dir).expect("mkdir lib");

    let ww_so = lib_dir.join("lumos.so");
    fs::copy(&lib, &ww_so).expect("copy lib");
    fs::set_permissions(&ww_so, fs::Permissions::from_mode(0o777)).expect("chmod 777");

    let loader = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("share")
        .join("lumos.bash");
    let rc = tmp.path().join("bashrc");
    fs::write(
        &rc,
        format!(
            "export LUMOS_SO_PATH='{}'\nexport PS1='WW_PROMPT$ '\nsource '{}'\n",
            ww_so.display(),
            loader.display()
        ),
    )
    .expect("write rc");

    let (mut master, mut child) = spawn_pty_bash(&bash, &rc, &home);
    let mut transcript = String::new();
    expect_out(&mut master, &mut transcript, "WW_PROMPT$ ");

    transcript.clear();
    master
        .write_all(b"type -t lumos || echo NOT_LOADED\r")
        .expect("check type");
    expect_out(&mut master, &mut transcript, "NOT_LOADED");

    let _ = master.write_all(b"exit\r");
    drop(master);
    let _ = child.kill();
    let _ = child.wait();
}

#[test]
fn lumos_config_default_diff_sync_and_doctor_hint() {
    let Some(bash) = find_modern_bash() else {
        return;
    };
    let lib = shared_lib_path();
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    let dotfiles = tmp.path().join("dotfiles");
    let cfg_dir = home.join(".config").join("lumos");
    fs::create_dir_all(&dotfiles).expect("mkdir dotfiles");
    fs::create_dir_all(&cfg_dir).expect("mkdir cfg_dir");

    let real_cfg = dotfiles.join("config.toml");
    fs::write(&real_cfg, "[features]\nhighlight = true\n").expect("write real config");
    let link_cfg = cfg_dir.join("config.toml");
    std::os::unix::fs::symlink(&real_cfg, &link_cfg).expect("symlink config");

    let rc = tmp.path().join("bashrc");
    fs::write(
        &rc,
        format!(
            "export PS1='CFG_PROMPT$ '\nenable -f '{}' lumos\nlumos init\n",
            lib.display()
        ),
    )
    .expect("write rc");

    let (mut master, mut child) = spawn_pty_bash(&bash, &rc, &home);
    let mut transcript = String::new();
    expect_out(&mut master, &mut transcript, "CFG_PROMPT$ ");

    // 1. `lumos doctor` should report missing config options.
    transcript.clear();
    master.write_all(b"lumos doctor\r").expect("doctor");
    expect_out(&mut master, &mut transcript, "config_updates:");
    expect_out(&mut master, &mut transcript, "CFG_PROMPT$ ");

    // 2. `lumos config default` should print commented reference options.
    transcript.clear();
    master
        .write_all(b"lumos config default\r")
        .expect("config default");
    expect_out(&mut master, &mut transcript, "# auto_probe = false");
    expect_out(
        &mut master,
        &mut transcript,
        "# dedup_bash_histfile = false",
    );
    expect_out(&mut master, &mut transcript, "CFG_PROMPT$ ");

    // 3. `lumos config diff` should list missing options.
    transcript.clear();
    master
        .write_all(b"lumos config diff\r")
        .expect("config diff");
    expect_out(&mut master, &mut transcript, "auto_probe = false");
    expect_out(&mut master, &mut transcript, "dedup_bash_histfile = false");
    expect_out(&mut master, &mut transcript, "CFG_PROMPT$ ");

    // 4. `lumos config sync` should update the symlink target while keeping the symlink intact.
    transcript.clear();
    master
        .write_all(b"lumos config sync\r")
        .expect("config sync");
    expect_out(&mut master, &mut transcript, "added ");
    expect_out(&mut master, &mut transcript, "CFG_PROMPT$ ");

    assert!(
        fs::symlink_metadata(&link_cfg)
            .expect("lstat")
            .file_type()
            .is_symlink(),
        "config symlink must stay a symlink after `lumos config sync`"
    );
    let synced_disk = fs::read_to_string(&real_cfg).expect("read real config");
    assert!(synced_disk.contains("highlight = true"));
    assert!(synced_disk.contains("# auto_probe = false"));
    assert!(synced_disk.contains("# dedup_bash_histfile = false"));

    // 5. Re-running `diff`, `sync`, and `doctor` should report up-to-date with no hint.
    transcript.clear();
    master
        .write_all(b"lumos config diff && lumos config sync\r")
        .expect("re-run diff/sync");
    expect_out(&mut master, &mut transcript, "config is up to date");
    expect_out(&mut master, &mut transcript, "config is already up to date");
    expect_out(&mut master, &mut transcript, "CFG_PROMPT$ ");

    transcript.clear();
    master.write_all(b"lumos doctor\r").expect("doctor after");
    expect_out(&mut master, &mut transcript, "state_db:");
    expect_out(&mut master, &mut transcript, "CFG_PROMPT$ ");
    assert!(
        !transcript.contains("config_updates:"),
        "doctor should not warn about missing config options after sync: {transcript:?}"
    );

    let _ = master.write_all(b"exit\r");
    drop(master);
    let _ = child.kill();
    let _ = child.wait();
}

#[test]
fn interactive_bash_auto_migrates_legacy_tsvs_and_syncs_across_panes() {
    let Some(bash) = find_modern_bash() else {
        return;
    };
    let lib = shared_lib_path();
    let tmp = tempfile::tempdir().expect("tempdir");
    let state_dir = tmp.path().join("state");
    fs::create_dir_all(&state_dir).expect("mkdir state");

    let legacy_hist = "# lumos history v1 gen=0000000000000001\n\
        S\t1700000100\t0\t3\t/tmp\t\techo legacy_migrated_marker\n";
    let legacy_stats = "# lumos stats v1\n\
        C\t3\t1700000100\techo\n\
        L\t3\t1700000100\techo legacy_migrated_marker\n";
    fs::write(state_dir.join("history.tsv"), legacy_hist).expect("write legacy history.tsv");
    fs::write(state_dir.join("stats.tsv"), legacy_stats).expect("write legacy stats.tsv");

    let rc = tmp.path().join("bashrc_sync");
    fs::write(
        &rc,
        format!(
            "PS1='SYNC_PROMPT> '\n\
             HISTFILE='{}'\n\
             export LUMOS_STATE_DIR='{}'\n\
             enable -f '{}' lumos\n\
             lumos init\n",
            tmp.path().join("empty_hist").display(),
            state_dir.display(),
            lib.display()
        ),
    )
    .expect("write rc");

    let (mut master1, mut child1) = spawn_pty_bash(&bash, &rc, tmp.path());
    let mut t1 = String::new();
    expect_out(&mut master1, &mut t1, "SYNC_PROMPT> ");

    // Legacy TSVs remain untouched on disk while migrated entries power ghost suggestions immediately.
    assert_eq!(
        fs::read_to_string(state_dir.join("history.tsv")).expect("legacy hist"),
        legacy_hist
    );
    assert_eq!(
        fs::read_to_string(state_dir.join("stats.tsv")).expect("legacy stats"),
        legacy_stats
    );
    t1.clear();
    master1
        .write_all(b"echo legacy_mig")
        .expect("type legacy prefix");
    expect_out(&mut master1, &mut t1, "rated_marker");
    master1.write_all(b"\x15").expect("clear");

    // Open a second Bash pane sharing the same SQLite DB.
    let (mut master2, mut child2) = spawn_pty_bash(&bash, &rc, tmp.path());
    let mut t2 = String::new();
    expect_out(&mut master2, &mut t2, "SYNC_PROMPT> ");

    // Pane 1 runs a brand-new command.
    t1.clear();
    master1
        .write_all(b"echo cross_pane_sqlite_sync\r")
        .expect("run in pane 1");
    expect_out(&mut master1, &mut t1, "cross_pane_sqlite_sync\r\n");
    expect_out(&mut master1, &mut t1, "SYNC_PROMPT> ");

    // Pane 2 crosses a prompt boundary (empty Enter), syncing via PRAGMA data_version,
    // and then immediately suggests Pane 1's command from its in-memory hot cache.
    t2.clear();
    master2
        .write_all(b"\r")
        .expect("empty enter prompt boundary");
    expect_out(&mut master2, &mut t2, "SYNC_PROMPT> ");
    t2.clear();
    master2
        .write_all(b"echo cross_pane_")
        .expect("type cross-pane prefix");
    expect_out(&mut master2, &mut t2, "sqlite_sync");

    let _ = master1.write_all(b"exit\r");
    let _ = master2.write_all(b"exit\r");
    drop(master1);
    drop(master2);
    let _ = child1.kill();
    let _ = child2.kill();
    let _ = child1.wait();
    let _ = child2.wait();
}

#[test]
fn shared_library_hides_sqlite_symbols_and_avoids_dynamic_sqlite_or_readline() {
    let lib = shared_lib_path();

    #[cfg(target_os = "linux")]
    {
        let dynsyms = Command::new("nm")
            .args(["-D", "--defined-only"])
            .arg(&lib)
            .output()
            .expect("run nm -D");
        assert!(dynsyms.status.success(), "nm -D failed");
        let stdout = String::from_utf8_lossy(&dynsyms.stdout);
        assert!(
            !stdout.contains("sqlite3_"),
            "liblumos.so must not export sqlite3_* symbols globally:\n{stdout}"
        );
        assert!(stdout.contains("lumos_struct"));
        assert!(stdout.contains("lumos_builtin"));

        let dynamic = Command::new("readelf")
            .arg("-d")
            .arg(&lib)
            .output()
            .expect("run readelf -d");
        assert!(dynamic.status.success(), "readelf -d failed");
        let dyn_out = String::from_utf8_lossy(&dynamic.stdout);
        assert!(
            !dyn_out.contains("libsqlite3"),
            "liblumos.so must not dynamically link libsqlite3:\n{dyn_out}"
        );
        assert!(
            !dyn_out.contains("libreadline"),
            "liblumos.so must not dynamically link libreadline:\n{dyn_out}"
        );
    }

    #[cfg(target_os = "macos")]
    {
        let dynsyms = Command::new("nm")
            .args(["-gU"])
            .arg(&lib)
            .output()
            .expect("run nm -gU");
        assert!(dynsyms.status.success(), "nm -gU failed");
        let stdout = String::from_utf8_lossy(&dynsyms.stdout);
        assert!(
            !stdout.contains("sqlite3_"),
            "liblumos.dylib must not export sqlite3_* symbols globally:\n{stdout}"
        );

        let otool = Command::new("otool")
            .arg("-L")
            .arg(&lib)
            .output()
            .expect("run otool -L");
        assert!(otool.status.success(), "otool -L failed");
        let otool_out = String::from_utf8_lossy(&otool.stdout);
        assert!(!otool_out.contains("libsqlite3"));
        assert!(!otool_out.contains("libreadline"));
    }
}

#[test]
#[allow(clippy::too_many_lines)]
fn ctrl_r_cycles_scopes_and_up_arrow_prefers_current_session() {
    let Some(bash) = find_modern_bash() else {
        eprintln!("skipping PTY test: Bash 5+ not found");
        return;
    };
    let lib = shared_lib_path();
    let tmp = tempfile::tempdir().expect("tempdir");
    let state_dir = tmp.path().join("state");
    let repo_dir = tmp.path().join("demo_repo");
    let sub_dir = repo_dir.join("sub_dir");
    let outside_dir = tmp.path().join("outside_dir");
    fs::create_dir_all(repo_dir.join(".git")).expect("mkdir .git");
    fs::create_dir_all(&sub_dir).expect("mkdir sub_dir");
    fs::create_dir_all(&outside_dir).expect("mkdir outside_dir");

    // Pre-seed lumos.db with a command from another host so Host scope filters it out.
    {
        let mut db = lumos::db::StateDb::open(&state_dir.join("lumos.db")).expect("seed db");
        let _ = db
            .record_execution(
                &lumos::db::ExecutionRecord {
                    timestamp: 1_700_000_000,
                    duration_ms: Some(5),
                    exit_code: Some(0),
                    cwd: "/remote/dir",
                    git_root: None,
                    scope: "/remote/dir",
                    host: "foreign-host-xyz",
                    session_id: "foreign-session",
                    actor: "human",
                    agent: None,
                    raw_cmd: Some("echo foreign_host_cmd"),
                    expanded_cmd: "echo foreign_host_cmd",
                },
                true,
                true,
                100_000,
            )
            .expect("record foreign");
    }

    let make_rc = |name: &str, start_dir: &Path| {
        let rc = tmp.path().join(name);
        fs::write(
            &rc,
            format!(
                "PS1='SCOPE_PROMPT> '\n\
                 HISTFILE='{}'\n\
                 export LUMOS_STATE_DIR='{}'\n\
                 cd '{}'\n\
                 enable -f '{}' lumos\n\
                 lumos init\n",
                tmp.path().join("empty_hist").display(),
                state_dir.display(),
                start_dir.display(),
                lib.display()
            ),
        )
        .expect("write rc");
        rc
    };

    let rc1 = make_rc("bashrc_pane1", &sub_dir);
    let rc2 = make_rc("bashrc_pane2", &repo_dir);

    let (mut master1, mut child1) = spawn_pty_bash(&bash, &rc1, tmp.path());
    let mut t1 = String::new();
    expect_out(&mut master1, &mut t1, "SCOPE_PROMPT> ");

    let (mut master2, mut child2) = spawn_pty_bash(&bash, &rc2, tmp.path());
    let mut t2 = String::new();
    expect_out(&mut master2, &mut t2, "SCOPE_PROMPT> ");

    // Pane 1 runs a command in `demo_repo/sub_dir`.
    t1.clear();
    master1
        .write_all(b"echo scope_pane1_sub\r")
        .expect("pane1 cmd");
    expect_out(&mut master1, &mut t1, "scope_pane1_sub\r\n");
    expect_out(&mut master1, &mut t1, "SCOPE_PROMPT> ");

    // Pane 2 runs a newer command in `demo_repo` root.
    t2.clear();
    master2
        .write_all(b"echo scope_pane2_root\r")
        .expect("pane2 cmd");
    expect_out(&mut master2, &mut t2, "scope_pane2_root\r\n");
    expect_out(&mut master2, &mut t2, "SCOPE_PROMPT> ");

    // Pane 1 crosses a prompt boundary so its hot cache syncs Pane 2's command.
    t1.clear();
    master1.write_all(b"\r").expect("pane1 sync prompt");
    expect_out(&mut master1, &mut t1, "SCOPE_PROMPT> ");

    // 1. Up-arrow prefers current-session command first, then falls back to shared Pane 2 command.
    t1.clear();
    master1
        .write_all(b"echo scope_\x1b[A")
        .expect("prefix up 1");
    expect_out(&mut master1, &mut t1, "pane1_sub");

    t1.clear();
    master1.write_all(b"\x1b[A").expect("prefix up 2");
    expect_out(&mut master1, &mut t1, "pane2_root");
    master1.write_all(b"\x15").expect("clear line");
    std::thread::sleep(Duration::from_millis(50));

    // 2. Ctrl+R inside git repo cycles Global -> Session -> Directory -> GitRepo -> Host -> Global.
    t1.clear();
    master1.write_all(b"\x12").expect("open Ctrl+R");
    expect_out(&mut master1, &mut t1, "[GLOBAL]");
    expect_out(&mut master1, &mut t1, "^D scope");

    t1.clear();
    master1.write_all(b"\x04").expect("Ctrl+D -> Session");
    expect_out(&mut master1, &mut t1, "[SESSION]");
    expect_out(&mut master1, &mut t1, "1/1");

    t1.clear();
    master1.write_all(b"\x04").expect("Ctrl+D -> Directory");
    expect_out(&mut master1, &mut t1, "[DIR: sub_dir]");
    expect_out(&mut master1, &mut t1, "1/1");

    t1.clear();
    master1.write_all(b"\x04").expect("Ctrl+D -> GitRepo");
    expect_out(&mut master1, &mut t1, "[REPO: demo_repo]");
    expect_out(&mut master1, &mut t1, "2/2");

    t1.clear();
    master1.write_all(b"\x04").expect("Ctrl+D -> Host");
    expect_out(&mut master1, &mut t1, "[HOST: ");
    expect_out(&mut master1, &mut t1, "2/2");

    t1.clear();
    master1.write_all(b"\x04").expect("Ctrl+D -> Global");
    expect_out(&mut master1, &mut t1, "[GLOBAL]");
    expect_out(&mut master1, &mut t1, "3/3");

    master1.write_all(b"\x1b").expect("close Ctrl+R");
    std::thread::sleep(Duration::from_millis(100));

    // 3. Outside a git repo, Ctrl+D skips GitRepo: Global -> Session -> Directory -> Host.
    t1.clear();
    master1
        .write_all(format!("cd '{}'\r", outside_dir.display()).as_bytes())
        .expect("cd outside");
    expect_out(&mut master1, &mut t1, "SCOPE_PROMPT> ");

    t1.clear();
    master1.write_all(b"\x12").expect("open Ctrl+R outside");
    expect_out(&mut master1, &mut t1, "[GLOBAL]");

    t1.clear();
    master1.write_all(b"\x04").expect("outside -> Session");
    expect_out(&mut master1, &mut t1, "[SESSION]");

    t1.clear();
    master1.write_all(b"\x04").expect("outside -> Directory");
    expect_out(&mut master1, &mut t1, "[DIR: outside_dir]");

    t1.clear();
    master1
        .write_all(b"\x04")
        .expect("outside -> Host (skipping GitRepo)");
    expect_out(&mut master1, &mut t1, "[HOST: ");
    assert!(
        !t1.contains("[REPO:"),
        "expected GitRepo scope to be skipped outside a git repository"
    );

    for forbidden in ["\x1b[>c", "\x1b[c", "\x1b[6n", "\x1bPtmux;"] {
        assert!(
            !t1.contains(forbidden),
            "forbidden terminal query {forbidden:?} emitted!"
        );
    }

    master1.write_all(b"\x1b").expect("close Ctrl+R");
    let _ = master1.write_all(b"exit\r");
    let _ = master2.write_all(b"exit\r");
    drop(master1);
    drop(master2);
    let _ = child1.kill();
    let _ = child2.kill();
    let _ = child1.wait();
    let _ = child2.wait();
}

#[test]
#[allow(clippy::too_many_lines)]
fn ghost_suggestions_rank_by_git_repo_then_directory_then_global() {
    let Some(bash) = find_modern_bash() else {
        return;
    };
    let lib = shared_lib_path();
    let tmp = tempfile::tempdir().expect("tempdir");
    let state_dir = tmp.path().join("state");
    let repo_a = tmp.path().join("repo_a");
    let repo_a_sub = repo_a.join("sub");
    let repo_a_wt_gitdir = repo_a.join(".git").join("worktrees").join("wt_codename");
    let repo_a_wt = tmp.path().join("wt_codename");
    let repo_b = tmp.path().join("repo_b");
    let plain_dir = tmp.path().join("plain_dir");
    let fresh_dir = tmp.path().join("fresh_dir");
    fs::create_dir_all(&state_dir).expect("mkdir state");
    fs::create_dir_all(&repo_a_wt_gitdir).expect("mkdir repo_a worktree gitdir");
    fs::create_dir_all(&repo_a_sub).expect("mkdir repo_a/sub");
    fs::create_dir_all(&repo_a_wt).expect("mkdir wt_codename");
    fs::write(repo_a_wt_gitdir.join("commondir"), "../..\n").expect("write commondir");
    fs::write(
        repo_a_wt.join(".git"),
        format!("gitdir: {}\n", repo_a_wt_gitdir.display()),
    )
    .expect("write wt .git");
    fs::create_dir_all(repo_b.join(".git")).expect("mkdir repo_b .git");
    fs::create_dir_all(&plain_dir).expect("mkdir plain_dir");
    fs::create_dir_all(&fresh_dir).expect("mkdir fresh_dir");

    let rc = tmp.path().join("bashrc_ghost_scope");
    fs::write(
        &rc,
        format!(
            "PS1='GHOST_SCOPE> '\n\
             HISTFILE='{}'\n\
             export LUMOS_STATE_DIR='{}'\n\
             enable -f '{}' lumos\n\
             lumos init\n",
            tmp.path().join("empty_hist").display(),
            state_dir.display(),
            lib.display()
        ),
    )
    .expect("write rc");

    let (mut master, mut child) = spawn_pty_bash(&bash, &rc, tmp.path());
    let mut t = String::new();
    expect_out(&mut master, &mut t, "GHOST_SCOPE> ");

    // 1. Run one command in repo_a root.
    t.clear();
    master
        .write_all(format!("cd '{}'\r", repo_a.display()).as_bytes())
        .expect("cd repo_a");
    expect_out(&mut master, &mut t, "GHOST_SCOPE> ");

    t.clear();
    master
        .write_all(b"echo lumos_rank_alpha\r")
        .expect("run alpha");
    expect_out(&mut master, &mut t, "lumos_rank_alpha\r\n");
    expect_out(&mut master, &mut t, "GHOST_SCOPE> ");

    // 2. Run one command in plain_dir (outside any git repo).
    t.clear();
    master
        .write_all(format!("cd '{}'\r", plain_dir.display()).as_bytes())
        .expect("cd plain_dir");
    expect_out(&mut master, &mut t, "GHOST_SCOPE> ");

    t.clear();
    master
        .write_all(b"echo lumos_rank_plain\r")
        .expect("run plain");
    expect_out(&mut master, &mut t, "lumos_rank_plain\r\n");
    expect_out(&mut master, &mut t, "GHOST_SCOPE> ");

    // 3. Run beta multiple times in repo_b so it dominates global frecency and recency.
    t.clear();
    master
        .write_all(format!("cd '{}'\r", repo_b.display()).as_bytes())
        .expect("cd repo_b");
    expect_out(&mut master, &mut t, "GHOST_SCOPE> ");

    for _ in 0..3 {
        t.clear();
        master
            .write_all(b"echo lumos_rank_beta\r")
            .expect("run beta");
        expect_out(&mut master, &mut t, "lumos_rank_beta\r\n");
        expect_out(&mut master, &mut t, "GHOST_SCOPE> ");
    }

    // 4. Inside repo_a/sub, ghost text must prefer repo_a's `alpha` over global `beta`.
    t.clear();
    master
        .write_all(format!("cd '{}'\r", repo_a_sub.display()).as_bytes())
        .expect("cd repo_a/sub");
    expect_out(&mut master, &mut t, "GHOST_SCOPE> ");

    t.clear();
    master
        .write_all(b"echo lumos_rank_")
        .expect("type prefix in repo_a/sub");
    expect_out(&mut master, &mut t, "alpha");
    master.write_all(b"\x1b[C\r").expect("accept repo ghost");
    expect_out(&mut master, &mut t, "lumos_rank_alpha\r\n");
    expect_out(&mut master, &mut t, "GHOST_SCOPE> ");

    // 4b. Inside a sibling linked worktree of repo_a (codename directory), ghost text must still
    // share repo_a's git_root and prefer `alpha` over global `beta`.
    t.clear();
    master
        .write_all(format!("cd '{}'\r", repo_a_wt.display()).as_bytes())
        .expect("cd wt_codename");
    expect_out(&mut master, &mut t, "GHOST_SCOPE> ");

    t.clear();
    master
        .write_all(b"echo lumos_rank_")
        .expect("type prefix in wt_codename");
    expect_out(&mut master, &mut t, "alpha");
    master.write_all(b"\x15").expect("clear line");
    std::thread::sleep(Duration::from_millis(50));

    // 5. Inside plain_dir (no git repo), ghost text must prefer plain_dir's `plain` over global `beta`.
    t.clear();
    master
        .write_all(format!("cd '{}'\r", plain_dir.display()).as_bytes())
        .expect("cd plain_dir again");
    expect_out(&mut master, &mut t, "GHOST_SCOPE> ");

    t.clear();
    master
        .write_all(b"echo lumos_rank_")
        .expect("type prefix in plain_dir");
    expect_out(&mut master, &mut t, "plain");
    master.write_all(b"\x1b[C\r").expect("accept dir ghost");
    expect_out(&mut master, &mut t, "lumos_rank_plain\r\n");
    expect_out(&mut master, &mut t, "GHOST_SCOPE> ");

    // 6. Inside an unrelated fresh_dir, ghost text must fall back to global `beta`.
    t.clear();
    master
        .write_all(format!("cd '{}'\r", fresh_dir.display()).as_bytes())
        .expect("cd fresh_dir");
    expect_out(&mut master, &mut t, "GHOST_SCOPE> ");

    t.clear();
    master
        .write_all(b"echo lumos_rank_")
        .expect("type prefix in fresh_dir");
    expect_out(&mut master, &mut t, "beta");
    master.write_all(b"\x1b[C\r").expect("accept global ghost");
    expect_out(&mut master, &mut t, "lumos_rank_beta\r\n");
    expect_out(&mut master, &mut t, "GHOST_SCOPE> ");

    let _ = master.write_all(b"exit\r");
    drop(master);
    let _ = child.kill();
    let _ = child.wait();
}

#[test]
#[allow(clippy::too_many_lines)]
fn empty_prompt_predicts_next_command_accepts_full_and_word_and_dismisses_on_empty_enter() {
    let Some(bash) = find_modern_bash() else {
        return;
    };
    let lib = shared_lib_path();
    let tmp = tempfile::tempdir().expect("tempdir");
    let state_dir = tmp.path().join("state");
    let repo = tmp.path().join("repo");
    fs::create_dir_all(&state_dir).expect("mkdir state");
    fs::create_dir_all(repo.join(".git")).expect("mkdir .git");

    let rc = tmp.path().join("bashrc");
    fs::write(
        &rc,
        format!(
            "export LUMOS_STATE_DIR='{}'\n\
             export HISTFILE='{}'\n\
             export PS1='PREDICT> '\n\
             enable -f '{}' lumos\n\
             lumos init\n\
             lumos status\n",
            state_dir.display(),
            tmp.path().join("bash_history").display(),
            lib.display()
        ),
    )
    .expect("write rc");

    let (mut master, mut child) = spawn_pty_bash(&bash, &rc, &repo);
    let mut t = String::new();
    expect_out(&mut master, &mut t, "predict_next=true");
    expect_out(&mut master, &mut t, "PREDICT> ");

    // 1. Fresh startup prompt has no prediction: Right Arrow + Enter must not run anything.
    t.clear();
    master
        .write_all(b"\x1b[C\r")
        .expect("right + enter on fresh prompt");
    expect_out(&mut master, &mut t, "PREDICT> ");

    // 2. Teach `echo pred_step_one -> echo pred_step_two` twice in this session.
    for _ in 0..2 {
        t.clear();
        master
            .write_all(b"echo pred_step_one\r")
            .expect("run step one");
        expect_out(&mut master, &mut t, "pred_step_one\r\n");
        expect_out(&mut master, &mut t, "PREDICT> ");

        t.clear();
        master
            .write_all(b"echo pred_step_two\r")
            .expect("run step two");
        expect_out(&mut master, &mut t, "pred_step_two\r\n");
        expect_out(&mut master, &mut t, "PREDICT> ");
    }

    // 3. Running `echo pred_step_one` a third time should show `echo pred_step_two` on empty prompt.
    t.clear();
    master
        .write_all(b"echo pred_step_one\r")
        .expect("run step one 3rd time");
    expect_out(&mut master, &mut t, "pred_step_one\r\n");
    expect_out(&mut master, &mut t, "PREDICT> ");
    expect_out(&mut master, &mut t, "echo pred_step_two");

    // 4. Right Arrow on empty prompt accepts the full predicted command and Enter executes it.
    t.clear();
    master
        .write_all(b"\x1b[C\r")
        .expect("accept full prediction");
    expect_out(&mut master, &mut t, "pred_step_two\r\n");
    expect_out(&mut master, &mut t, "PREDICT> ");

    // 5. Alt+Right on empty prompt accepts only the first word (`echo`), letting the user type the rest.
    t.clear();
    master
        .write_all(b"echo pred_step_one\r")
        .expect("run step one for word accept");
    expect_out(&mut master, &mut t, "pred_step_one\r\n");
    expect_out(&mut master, &mut t, "PREDICT> ");
    expect_out(&mut master, &mut t, "echo pred_step_two");

    t.clear();
    master
        .write_all(b"\x1b[1;3C custom_word_tail\r")
        .expect("alt+right accept word + custom tail");
    expect_out(&mut master, &mut t, "custom_word_tail\r\n");
    expect_out(&mut master, &mut t, "PREDICT> ");

    // 6. Empty Enter dismisses the visible prediction without executing it, and keeps next prompt blank.
    t.clear();
    master
        .write_all(b"echo pred_step_one\r")
        .expect("run step one for dismiss");
    expect_out(&mut master, &mut t, "pred_step_one\r\n");
    expect_out(&mut master, &mut t, "PREDICT> ");
    expect_out(&mut master, &mut t, "echo pred_step_two");

    t.clear();
    master.write_all(b"\r").expect("empty enter to dismiss");
    expect_out(&mut master, &mut t, "PREDICT> ");
    assert!(
        !t.contains("pred_step_two\r\n"),
        "empty Enter must not execute the ghost prediction; got: {t:?}"
    );

    // After dismissal, pressing Right Arrow + Enter must still not execute `echo pred_step_two`.
    t.clear();
    master
        .write_all(b"\x1b[C\r")
        .expect("right + enter after dismiss");
    expect_out(&mut master, &mut t, "PREDICT> ");
    assert!(
        !t.contains("pred_step_two"),
        "prediction must stay dismissed after empty Enter; got: {t:?}"
    );

    // 7. Disabling via LUMOS_PREDICT_NEXT=0 suppresses empty-prompt prediction.
    t.clear();
    master
        .write_all(b"export LUMOS_PREDICT_NEXT=0\r")
        .expect("disable predict_next");
    expect_out(&mut master, &mut t, "PREDICT> ");

    t.clear();
    master
        .write_all(b"echo pred_step_one\r")
        .expect("run step one with predict_next disabled");
    expect_out(&mut master, &mut t, "pred_step_one\r\n");
    expect_out(&mut master, &mut t, "PREDICT> ");

    t.clear();
    master
        .write_all(b"\x1b[C\r")
        .expect("right + enter while disabled");
    expect_out(&mut master, &mut t, "PREDICT> ");
    assert!(
        !t.contains("pred_step_two"),
        "LUMOS_PREDICT_NEXT=0 must suppress empty-prompt prediction; got: {t:?}"
    );

    let _ = master.write_all(b"exit\r");
    drop(master);
    let _ = child.kill();
    let _ = child.wait();
}

#[test]
fn offline_typo_fix_inline_preview_right_arrow_guard_and_post_failure_alt_x() {
    let Some(bash) = find_modern_bash() else {
        eprintln!("skipping PTY test: Bash 5+ not found");
        return;
    };
    let lib = shared_lib_path();
    let tmp = tempfile::tempdir().expect("tempdir");
    let state_dir = tmp.path().join("state");
    let trees_dir = state_dir.join("trees");
    let bin_dir = tmp.path().join("bin");
    fs::create_dir_all(&trees_dir).expect("mkdir trees");
    fs::create_dir_all(&bin_dir).expect("mkdir bin");
    fs::write(
        trees_dir.join("demo_cli.tsv"),
        "# v2 mtime=1 size=10 cmd=demo_cli\napply\tApply changes\nplan\tPlan changes\n",
    )
    .expect("write demo_cli tree");
    let demo_cli = bin_dir.join("demo_cli");
    fs::write(
        &demo_cli,
        "#!/bin/sh\nif [ \"$1\" = \"apply\" ]; then echo applied_ok; exit 0; fi\necho \"unknown: $1\" >&2\nexit 1\n",
    )
    .expect("write demo_cli");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&demo_cli, fs::Permissions::from_mode(0o755)).expect("chmod demo_cli");
    }

    let rc = tmp.path().join("bashrc_typo");
    fs::write(
        &rc,
        format!(
            "export PATH='{}:$PATH'\n\
             export LUMOS_STATE_DIR='{}'\n\
             export HISTFILE='{}'\n\
             export PS1='TYPO> '\n\
             enable -f '{}' lumos\n\
             lumos init\n\
             lumos status\n",
            bin_dir.display(),
            state_dir.display(),
            tmp.path().join("bash_history").display(),
            lib.display()
        ),
    )
    .expect("write rc");

    let (mut master, mut child) = spawn_pty_bash(&bash, &rc, tmp.path());
    let mut t = String::new();
    expect_out(&mut master, &mut t, "typo_fix=true");
    expect_out(&mut master, &mut t, "TYPO> ");

    // 1. Typing a mistyped command shows inline `→ echo typo_live_ok` preview...
    t.clear();
    master
        .write_all(b"ecoh typo_live_ok")
        .expect("type mistyped command");
    expect_out(&mut master, &mut t, "echo typo_live_ok");

    // ...Right Arrow at EOL must NOT rewrite the buffer; pressing Enter after Right Arrow
    //    must fail (exit 127) and print the post-failure `did you mean:` hint instead of running `echo`.
    t.clear();
    master
        .write_all(b"\x1b[C\r")
        .expect("right arrow + enter must not apply typo fix");
    expect_out(&mut master, &mut t, "did you mean: echo typo_live_ok");
    expect_out(&mut master, &mut t, "(Alt+X)");
    expect_out(&mut master, &mut t, "TYPO> ");

    // 2. Pressing Alt+X on the empty prompt inserts the failed command's fix for review/execution.
    t.clear();
    master
        .write_all(b"\x1bx\r")
        .expect("alt+x on empty prompt inserts post-fail fix");
    expect_out(&mut master, &mut t, "typo_live_ok\r\n");
    expect_out(&mut master, &mut t, "TYPO> ");

    // 3. Inline Alt+X while typing applies the typo fix directly without failing first.
    t.clear();
    master
        .write_all(b"ecoh typo_inline_ok")
        .expect("type second mistyped command");
    expect_out(&mut master, &mut t, "echo typo_inline_ok");

    t.clear();
    master
        .write_all(b"\x1bx\r")
        .expect("alt+x applies inline typo fix");
    expect_out(&mut master, &mut t, "typo_inline_ok\r\n");
    expect_out(&mut master, &mut t, "TYPO> ");

    // 4. A mistyped subcommand that exits non-zero (not 127) must still trigger post-failure
    //    `did you mean:` even though `on_accept_line` recorded it in StatsStore.
    t.clear();
    master
        .write_all(b"demo_cli appyl\r")
        .expect("run mistyped subcommand");
    expect_out(&mut master, &mut t, "unknown: appyl");
    expect_out(&mut master, &mut t, "did you mean: demo_cli apply");
    expect_out(&mut master, &mut t, "(Alt+X)");
    expect_out(&mut master, &mut t, "TYPO> ");

    t.clear();
    master
        .write_all(b"\x1bx\r")
        .expect("alt+x applies subcommand post-fail fix");
    expect_out(&mut master, &mut t, "applied_ok\r\n");
    expect_out(&mut master, &mut t, "TYPO> ");

    let _ = master.write_all(b"exit\r");
    drop(master);
    let _ = child.kill();
    let _ = child.wait();
}

#[test]
#[allow(clippy::too_many_lines)]
fn live_shell_demotes_failing_commands_preserves_sigint_and_gates_destructive_ghosts() {
    let Some(bash) = find_modern_bash() else {
        eprintln!("skipping PTY test: bash 5+ not found");
        return;
    };
    let lib = shared_lib_path();
    let tmp = tempfile::tempdir().expect("tempdir");
    let state_dir = tmp.path().join("state");
    let bin_dir = tmp.path().join("bin");
    fs::create_dir_all(&bin_dir).expect("mkdir bin");
    fs::write(tmp.path().join("src_one.txt"), "hello\n").expect("write src_one.txt");
    fs::write(tmp.path().join("target_one.txt"), "bye\n").expect("write target_one.txt");

    let mycmd = bin_dir.join("mycmd");
    fs::write(
        &mycmd,
        "#!/bin/sh\n\
         case \"$1\" in\n\
           --working) echo RUN_WORKING; exit 0 ;;\n\
           --failing) echo RUN_FAILING; exit 1 ;;\n\
           -f-once)   echo RUN_ONCE; exit 0 ;;\n\
           -f-follow) echo RUN_FOLLOW; exit 130 ;;\n\
         esac\n",
    )
    .expect("write mycmd");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&mycmd, fs::Permissions::from_mode(0o755)).expect("chmod mycmd");
    }

    let rc = tmp.path().join("bashrc");
    fs::write(
        &rc,
        format!(
            "cd '{}'\n\
             export PATH='{}':\"$PATH\"\n\
             export LUMOS_STATE_DIR='{}'\n\
             export HISTFILE='{}'\n\
             export PS1='SAFE> '\n\
             enable -f '{}' lumos\n\
             lumos init\n\
             lumos status\n",
            tmp.path().display(),
            bin_dir.display(),
            state_dir.display(),
            tmp.path().join("bash_history").display(),
            lib.display()
        ),
    )
    .expect("write rc");

    let (mut master, mut child) = spawn_pty_bash(&bash, &rc, tmp.path());
    let mut t = String::new();
    expect_out(&mut master, &mut t, "failure_ranking=true");
    expect_out(&mut master, &mut t, "gate_destructive=true");
    expect_out(&mut master, &mut t, "SAFE> ");

    // 1. Failing command demotion: 1 pass (`mycmd --working`) beats 3 recent fails (`mycmd --failing`).
    for (cmd, marker) in [
        ("mycmd --working", "RUN_WORKING\r\n"),
        ("mycmd --failing", "RUN_FAILING\r\n"),
        ("mycmd --failing", "RUN_FAILING\r\n"),
        ("mycmd --failing", "RUN_FAILING\r\n"),
    ] {
        t.clear();
        master
            .write_all(format!("{cmd}\r").as_bytes())
            .expect("run cmd");
        expect_out(&mut master, &mut t, marker);
        expect_out(&mut master, &mut t, "SAFE> ");
    }

    t.clear();
    master.write_all(b"mycmd --").expect("type prefix");
    expect_out(&mut master, &mut t, "working");
    master.write_all(b"\x1b[C\r").expect("accept + enter");
    expect_out(&mut master, &mut t, "RUN_WORKING\r\n");
    expect_out(&mut master, &mut t, "SAFE> ");

    // 2. Exit 130 (SIGINT) is neutral and not penalized against an older passing sibling.
    for (cmd, marker) in [
        ("mycmd -f-once", "RUN_ONCE\r\n"),
        ("mycmd -f-follow", "RUN_FOLLOW\r\n"),
        ("mycmd -f-follow", "RUN_FOLLOW\r\n"),
        ("mycmd -f-follow", "RUN_FOLLOW\r\n"),
    ] {
        t.clear();
        master
            .write_all(format!("{cmd}\r").as_bytes())
            .expect("run sigint cmd");
        expect_out(&mut master, &mut t, marker);
        expect_out(&mut master, &mut t, "SAFE> ");
    }

    t.clear();
    master.write_all(b"mycmd -f-").expect("type sigint prefix");
    expect_out(&mut master, &mut t, "follow");
    master
        .write_all(b"\x1b[C\r")
        .expect("accept sigint + enter");
    expect_out(&mut master, &mut t, "RUN_FOLLOW\r\n");
    expect_out(&mut master, &mut t, "SAFE> ");

    // 3. Destructive gating: Mutate (`cp`) after 1 run, Destroy (`rm -f`) after 2 runs.
    for cmd in ["cp src_one.txt dst_one.txt", "rm -f target_one.txt"] {
        t.clear();
        master
            .write_all(format!("{cmd}\r").as_bytes())
            .expect("run destructive seed");
        expect_out(&mut master, &mut t, "SAFE> ");
    }

    // `cp ` stays un-ghosted (0 target chars).
    t.clear();
    master.write_all(b"cp ").expect("type cp space");
    expect_out(&mut master, &mut t, "cp ");
    master
        .write_all(b"\x1b[C\x01echo 'BUF=\x05'\r")
        .expect("inspect cp space buffer");
    expect_out(&mut master, &mut t, "BUF=cp \r\n");
    expect_out(&mut master, &mut t, "SAFE> ");

    // `cp sr` completes after 1 good run.
    t.clear();
    master.write_all(b"cp sr").expect("type cp sr");
    expect_out(&mut master, &mut t, "c_one.txt dst_one.txt");
    master
        .write_all(b"\x1b[C\x01echo 'BUF=\x05'\r")
        .expect("inspect cp sr buffer");
    expect_out(&mut master, &mut t, "BUF=cp src_one.txt dst_one.txt\r\n");
    expect_out(&mut master, &mut t, "SAFE> ");

    // `rm `, `rm -f `, and (after only 1 run) `rm -f ta` all stay un-ghosted.
    for blocked in ["rm ", "rm -f ", "rm -f ta"] {
        t.clear();
        master.write_all(blocked.as_bytes()).expect("type blocked");
        expect_out(&mut master, &mut t, blocked);
        master
            .write_all(b"\x1b[C\x01echo 'BUF=\x05'\r")
            .expect("inspect blocked buffer");
        expect_out(&mut master, &mut t, &format!("BUF={blocked}\r\n"));
        expect_out(&mut master, &mut t, "SAFE> ");
    }

    // After a 2nd successful `rm -f target_one.txt`, `rm -f ta` completes.
    t.clear();
    master
        .write_all(b"rm -f target_one.txt\r")
        .expect("2nd rm run");
    expect_out(&mut master, &mut t, "SAFE> ");

    t.clear();
    master.write_all(b"rm -f ta").expect("type rm -f ta");
    expect_out(&mut master, &mut t, "rget_one.txt");
    master
        .write_all(b"\x1b[C\x01echo 'BUF=\x05'\r")
        .expect("inspect allowed rm buffer");
    expect_out(&mut master, &mut t, "BUF=rm -f target_one.txt\r\n");
    expect_out(&mut master, &mut t, "SAFE> ");

    // Turning off the destructive gate via env var lifts it immediately on the next prompt.
    t.clear();
    master
        .write_all(b"export LUMOS_SUGGEST_GATE_DESTRUCTIVE=0\r")
        .expect("disable destructive gate");
    expect_out(&mut master, &mut t, "SAFE> ");

    t.clear();
    master.write_all(b"rm ").expect("type rm with gate off");
    expect_out(&mut master, &mut t, "-f target_one.txt");
    master
        .write_all(b"\x1b[C\x01echo 'BUF=\x05'\r")
        .expect("inspect ungated rm buffer");
    expect_out(&mut master, &mut t, "BUF=rm -f target_one.txt\r\n");
    expect_out(&mut master, &mut t, "SAFE> ");

    let _ = master.write_all(b"exit\r");
    drop(master);
    let _ = child.kill();
    let _ = child.wait();
}

#[test]
#[allow(clippy::too_many_lines)]
fn ctrl_r_demotes_failing_typos_and_honors_toggle_and_fallback() {
    let Some(bash) = find_modern_bash() else {
        eprintln!("skipping PTY test: bash 5+ not found");
        return;
    };
    let lib = shared_lib_path();
    let tmp = tempfile::tempdir().expect("tempdir");
    let state_dir = tmp.path().join("state");
    let bin_dir = tmp.path().join("bin");
    fs::create_dir_all(&bin_dir).expect("mkdir bin");

    let tofu_demo = bin_dir.join("tofu_demo");
    fs::write(
        &tofu_demo,
        "#!/bin/sh\n\
         case \"$1\" in\n\
           apply) echo TOFU_APPLY; exit 0 ;;\n\
           *)     echo TOFU_APPYL; exit 1 ;;\n\
         esac\n",
    )
    .expect("write tofu_demo");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&tofu_demo, fs::Permissions::from_mode(0o755))
            .expect("chmod tofu_demo");
    }

    let rc = tmp.path().join("bashrc");
    fs::write(
        &rc,
        format!(
            "cd '{}'\n\
             export PATH='{}':\"$PATH\"\n\
             export LUMOS_STATE_DIR='{}'\n\
             export HISTFILE='{}'\n\
             export PS1='CTRLR> '\n\
             enable -f '{}' lumos\n\
             lumos init\n",
            tmp.path().display(),
            bin_dir.display(),
            state_dir.display(),
            tmp.path().join("bash_history").display(),
            lib.display(),
        ),
    )
    .expect("write rc");

    let (mut master, mut child) = spawn_pty_bash(&bash, &rc, tmp.path());
    let mut t = String::new();
    expect_out(&mut master, &mut t, "CTRLR> ");

    // Run working `tofu_demo apply` first, then failing typo `tofu_demo appyl` more recently.
    t.clear();
    master.write_all(b"tofu_demo apply\r").expect("run apply");
    expect_out(&mut master, &mut t, "TOFU_APPLY\r\n");
    expect_out(&mut master, &mut t, "CTRLR> ");

    t.clear();
    master.write_all(b"tofu_demo appyl\r").expect("run appyl");
    expect_out(&mut master, &mut t, "TOFU_APPYL\r\n");
    expect_out(&mut master, &mut t, "CTRLR> ");

    // 1. Default failure_ranking=true: Ctrl+R `^tofu_demo app` selects `tofu_demo apply` over `tofu_demo appyl`.
    t.clear();
    master.write_all(b"\x12").expect("open Ctrl+R");
    expect_out(&mut master, &mut t, "[GLOBAL]");
    t.clear();
    master
        .write_all(b"^tofu_demo app")
        .expect("type query in Ctrl+R");
    expect_out(&mut master, &mut t, "2/");
    t.clear();
    master
        .write_all(b"\r")
        .expect("accept Ctrl+R selection into buffer");
    expect_out(&mut master, &mut t, "tofu_demo");
    master
        .write_all(b"\x01echo 'PICK=\x05'\r")
        .expect("inspect chosen command");
    expect_out(&mut master, &mut t, "PICK=tofu_demo apply\r\n");
    expect_out(&mut master, &mut t, "CTRLR> ");

    // 2. Disabling failure ranking via env var restores newest local `tofu_demo appyl` to #1.
    t.clear();
    master
        .write_all(b"export LUMOS_SUGGEST_FAILURE_RANKING=0\r")
        .expect("disable failure ranking");
    expect_out(&mut master, &mut t, "CTRLR> ");

    t.clear();
    master
        .write_all(b"\x12")
        .expect("open Ctrl+R with toggle off");
    expect_out(&mut master, &mut t, "[GLOBAL]");
    t.clear();
    master
        .write_all(b"^tofu_demo app")
        .expect("type query with toggle off");
    expect_out(&mut master, &mut t, "2/");
    t.clear();
    master
        .write_all(b"\r")
        .expect("accept Ctrl+R with toggle off");
    expect_out(&mut master, &mut t, "tofu_demo");
    master
        .write_all(b"\x01echo 'PICK=\x05'\r")
        .expect("inspect chosen command with toggle off");
    expect_out(&mut master, &mut t, "PICK=tofu_demo appyl\r\n");
    expect_out(&mut master, &mut t, "CTRLR> ");

    // 3. With LUMOS_HISTORY_STORE=0 (no structured DB executions), in-memory outcomes still demote
    //    `tofu_demo appyl` below `tofu_demo apply`.
    t.clear();
    master
        .write_all(b"export LUMOS_SUGGEST_FAILURE_RANKING=1 LUMOS_HISTORY_STORE=0\r")
        .expect("re-enable failure ranking with history store off");
    expect_out(&mut master, &mut t, "CTRLR> ");

    t.clear();
    master
        .write_all(b"\x12")
        .expect("open Ctrl+R in fallback mode");
    expect_out(&mut master, &mut t, "[GLOBAL]");
    t.clear();
    master
        .write_all(b"^tofu_demo app")
        .expect("type query in fallback mode");
    expect_out(&mut master, &mut t, "2/");
    t.clear();
    master
        .write_all(b"\r")
        .expect("accept Ctrl+R in fallback mode");
    expect_out(&mut master, &mut t, "tofu_demo");
    master
        .write_all(b"\x01echo 'PICK=\x05'\r")
        .expect("inspect chosen command in fallback mode");
    expect_out(&mut master, &mut t, "PICK=tofu_demo apply\r\n");
    expect_out(&mut master, &mut t, "CTRLR> ");

    let _ = master.write_all(b"exit\r");
    drop(master);
    let _ = child.kill();
    let _ = child.wait();
}

#[test]
#[allow(clippy::too_many_lines)]
fn configurable_keybindings_remap_disable_auto_reload_warn_and_restore_cleanly() {
    let Some(bash) = find_modern_bash() else {
        eprintln!("skipping PTY test: bash 5+ not found");
        return;
    };
    let lib = shared_lib_path();
    let tmp = tempfile::tempdir().expect("tempdir");
    let state_dir = tmp.path().join("state");
    let cfg_path = tmp.path().join("config.toml");
    fs::write(tmp.path().join("unique_tab_file_xyz.txt"), "hi\n").expect("seed completion file");

    fs::write(
        &cfg_path,
        "[alias_expand]\n\
         enabled = false\n\
         [keybindings]\n\
         toggle_sudo = \"Alt+G\"\n\
         typo_fix = \"Alt+T\"\n\
         history_picker = \"none\"\n",
    )
    .expect("write initial config");

    let rc = tmp.path().join("bashrc_kb");
    fs::write(
        &rc,
        format!(
            "cd '{}'\n\
             export LUMOS_STATE_DIR='{}'\n\
             export LUMOS_CONFIG='{}'\n\
             export HISTFILE='{}'\n\
             export PS1='KB> '\n\
             bind '\"\\eg\": \"_PRE_LUMOS_MACRO\"'\n\
             bind '\"\\C-i\": menu-complete'\n\
             enable -f '{}' lumos\n\
             lumos init\n",
            tmp.path().display(),
            state_dir.display(),
            cfg_path.display(),
            tmp.path().join("bash_history").display(),
            lib.display()
        ),
    )
    .expect("write rc");

    let (mut master, mut child) = spawn_pty_bash(&bash, &rc, tmp.path());
    let mut t = String::new();
    expect_out(&mut master, &mut t, "KB> ");

    // 1. `toggle_sudo = "Alt+G"`: default Alt+S must not insert sudo, while Alt+G toggles sudo.
    t.clear();
    master
        .write_all(b"echo remapped_ok\x1bs\r")
        .expect("Alt+S should not toggle sudo when remapped");
    expect_out(&mut master, &mut t, "remapped_ok\r\n");
    expect_out(&mut master, &mut t, "KB> ");

    t.clear();
    master
        .write_all(b"echo sudo_via_alt_g\x1bg\x01printf 'LINE=%s\\n' '\x05'\r")
        .expect("Alt+G toggles sudo");
    expect_out(&mut master, &mut t, "LINE=sudo echo sudo_via_alt_g\r\n");
    expect_out(&mut master, &mut t, "KB> ");

    // 2. `typo_fix = "Alt+T"` prints dynamic `(Alt+T)` hint and accepts via Alt+T.
    t.clear();
    master
        .write_all(b"ecoh dynamic_hint_ok\r")
        .expect("run typo");
    expect_out(&mut master, &mut t, "did you mean: echo dynamic_hint_ok");
    expect_out(&mut master, &mut t, "(Alt+T)");
    expect_out(&mut master, &mut t, "KB> ");

    t.clear();
    master
        .write_all(b"\x1bt\r")
        .expect("Alt+T accepts post-fail typo fix");
    expect_out(&mut master, &mut t, "dynamic_hint_ok\r\n");
    expect_out(&mut master, &mut t, "KB> ");

    // 3. `history_picker = "none"` leaves Ctrl+R bound to stock Readline reverse-search-history.
    t.clear();
    master
        .write_all(b"bind -q reverse-search-history\r")
        .expect("query reverse-search-history");
    expect_out(
        &mut master,
        &mut t,
        "reverse-search-history can be invoked via \"\\C-r\"",
    );
    expect_out(&mut master, &mut t, "KB> ");

    // 4. Auto-reload on `config.toml` save (without running `lumos reload`):
    //    - restores Alt+G back to `_PRE_LUMOS_MACRO`
    //    - binds multi-key chord `"Ctrl+X s"` to `toggle_sudo`
    //    - omits parenthetical hint when `typo_fix = "none"`
    //    - binds `accept_suggestion = "Tab"` (accepts ghost at EOL, falls back to completion otherwise)
    t.clear();
    master
        .write_all(b"echo tab_ghost_target_line\r")
        .expect("seed history for tab ghost");
    expect_out(&mut master, &mut t, "tab_ghost_target_line\r\n");
    expect_out(&mut master, &mut t, "KB> ");

    fs::write(
        &cfg_path,
        "[alias_expand]\n\
         enabled = false\n\
         [keybindings]\n\
         toggle_sudo = \"Ctrl+X s\"\n\
         typo_fix = \"none\"\n\
         accept_suggestion = \"Tab\"\n",
    )
    .expect("update config for auto-reload");

    t.clear();
    master
        .write_all(b"echo AUTO_TRIGGER\r")
        .expect("trigger prompt boundary for auto-reload");
    expect_out(&mut master, &mut t, "AUTO_TRIGGER\r\n");
    expect_out(&mut master, &mut t, "KB> ");

    // Alt+G restored its pre-Lumos macro!
    t.clear();
    master
        .write_all(b"echo macro\x1bg\r")
        .expect("Alt+G invokes restored pre-Lumos macro");
    expect_out(&mut master, &mut t, "macro_PRE_LUMOS_MACRO\r\n");
    expect_out(&mut master, &mut t, "KB> ");

    // Multi-key chord `Ctrl+X s` toggles sudo!
    t.clear();
    master
        .write_all(b"echo chord_ok\x18s\x01printf 'CHORD=%s\\n' '\x05'\r")
        .expect("Ctrl+X s toggles sudo");
    expect_out(&mut master, &mut t, "CHORD=sudo echo chord_ok\r\n");
    expect_out(&mut master, &mut t, "KB> ");

    // `typo_fix = "none"` omits `(Alt+` shortcut label in hint.
    t.clear();
    master
        .write_all(b"ecoh no_key_hint\r")
        .expect("typo with disabled key");
    expect_out(&mut master, &mut t, "did you mean: echo no_key_hint");
    expect_out(&mut master, &mut t, "KB> ");
    assert!(
        !t.contains("(Alt+"),
        "disabled typo_fix should omit shortcut parenthetical: {t:?}"
    );

    // `accept_suggestion = "Tab"` accepts ghost at EOL...
    t.clear();
    master.write_all(b"echo tab_ghost_t").expect("type prefix");
    expect_out(&mut master, &mut t, "arget_line");
    t.clear();
    master.write_all(b"\t\r").expect("Tab accepts ghost");
    expect_out(&mut master, &mut t, "tab_ghost_target_line\r\n");
    expect_out(&mut master, &mut t, "KB> ");

    // ...and falls back to Readline completion when no ghost is active!
    t.clear();
    master
        .write_all(b"echo unique_tab_file_\t\r")
        .expect("Tab completes filename when no ghost");
    expect_out(&mut master, &mut t, "unique_tab_file_xyz.txt\r\n");
    expect_out(&mut master, &mut t, "KB> ");

    // 5. Manual `bind` run after `lumos init` is preserved across `lumos reload`, and valid reload is silent.
    t.clear();
    master
        .write_all(b"bind '\"\\C-xs\": \"_MANUAL_AFTER\"'\r")
        .expect("manual bind over Ctrl+X s");
    expect_out(&mut master, &mut t, "KB> ");

    fs::write(
        &cfg_path,
        "[alias_expand]\n\
         enabled = false\n\
         [keybindings]\n\
         toggle_sudo = \"Alt+S\"\n",
    )
    .expect("write valid Alt+S config");

    t.clear();
    master
        .write_all(b"lumos reload 2>reload_err.txt && printf 'ERR_LEN=%s\\n' \"$(wc -c < reload_err.txt | tr -d ' ')\"\r")
        .expect("silent valid reload");
    expect_out(&mut master, &mut t, "ERR_LEN=0");
    expect_out(&mut master, &mut t, "KB> ");

    t.clear();
    master
        .write_all(b"echo keep\x18s\r")
        .expect("manual bind preserved");
    expect_out(&mut master, &mut t, "keep_MANUAL_AFTER\r\n");
    expect_out(&mut master, &mut t, "KB> ");

    // 6. Invalid key spec + explicit-over-default collision emit warnings on `lumos reload` and `lumos doctor`,
    //    and explicit `toggle_sudo = "Alt+E"` wins over default `expand_line`.
    fs::write(
        &cfg_path,
        "[keybindings]\n\
         toggle_sudo = \"Alt+E\"\n\
         fuzzy_next = \"Alt+Bogus\"\n",
    )
    .expect("write conflicting/invalid config");

    t.clear();
    master
        .write_all(b"lumos reload\r")
        .expect("reload with warnings");
    expect_out(&mut master, &mut t, "toggle_sudo");
    expect_out(&mut master, &mut t, "expand_line");
    expect_out(&mut master, &mut t, "Alt+Bogus");
    expect_out(&mut master, &mut t, "KB> ");

    t.clear();
    master
        .write_all(b"lumos doctor\r")
        .expect("doctor surfaces keybinding warnings");
    expect_out(&mut master, &mut t, "keybindings_warning:");
    expect_out(&mut master, &mut t, "Alt+Bogus");
    expect_out(&mut master, &mut t, "KB> ");

    t.clear();
    master
        .write_all(b"echo explicit_wins\x1be\x01printf 'WIN=%s\\n' '\x05'\r")
        .expect("Alt+E runs toggle_sudo");
    expect_out(&mut master, &mut t, "WIN=sudo echo explicit_wins\r\n");
    expect_out(&mut master, &mut t, "KB> ");

    // 7. In `set -o vi` insert mode, pressing Ctrl+F with no ghost must not insert a literal ^F byte,
    //    and `enable -d lumos` restores pre-Lumos bindings (including menu-complete on Tab).
    fs::write(&cfg_path, "").expect("reset config to defaults");
    t.clear();
    master
        .write_all(b"lumos reload && set -o vi\r")
        .expect("reload defaults + set -o vi");
    expect_out(&mut master, &mut t, "KB> ");

    t.clear();
    master
        .write_all(b"printf 'VIF=[%s]\\n' \"zz_no_ghost_here\x06\"\r")
        .expect("Ctrl+F in vi-insert without ghost");
    expect_out(&mut master, &mut t, "VIF=[zz_no_ghost_here]\r\n");
    expect_out(&mut master, &mut t, "KB> ");

    t.clear();
    master
        .write_all(b"set -o emacs && enable -d lumos && bind -q menu-complete\r")
        .expect("unload lumos and check restored Tab binding");
    expect_out(
        &mut master,
        &mut t,
        "menu-complete can be invoked via \"\\C-i\"",
    );
    expect_out(&mut master, &mut t, "KB> ");

    let _ = master.write_all(b"exit\r");
    drop(master);
    let _ = child.kill();
    let _ = child.wait();
}

#[test]
fn bracketed_multiline_paste_returns_to_prompt_and_runs_every_line() {
    let Some(bash) = find_modern_bash() else {
        eprintln!("skipping PTY test: Bash 5+ not found");
        return;
    };
    let lib = shared_lib_path();
    let tmp = tempfile::tempdir().expect("tempdir");
    let state_dir = tmp.path().join("state");

    let rc = tmp.path().join("bashrc_paste");
    fs::write(
        &rc,
        format!(
            "PS1='PASTE_PROMPT> '\n\
             export LUMOS_STATE_DIR='{}'\n\
             bind 'set enable-bracketed-paste on'\n\
             enable -f '{}' lumos\n\
             lumos init\n",
            state_dir.display(),
            lib.display()
        ),
    )
    .expect("write rc");

    let (mut master, mut child) = spawn_pty_bash(&bash, &rc, tmp.path());
    let mut transcript = String::new();
    expect_out(&mut master, &mut transcript, "PASTE_PROMPT> ");

    transcript.clear();
    master
        .write_all(b"\x1b[200~echo paste_one \\\n  paste_two\necho paste_three\n\x1b[201~")
        .expect("bracketed paste");
    master.write_all(b"\r").expect("enter");
    expect_out(&mut master, &mut transcript, "paste_one paste_two\r\n");
    expect_out(&mut master, &mut transcript, "paste_three\r\n");
    expect_out(&mut master, &mut transcript, "PASTE_PROMPT> ");

    let _ = master.write_all(b"exit\r");
    drop(master);
    let _ = child.kill();
    let _ = child.wait();
}

#[test]
fn multiline_buffer_edits_with_alt_enter_up_down_home_and_end() {
    let Some(bash) = find_modern_bash() else {
        eprintln!("skipping PTY test: Bash 5+ not found");
        return;
    };
    let lib = shared_lib_path();
    let tmp = tempfile::tempdir().expect("tempdir");
    let state_dir = tmp.path().join("state");

    let rc = tmp.path().join("bashrc_multiline");
    fs::write(
        &rc,
        format!(
            "PS1='ML_PROMPT> '\n\
             export LUMOS_STATE_DIR='{}'\n\
             enable -f '{}' lumos\n\
             lumos init\n",
            state_dir.display(),
            lib.display()
        ),
    )
    .expect("write rc");

    let (mut master, mut child) = spawn_pty_bash(&bash, &rc, tmp.path());
    let mut transcript = String::new();
    expect_out(&mut master, &mut transcript, "ML_PROMPT> ");

    // Up moves from line 2 to the end of line 1 instead of recalling history.
    transcript.clear();
    master
        .write_all(b"echo one\x1b\recho two\x1b[A$((1+1))\r")
        .expect("Alt+Enter then Up");
    expect_out(&mut master, &mut transcript, "one2\r\n");
    expect_prompt_after(&mut master, &mut transcript, "two\r\n", "ML_PROMPT> ");

    // Home jumps to the start of the current line only.
    transcript.clear();
    master
        .write_all(b"echo p1\x1b\recho q1\x1b[Hecho R$((40+2))_\r")
        .expect("Home on line 2");
    expect_out(&mut master, &mut transcript, "p1\r\n");
    expect_prompt_after(
        &mut master,
        &mut transcript,
        "R42_echo q1\r\n",
        "ML_PROMPT> ",
    );

    // End (no ghost to accept) stops at the end of line 1, not the end of the buffer.
    transcript.clear();
    master
        .write_all(b"echo e1\x1b\recho e2\x1b[A\x01\x1b[F$((2+3))\r")
        .expect("Up, Ctrl+A, End on line 1");
    expect_out(&mut master, &mut transcript, "e15\r\n");
    expect_prompt_after(&mut master, &mut transcript, "e2\r\n", "ML_PROMPT> ");

    // Down keeps the column when moving back to line 2.
    transcript.clear();
    master
        .write_all(b"echo d1\x1b\recho d2\x1b[A\x01\x1b[Becho D$((3+4))_;\r")
        .expect("Up, Ctrl+A, Down");
    expect_out(&mut master, &mut transcript, "d1\r\n");
    expect_out(&mut master, &mut transcript, "D7_\r\n");
    expect_prompt_after(&mut master, &mut transcript, "d2\r\n", "ML_PROMPT> ");

    // Up on an empty prompt recalls the whole multi-line command; the next Up edits line 1.
    transcript.clear();
    master
        .write_all(b"\x1b[A\x1b[A$((8+1))\r")
        .expect("recall multi-line history and edit line 1");
    expect_out(&mut master, &mut transcript, "d19\r\n");
    expect_prompt_after(&mut master, &mut transcript, "D7_\r\n", "ML_PROMPT> ");

    let _ = master.write_all(b"exit\r");
    drop(master);
    let _ = child.kill();
    let _ = child.wait();
}

#[test]
fn multiline_lines_indent_with_tab_and_get_history_ghosts_from_the_line_being_typed() {
    let Some(bash) = find_modern_bash() else {
        eprintln!("skipping PTY test: Bash 5+ not found");
        return;
    };
    let lib = shared_lib_path();
    let tmp = tempfile::tempdir().expect("tempdir");
    let hist = tmp.path().join("history");
    fs::write(&hist, "echo mid_line_ghost_target\n").expect("seed history");
    let rc = tmp.path().join("bashrc_ml_tab");
    fs::write(
        &rc,
        format!(
            "PS1='MT_PROMPT> '\n\
             HISTFILE='{}'\n\
             history -r\n\
             export LUMOS_STATE_DIR='{}'\n\
             enable -f '{}' lumos\n\
             lumos init\n",
            hist.display(),
            tmp.path().join("state").display(),
            lib.display()
        ),
    )
    .expect("write rc");

    let (mut master, mut child) = spawn_pty_bash(&bash, &rc, tmp.path());
    let mut transcript = String::new();
    expect_out(&mut master, &mut transcript, "MT_PROMPT> ");

    // 1. Tab at the start of a line indents it, even inside an open quote.
    transcript.clear();
    master
        .write_all(b"printf '%s|' \"a\x1b\r\tb\"\r")
        .expect("indent second line");
    expect_prompt_after(&mut master, &mut transcript, "a\r\n  b|", "MT_PROMPT> ");

    // 2. On the second line of a loop, history suggests from what that line holds, and Right
    //    accepts it there.
    transcript.clear();
    master
        .write_all(b"for i in 1; do\x1b\r\techo mid_")
        .expect("type loop body");
    expect_out(&mut master, &mut transcript, "line_ghost_target");
    master
        .write_all(b"\x1b[C\x1b\rdone\r")
        .expect("accept ghost and run");
    expect_prompt_after(
        &mut master,
        &mut transcript,
        "\rmid_line_ghost_target\r\n",
        "MT_PROMPT> ",
    );

    let _ = master.write_all(b"exit\r");
    drop(master);
    let _ = child.kill();
    let _ = child.wait();
}

#[test]
fn smart_enter_keeps_unfinished_commands_editable_and_ctrl_j_runs_anyway() {
    let Some(bash) = find_modern_bash() else {
        eprintln!("skipping PTY test: Bash 5+ not found");
        return;
    };
    let lib = shared_lib_path();
    let tmp = tempfile::tempdir().expect("tempdir");
    let state_dir = tmp.path().join("state");

    let config = tmp.path().join("config.toml");
    fs::write(&config, "[keybindings]\nrun_now = \"Alt+R\"\n").expect("write config");
    let rc = tmp.path().join("bashrc_smart_enter");
    fs::write(
        &rc,
        format!(
            "PS1='SE_PROMPT> '\n\
             PS2='SE_MORE> '\n\
             export LUMOS_STATE_DIR='{}'\n\
             export LUMOS_CONFIG='{}'\n\
             LUMOS_SMART_ENTER=1\n\
             enable -f '{}' lumos\n\
             lumos init\n",
            state_dir.display(),
            config.display(),
            lib.display()
        ),
    )
    .expect("write rc");

    let (mut master, mut child) = spawn_pty_bash(&bash, &rc, tmp.path());
    let mut transcript = String::new();
    expect_out(&mut master, &mut transcript, "SE_PROMPT> ");

    // Enter inside an open loop adds lines instead of handing Bash an incomplete command.
    transcript.clear();
    master
        .write_all(b"for i in 1 2; do\recho it$((i*10))\rdone\r")
        .expect("type loop with Enter");
    expect_out(&mut master, &mut transcript, "it10\r\n");
    expect_prompt_after(&mut master, &mut transcript, "it20\r\n", "SE_PROMPT> ");
    assert!(
        !transcript.contains("SE_MORE> "),
        "smart Enter fell through to Bash's PS2 continuation:\n{transcript}"
    );

    // Ctrl+J submits unconditionally, so Bash takes over with its own PS2 prompt.
    transcript.clear();
    master
        .write_all(b"if true; then\n")
        .expect("Ctrl+J on unfinished if");
    expect_out(&mut master, &mut transcript, "SE_MORE> ");
    master
        .write_all(b"echo forced_$((6*7)); fi\r")
        .expect("finish if at PS2");
    expect_prompt_after(&mut master, &mut transcript, "forced_42\r\n", "SE_PROMPT> ");

    // A configured `run_now` key does the same as Ctrl+J.
    transcript.clear();
    master
        .write_all(b"if true; then\x1br")
        .expect("run_now on unfinished if");
    expect_out(&mut master, &mut transcript, "SE_MORE> ");
    master
        .write_all(b"echo via_run_now; fi\r")
        .expect("finish if at PS2");
    expect_prompt_after(
        &mut master,
        &mut transcript,
        "via_run_now\r\n",
        "SE_PROMPT> ",
    );

    let _ = master.write_all(b"exit\r");
    drop(master);
    let _ = child.kill();
    let _ = child.wait();
}
