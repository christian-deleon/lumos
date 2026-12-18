<div align="center">
  <img src="assets/logo.svg" alt="Lumos" width="320">
  <p><strong>Native autosuggestions, live syntax highlighting, and fuzzy pickers for Bash</strong></p>
</div>

Lumos is a native Bash 5+ line-editor plugin (`enable -f`) written in Rust—fast redraws, zero external dependencies, and zero terminal probing. Because it runs in-process alongside GNU Readline instead of replacing it, your existing `inputrc`, Emacs/Vi bindings, bracketed paste, prompt, and `complete` functions keep working unchanged.

## Features

- **Ghost & fuzzy autosuggestions** — scope-, frecency-, and exit-code-aware inline ghost text (preferring the current git repository, then current directory, then global history, while demoting repeatedly failing commands and gating destructive commands behind higher run-count and target-prefix confidence thresholds, configurable under `[suggest]`) across history, aliases, commands, dynamically discovered subcommands (`--help` tree cache + local `justfile`/`Makefile`), and paths, history-based next-command prediction on empty prompts, plus inline fuzzy replacement when no exact prefix matches.
- **Live syntax highlighting & Omarchy theme sync** — distinguishes commands, builtins, aliases, wrappers, keywords, subcommands, unrecognized subcommands, flags, variables, quotes, substitutions, redirects, globs, URLs, `LS_COLORS` paths, matching brackets, and syntax errors; automatically follows Omarchy's active dark/light `colors.toml` live across open terminals (with optional per-token overrides in `config.toml`).
- **Offline typo fix ("did you mean")** — detects mistyped commands and subcommands offline using `$PATH`, builtins, aliases, discovered subcommands, and frecency; shows a dim inline `→ <fix>` preview while typing and a muted `did you mean:` hint after failed commands, applied on demand with `Alt+X` without auto-executing.
- **Native inline fuzzy pickers** — pure-Rust, zero-subprocess pickers for `Ctrl+R` history & catalog search (with failure-aware search ranking, `Ctrl+D` scope cycling across global, session, directory, git repo, and host, structured filters `cwd:`/`exit:`/`after:`/`before:`/`duration:`, and fzf-style operators `^prefix`/`suffix$`/`'exact`/`!negate`), multi-candidate `Tab` completion, and `Shift+Tab` live-discovered `--help` subcommand trees.
- **Alias, dot-path & abbreviation expansion** — expands aliases (with a dim inline preview), `...` dot-paths, and custom mid-line abbreviations on `Enter` or in place with `Alt+E`, plus reminders when a shorter alias exists.
- **Multi-line editing** — pasted or recalled multi-line commands stay one editable buffer with highlighting and suggestions, laid out below the prompt so every line starts in the same column while the prompt row shows the keys that apply: `↑`/`↓` move between lines before falling back to history, `Home`/`Ctrl+A` and `End`/`Ctrl+E` stop at the current line first, `Alt+Enter` adds a line (Emacs mode), `Tab` indents in a line's leading spaces, history suggestions follow the line being typed, and opt-in smart `Enter` (`features.smart_enter`) keeps unfinished commands (open quotes, blocks, heredocs, trailing `|` or `\`) open for editing instead of dropping to Bash's `>` prompt.
- **Prefix history search & `sudo` toggle** — `↑`/`↓` filters history by the current prefix (preferring the current session before falling back to shared history); `Alt+S` toggles a leading `sudo ` without moving your cursor.
- **Structured SQLite history & frecency store** — persists per-execution metadata (`timestamp`, `duration_ms`, `exit_code`, `cwd`, `git_root`, `host`, `session_id`, `actor`/`agent`, `raw_cmd`, `expanded_cmd`) in a bundled WAL-mode SQLite database (`~/.local/state/lumos/lumos.db`, mode `0600`), syncs across open shells at prompt boundaries via `PRAGMA data_version`, auto-migrates legacy `history.tsv`/`stats.tsv`/`.bash_history`, scrubs literal secrets, drops exit-`127` typos, and respects `HISTCONTROL`/`HISTIGNORE`.

## Keybindings

| Key                          | Action                                                                                                                                  |
| ---------------------------- | --------------------------------------------------------------------------------------------------------------------------------------- |
| `→` / `End` / `Ctrl+F`       | Accept full ghost or fuzzy suggestion (at end of line); without one, `End` moves to the end of the current line                         |
| `Alt+→` / `Ctrl+→` / `Alt+F` | Accept next word of ghost suggestion                                                                                                    |
| `Alt+N` / `Alt+P`            | Cycle inline fuzzy suggestions                                                                                                          |
| `Ctrl+R`                     | Fuzzy history & catalog picker (`Ctrl+S` sort, `Ctrl+D` scope: global/session/dir/repo/host, `Ctrl+T` catalog, `Ctrl+X`/`Alt+D` delete) |
| `Tab`                        | Complete (opens inline fuzzy picker when multiple candidates match); in a multi-line command's leading spaces, indent the line          |
| `Shift+Tab`                  | Fuzzy subcommand-tree picker for the current command                                                                                    |
| `↑` / `↓`                    | Move between lines of a multi-line command; otherwise prefix-filtered history navigation (prefers current session, then shared history) |
| `Home` / `Ctrl+A`, `Ctrl+E`  | Move to the start / end of the current line, then of the whole multi-line command                                                       |
| `Alt+Enter`                  | Insert a new line without executing (Emacs mode; in vi mode `Esc Enter` keeps running the command)                                      |
| `Alt+S`                      | Toggle leading `sudo `                                                                                                                  |
| `Alt+E`                      | Expand aliases, dot-paths, and abbreviations in place                                                                                   |
| `Alt+X`                      | Apply suggested typo fix (on the current line, or insert the last failed command's fix on an empty prompt)                              |
| `Enter`                      | Expand and execute (with `features.smart_enter`, adds a new line while the command is unfinished; `Ctrl+J` always executes)             |

All shortcuts above (except `Enter`) can be remapped to custom keys, multi-key chords (such as `"Ctrl+X s"`), or `"none"` to keep stock Readline bindings under `[keybindings]` in `~/.config/lumos/config.toml` (auto-reloaded on save; see [docs/configuration.md](docs/configuration.md#keybindings)).

### `Ctrl+R` query filters & operators

Combine structured execution filters and `fzf`-style match operators in the `Ctrl+R` query bar (e.g., `cwd:~/src exit:0 after:2026-01-01 duration:>5s ^cargo !clippy`):

- **Structured filters** (matched against recorded runs in `lumos.db`): `cwd:<path>` (paths starting with `/`, `~`, or `.` match the directory and its subdirectories; bare fragments match as a case-insensitive path substring; quote or `\ `-escape spaces), `exit:<code|!code|op>`, `after:<YYYY-MM-DD|YYYY-MM-DDTHH:MM[:SS][Z]|2h|7d>`, `before:<...>`, and `duration:<[>|>=|<|<=]5s|250ms|1.5m>`.
- **Match operators** (smart-case: case-insensitive when lowercase, case-sensitive when uppercase): `^prefix`, `suffix$`, `^exact$`, `'exact` (contiguous substring), and `!negate` (`!'term`, `!^prefix`, `!suffix$`, `!^exact$`).

## Installation

### Quick install (Omarchy, Linux & macOS — SHA-256 verified)

```bash
curl -fsSL https://raw.githubusercontent.com/christian-deleon/lumos/main/install.sh | bash
```

Then source the loader at the end of `~/.bashrc`:

```bash
[[ -f "$HOME/.local/share/lumos/lumos.bash" ]] && source "$HOME/.local/share/lumos/lumos.bash"
```

> **Omarchy:** Place that line at the bottom of `~/.bashrc` (after `source "$OMARCHY_PATH/default/bash/rc"`). Lumos preserves Omarchy's Starship prompt, `zoxide`, `mise`, lazy `bash-completion`, and `fzf` `Ctrl+T`/`Alt+C` widgets, discovers `omarchy` and other CLI subcommand trees from `--help` on `Shift+Tab` (or automatically in the background when `features.auto_probe = true`), and follows `omarchy theme set` (dark and light themes) live in already-open terminals.
>
> **macOS:** Apple's `/bin/bash` is Bash 3.2. Install Bash 5+ via `brew install bash` and use `/opt/homebrew/bin/bash`.

Or download a platform tarball (`linux_x86_64`, `linux_aarch64`, `darwin_x86_64`, `darwin_aarch64`) directly from [GitHub Releases](https://github.com/christian-deleon/lumos/releases/latest):

```bash
mkdir -p ~/.local/lib/lumos ~/.local/share/lumos
curl -fsSL https://github.com/christian-deleon/lumos/releases/download/v0.6.1/lumos-0.6.1-linux_x86_64.tar.gz \
  | tar -xz --no-same-owner --no-same-permissions -C ~/.local/lib/lumos lumos.so
```

### Homebrew (macOS & Linux)

```bash
brew install christian-deleon/tap/lumos
```

Then add this line to the end of `~/.bashrc`:

```bash
[[ -f "$(brew --prefix)/share/lumos/lumos.bash" ]] && source "$(brew --prefix)/share/lumos/lumos.bash"
```

### Arch Linux & Omarchy (`PKGBUILD`)

Ready-to-build `PKGBUILD` manifests live under [`packaging/aur/`](packaging/aur/) (`lumos-bin` and `lumos-git` — AUR publication is pending Arch reopening new AUR account registration):

```bash
git clone https://github.com/christian-deleon/lumos.git
cd lumos/packaging/aur/lumos-bin && makepkg -si
# Then add to the end of ~/.bashrc:
# [[ -f /usr/share/lumos/lumos.bash ]] && source /usr/share/lumos/lumos.bash
```

### Nix (Flakes)

```bash
nix profile install github:christian-deleon/lumos
# Then add to the end of ~/.bashrc:
# [[ -f "$HOME/.nix-profile/share/lumos/lumos.bash" ]] && source "$HOME/.nix-profile/share/lumos/lumos.bash"
```

### From source

```bash
just install-local
```

## Commands & Configuration

```bash
lumos init                    # Attach Readline hooks and keybindings (idempotent)
lumos reload                  # Reload config.toml, keybindings, and active theme immediately
lumos status                  # Print version, config path, and active feature state
lumos doctor                  # Print Bash/Readline/TERM/theme/hook diagnostics
lumos config <default|diff|sync>  # Inspect defaults, see unset options, or sync commented keys
lumos import-history [PATH]   # Import & expand entries from HISTFILE (or PATH)
lumos dedup-history [PATH]    # Deduplicate HISTFILE (defaults to $HISTFILE or ~/.bash_history)
```

Lumos reads `~/.config/lumos/config.toml` (auto-reloaded on save) and honors `LUMOS_*` environment overrides and `NO_COLOR`. See [docs/configuration.md](docs/configuration.md) for the full schema, Omarchy theme & color palette options, and environment variable reference.

> **Background `--help` probing is opt-in (`features.auto_probe = false`):** By default, Lumos never executes external `$PATH` binaries while you type—pressing `Shift+Tab` discovers and caches a CLI's subcommand tree on demand. If you want automatic background discovery as you type (for cold-start subcommand highlighting, ghost suggestions, and `Ctrl+R` catalog search before pressing `Shift+Tab`), opt in via `~/.config/lumos/config.toml` (`[features]` → `auto_probe = true`) or `export LUMOS_AUTO_PROBE=1`. See [docs/configuration.md](docs/configuration.md#opt-in-settings-disabled-by-default) for details.

## Contributing & Security

See [CONTRIBUTING.md](CONTRIBUTING.md) for development setup and contribution guidelines, and [SECURITY.md](SECURITY.md) for security reporting and history-scrubbing boundaries.

## License

MIT — see [LICENSE](LICENSE).

Lumos's source code is licensed under the MIT License, which is compatible with GNU Bash and GNU Readline (`GPL-3.0-or-later`). When loaded in-process via `enable -f`, Lumos operates compatibly with GNU Bash's license terms.
