# Changelog

All notable changes to Lumos are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/2.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.6.1] - 2026-12-18

### Fixed

- **History ghost suggestions with missing paths**: skip history ghost entries whose path-shaped arguments no longer exist on disk, and fall through to the next history match.

## [0.6.0] - 2026-12-14

### Added

- **Configurable keybindings (`[keybindings]`)**: remap Lumos actions to custom key sequences in `config.toml`, applied across `emacs`, `vi-insert`, and (where non-conflicting) `vi-command` keymaps, with your previous Readline bindings restored on reload or `enable -d lumos`.

### Fixed

- **Subcommand typo suggestions**: ghost text no longer suggests a mistyped subcommand that has only ever failed (for example `tofu appyl`) when a working command differing by one edit exists, so the intended command (`tofu apply`) is suggested instead; commands that fail legitimately are unaffected.

## [0.5.0] - 2026-12-10

### Added

- **Bundled SQLite state store (`lumos.db`)**: replaced `history.tsv` and `stats.tsv` with a `0600` WAL-mode SQLite database (`~/.local/state/lumos/lumos.db`) recording per-execution metadata (`timestamp`, `duration_ms`, `exit_code`, `cwd`, `git_root`, `host`, `session_id`, and expanded command), automatically migrating existing TSV and `.bash_history` data once without modifying legacy files, and syncing across open shells at prompt boundaries.
- **`Ctrl+R` scope cycling (`Ctrl+D`) and session-first `Up` history**: cycle `Ctrl+R` search across `Global`, `Session`, `Dir`, `Git Repo`, and `Host` scopes with live scope badges and counts, and prefer current-session matches on `Up`-arrow prefix navigation before falling back to shared history (`history.prefer_session`, `LUMOS_HISTORY_PREFER_SESSION`).
- **`Ctrl+R` structured filters and `fzf`-style match operators**: filter history by `cwd:`, `exit:`, `after:`, `before:`, and `duration:` (including relative ages and `ms`/`s`/`m`/`h`/`d` units), and refine text queries with `^prefix`, `suffix$`, `^exact$`, `'exact`, and `!negate` operators.
- **Scope-ranked ghost autosuggestions**: rank ghost-text suggestions by current git repository (unifying linked git worktrees under their shared repository root), then current working directory, then global history.
- **Empty-prompt next-command prediction**: predict the next likely command on an empty prompt from recent session transitions, exit status, and repository/directory context (`features.predict_next`, `LUMOS_PREDICT_NEXT`).
- **Offline typo fix (`Alt+X`) and subcommand highlighting**: detect mistyped commands and subcommands offline, highlight unrecognized subcommands (`colors.invalid_subcommand`), preview fixes inline (`→ <fix>`) or above the prompt after failed commands (`did you mean: ... (Alt+X)`), and apply them explicitly with `Alt+X` (`features.typo_fix`, `LUMOS_TYPO_FIX`).
- **Failure-aware ranking and destructive command gating**: demote failing commands across inline suggestions and `Ctrl+R` search (while keeping a sole failing match available and bypassing demotion on explicit `exit:` filters), and gate destructive inline ghost suggestions behind non-failing run thresholds and an explicit typed target (`[suggest]` options `failure_ranking`, `gate_destructive`, `destructive_min_chars`, `destructive_extra`, `destructive_ignore` and `LUMOS_SUGGEST_*` overrides).

### Changed

- **Default `history.max_entries` cap increased to `100000`**: raised the default retained history cap from `25000` to `100000` execution events.
- **`lumos doctor` state reporting**: updated `lumos doctor` to report `state_db` status.

## [0.4.0] - 2026-12-09

### Added

- **Config management commands (`lumos config`)**: added `lumos config default` (print a full commented reference `config.toml`), `lumos config diff` (list options missing from your `config.toml` with their active defaults), and `lumos config sync` (insert missing options as commented lines while following symlinks), plus a `lumos doctor` hint when new options are available.

### Fixed

- **Mid-line Tab completion spacing**: avoided inserting a duplicate trailing space when accepting a `Tab` completion before existing whitespace.
- **macOS `/dev/tty` picker responsiveness**: used `select(2)` (with `revents`-checked `poll(2)` fallback) and `TCSANOW` in raw-mode transitions so the `Shift+Tab` tree picker streams items reliably on macOS without blocking.

## [0.3.1] - 2026-12-09

Includes all security hardening and opt-in default changes from `0.3.0` (whose CI run was cancelled before publishing).

### Changed

- **Release notes sourced from `CHANGELOG.md`**: the release workflow now extracts the matching version section directly from `CHANGELOG.md` into the GitHub Release body, and `just release` verifies the section exists before tagging.
- **Consolidated macOS release builds**: both `aarch64-apple-darwin` and `x86_64-apple-darwin` release archives now build on a single macOS runner to reduce queue contention.

## [0.3.0] - 2026-12-09

### Security

- **Terminal & highlight sanitization**: stripped unsafe terminal control sequences (including C1 controls and bidirectional overrides) from rendered ghost text, picker rows, `LS_COLORS`, and parsed `--help` output; fixed UTF-8 backslash span slicing in the lexer.
- **Shell-quoted path completions & ghost suggestions**: shell-quote filename completions and path suggestions so filenames containing spaces or shell metacharacters cannot inject unintended shell syntax.
- **Primary-prompt & FFI hardening**: restricted hooks to the primary `PS1` prompt (skipping `PS2`, heredocs, and `read` prompts), masked async signals in background worker threads, freed Readline-allocated buffers with `xfree`, and ensured clean hook detachment.
- **Hardened `--help` probes & local file reads**: isolated probe subprocesses (sanitized environment, dedicated process group with timeout/kill, bounded output) and bounded local `justfile`/`Makefile` reads.
- **Private state permissions & history hygiene**: enforced `0700` state directories and `0600` birth permissions on history/stats files, preserved raw bytes and timestamped multi-line entries during history deduplication/deletion, and expanded secret scrubbing.
- **Supply-chain & installer hardening**: hardened `share/lumos.bash` and `install.sh`, SHA-pinned GitHub Actions with build provenance attestations, added Dependabot config, and updated `SECURITY.md`.

### Changed

- **`features.auto_probe` now defaults to `false`**: background `--help` probing of typed commands is now opt-in (`features.auto_probe = true` in `~/.config/lumos/config.toml` or `LUMOS_AUTO_PROBE=1`). On-demand `Shift+Tab` subcommand discovery remains enabled by default.
- **`history.dedup_bash_histfile` now defaults to `false`**: automatic rewriting of `~/.bash_history` is now opt-in (`history.dedup_bash_histfile = true` or `LUMOS_HISTORY_DEDUP_BASH_HISTFILE=1`). `lumos dedup-history` remains available on demand.

## [0.2.0] - 2026-12-09

### Changed

- **Async `$PATH` & catalog loading**: moved `$PATH` scanning (with mtime directory caching) and initial catalog loading off the interactive startup path, and switched frecency stats persistence to append-only deltas.
- **Lower per-keystroke latency**: cached filesystem, config, and history lookups per keystroke, skipped slow-mount probes, and skipped redisplay overlays while keyboard input is pending.
- **Faster fuzzy matching**: added a zero-allocation pre-filter, reusable scratch buffers, and `O(Q*C)` dynamic-programming scoring.

### Fixed

- **Terminal resize handling**: delegated `SIGWINCH` redisplay to Readline's native resize handler.
- **Pending-input & probe safety**: guarded ghost text and finalization while input is pending and moved probe checks off the main thread.
- **Cached tree headers**: preserved underscores and dots in cached command tree headers.

## [0.1.0] - 2026-12-08

Initial public release of **Lumos** — a native Bash 5+ line-editor plugin (`enable -f`) written in Rust.

### Added

- **Ghost & inline fuzzy autosuggestions** ranked by directory-scoped frecency across history, aliases, `$PATH` commands, dynamically discovered `--help` subcommand trees, local `justfile`/`Makefile` recipes, and filesystem paths.
- **Live syntax highlighting & Omarchy theme sync** (`theme = "auto" | "omarchy" | "ansi"`, `LUMOS_THEME`) following `~/.local/state/omarchy/current/theme/colors.toml` live across dark and light themes, with per-token overrides in `~/.config/lumos/config.toml`.
- **Native inline fuzzy pickers** (zero subprocesses) for `Ctrl+R` history search, multi-candidate `Tab` completion, and `Shift+Tab` subcommand-tree discovery.
- **Alias, dot-path, and abbreviation expansion** with dim inline previews, `Alt+E` in-place expansion, `Alt+S` `sudo` toggle, and prefix-filtered `↑`/`↓` history navigation.
- **Structured, cross-shell history store** (`~/.local/state/lumos/history.tsv`, mode `0600`) with secret scrubbing, exit-`127` typo dropping, and `HISTCONTROL`/`HISTIGNORE` support.
- **Shell & environment hardening**: safe `enable -d lumos` unload (`lumos_builtin_unload` + `RTLD_NODELETE`), full Emacs + Vi (`vi-insert` / `vi-command`) keymap support, `lumos doctor` diagnostics, `TERM=dumb`/`TERM=linux`/`NO_COLOR` guards, and glibc `2.28` release compatibility.
- **Packaging**: `install.sh` (SHA-256 verified), `share/lumos.bash` loader, AUR `PKGBUILD`s (`lumos-bin` and `lumos-git`), Homebrew formula (`christian-deleon/tap/lumos`), and Nix flake (`flake.nix`).

[Unreleased]: https://github.com/christian-deleon/lumos/compare/v0.6.1...HEAD
[0.6.1]: https://github.com/christian-deleon/lumos/compare/v0.6.0...v0.6.1
[0.6.0]: https://github.com/christian-deleon/lumos/compare/v0.5.0...v0.6.0
[0.5.0]: https://github.com/christian-deleon/lumos/compare/v0.4.0...v0.5.0
[0.4.0]: https://github.com/christian-deleon/lumos/compare/v0.3.1...v0.4.0
[0.3.1]: https://github.com/christian-deleon/lumos/compare/v0.3.0...v0.3.1
[0.3.0]: https://github.com/christian-deleon/lumos/compare/v0.2.0...v0.3.0
[0.2.0]: https://github.com/christian-deleon/lumos/compare/v0.1.0...v0.2.0
[0.1.0]: https://github.com/christian-deleon/lumos/releases/tag/v0.1.0
