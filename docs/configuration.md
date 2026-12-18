# Configuration Reference

Lumos reads `~/.config/lumos/config.toml` (or `$XDG_CONFIG_HOME/lumos/config.toml`, overridden by `LUMOS_CONFIG`). Changes reload automatically on save, or immediately with `lumos reload`.

Lumos never modifies `config.toml` automatically at runtime. To inspect or update your file after upgrading:

```bash
lumos config default   # Print a full commented reference config.toml
lumos config diff      # List options missing from your config.toml with their active defaults
lumos config sync      # Insert missing options as commented lines (follows symlinks for dotfiles)
```

Environment variables always take precedence over `config.toml`.

## Full `config.toml`

All settings shown below are defaults unless commented out:

```toml
# Palette source: "auto" (follow Omarchy colors.toml when present, else ANSI), "omarchy", or "ansi"
theme = "auto"

[features]
highlight = true
suggest = true
predict_next = true
fuzzy_suggest = true
frecency = true
tab_picker = true          # also accepts legacy alias `fzf_tab`
subcommand_tree = true
auto_probe = false         # opt-in background `--help` probing while typing
history_search = true
history_picker = true
sudo_toggle = true
alias_remind = true
typo_fix = true
smart_enter = false        # opt-in: Enter adds a line while the command is unfinished

[keybindings]
accept_suggestion = ["Right", "End", "Ctrl+F"]
accept_word = ["Alt+Right", "Ctrl+Right", "Alt+F"]
fuzzy_next = "Alt+N"
fuzzy_prev = "Alt+P"
history_up = "Up"
history_down = "Down"
history_picker = "Ctrl+R"
subcommand_tree = "Shift+Tab"
toggle_sudo = "Alt+S"
expand_line = "Alt+E"
typo_fix = "Alt+X"
insert_newline = "Alt+Enter"     # Emacs mode only: in vi mode these bytes are `Esc Enter`
line_start = ["Home", "Ctrl+A"]
line_end = "Ctrl+E"
indent = "Tab"                   # indents in a line's leading spaces; otherwise completes
run_now = []                     # extra keys that run at once like Ctrl+J, e.g. "Alt+R"

[alias_expand]
enabled = true
preview = true
skip_self_wrapping = true
ignore = []                # e.g. ["ls", "la", "ll", "v", "nv", "vim"]

[dot_expand]
enabled = true

[abbreviations]
# Standalone mid-line tokens expanded on Enter or Alt+E (empty by default)
# L = "| less"
# J = "| jq"
# G = "| grep"

[history]
enabled = true
max_entries = 100000
scrub_secrets = true
drop_not_found = true
expand_historical = true
dedup_bash_histfile = false
prefer_session = true
ignore = []

[suggest]
failure_ranking = true     # demote frequently failing commands in suggestions and Ctrl+R;
                           # hide never-successful subcommand typos (`tofu appyl`) when the working spelling exists
gate_destructive = true
destructive_min_chars = 2
destructive_extra = []
destructive_ignore = []

[colors]
# Optional palette overrides. Each field accepts:
#   - raw SGR params: "1;36", "38;5;208"
#   - truecolor hex:  "#89b4fa"
#   - named styles:   "bold bright_cyan", "underline bright blue"
#   - disable style:  "none" (or "off", "plain", "default")
#
# Defaults:
# plain = "none"
# command = "32"
# builtin = "92"
# alias = "1;36"
# wrapper = "1;32"
# keyword = "1;35"
# subcommand = "94"
# invalid_subcommand = "4;33"
# invalid = "1;31"
# error = "1;91"
# flag = "36"
# variable = "95"
# string = "33"
# escape = "1;93"
# operator = "35"
# redirect = "93"
# number = "96"
# glob = "1;95"
# url = "4;94"
# comment = "38;5;242"
# matching_bracket = "1;93"
# ghost = "38;5;242"
# picker_accent = "1;36"
# picker_selection_bg = "48;5;236"
# picker_border = "38;5;239"
# picker_muted = "38;5;242"
# picker_preview = "none"
# picker_scope_dot = "32"
```

## Keybindings

Every shortcut under `[keybindings]` accepts a single key string (`"Alt+G"`), an array of key strings (`["Right", "End", "Ctrl+F"]`), or a disable value (`"none"`, `"off"`, `"disabled"`, `""`, `[]`, or `false`). `[keybindings]` is configured in `config.toml` only (no `LUMOS_KEY_*` environment variables) and reloads automatically when `config.toml` is saved or when you run `lumos reload`.

- **Modifiers & named keys:** Case-insensitive `Ctrl` (`Control`, `C-`), `Alt` (`Meta`, `Opt`, `M-`), and `Shift` (`S-`) combined with `+` or `-` (e.g. `"Ctrl+F"`, `"Alt+S"`, `"Alt+Shift+S"`, `"Ctrl+Alt+X"`, `"Ctrl+Shift+Right"`). Named keys include `Up`, `Down`, `Left`, `Right`, `Home`, `End`, `Tab`, `Shift+Tab` (`BackTab`), `Backspace`, `Delete`, `Insert`, `PageUp`, `PageDown`, `F1`–`F12`, and modified `Space` / `Enter` (`"Ctrl+Space"`, `"Alt+Space"`, `"Alt+Enter"`).
- **Multi-key chords & raw Readline escapes:** Space-separated strokes bind multi-key chords (e.g. `"Ctrl+X s"`, `"Ctrl+X Ctrl+R"`). Strings starting with `\` use GNU Readline escape syntax (`'\e[Z'`, `'\C-x\C-e'`, `'\M-g'`, `'\x1b[27;5;13~'`; prefer single-quoted TOML literal strings so backslashes do not need doubling).
- **`Tab` ghost acceptance:** `Enter` and `Tab` completion hooks remain active internally, and setting `accept_suggestion = "Tab"` (or `["Right", "Tab"]`) is supported—pressing `Tab` accepts ghost text when at end of line with an active suggestion and falls back to completion otherwise.
- **Clean restoration & diagnostics:** Disabling or remapping a key restores whatever Readline binding (`~/.inputrc` function, macro, or unbound state) existed before Lumos bound it, without clobbering manual `bind` commands run after `lumos init`. Bare printable characters, bare `Enter`, and bare Readline prefix keys (`Escape`, `Ctrl+X`) are rejected; invalid entries fall back safely to their default, explicit `[keybindings]` entries win over default bindings on collision, and warnings print on `lumos reload` and in `lumos doctor`.

## Opt-In Settings Disabled by Default

Three features default to `false` to follow a conservative security posture out of the box and can be enabled at any time in `~/.config/lumos/config.toml` or via environment variables:

- **`features.auto_probe` (default: `false`, env: `LUMOS_AUTO_PROBE`):** Disabled by default so Lumos never executes unfamiliar `$PATH` binaries with `--help` automatically while you type. Explicit `Shift+Tab` still discovers and caches a command's subcommand tree on demand. Enabling `auto_probe = true` pre-populates `~/.local/state/lumos/trees/*.tsv` in the background as soon as you type `<cmd> `, lighting up cold-start subcommand syntax highlighting, ghost suggestions, unseen-command fuzzy suggestions, and `Ctrl+R` catalog search before you press `Shift+Tab`. When enabled, background probing still restricts itself to root- or user-owned, non-world-writable compiled binaries (ELF/Mach-O) in absolute, non-world-writable `$PATH` directories, runs in an isolated `setsid` session with `/` as working directory and a 256 KiB output cap, and never runs as `root`.
  ```toml
  [features]
  auto_probe = true
  ```
- **`features.smart_enter` (default: `false`, env: `LUMOS_SMART_ENTER`):** Disabled by default so `Enter` always hands the command to Bash exactly as stock Readline does. When enabled, `Enter` inserts a new line instead whenever the command is unfinished—an unclosed quote, `$(`, `(`, `{`, `if`/`for`/`while`/`case` block, or here-document, or a trailing `|`, `&&`, `||`, or `\`—so every line stays editable in one buffer (with `↑`/`↓` moving between lines) rather than dropping to Bash's `PS2` continuation prompt. `Ctrl+J` always executes immediately, in case Lumos misjudges a command as unfinished; `[keybindings] run_now` adds more keys that do the same.
  ```toml
  [features]
  smart_enter = true
  ```
- **`history.dedup_bash_histfile` (default: `false`, env: `LUMOS_HISTORY_DEDUP_BASH_HISTFILE`):** Disabled by default so Lumos does not rewrite Bash's `~/.bash_history` file automatically on shell startup. Lumos's own SQLite `lumos.db` store maintains deduplicated command summaries alongside per-execution events, and `lumos dedup-history` remains available whenever you want to deduplicate `$HISTFILE` on demand.

## Environment Variables

Boolean overrides accept `1`/`true`/`on`/`yes` and `0`/`false`/`off`/`no`.

| Variable                              | Overrides                                                          |
| ------------------------------------- | ------------------------------------------------------------------ |
| `LUMOS_CONFIG`                        | Config file path                                                   |
| `LUMOS_STATE_DIR`                     | State directory (default: `~/.local/state/lumos`)                  |
| `LUMOS_THEME`                         | `theme` (`auto`, `omarchy`, or `ansi`)                             |
| `NO_COLOR`                            | Standard no-color flag (disables syntax/tip colors when non-empty) |
| `LUMOS_HIGHLIGHT`                     | `features.highlight`                                               |
| `LUMOS_GHOST`                         | `features.suggest`                                                 |
| `LUMOS_PREDICT_NEXT`                  | `features.predict_next`                                            |
| `LUMOS_FUZZY_SUGGEST`                 | `features.fuzzy_suggest`                                           |
| `LUMOS_FRECENCY`                      | `features.frecency`                                                |
| `LUMOS_TAB_PICKER`                    | `features.tab_picker` (`LUMOS_FZF_TAB` also supported)             |
| `LUMOS_SUBCOMMAND_TREE`               | `features.subcommand_tree`                                         |
| `LUMOS_AUTO_PROBE`                    | `features.auto_probe`                                              |
| `LUMOS_HISTORY_SEARCH`                | `features.history_search`                                          |
| `LUMOS_HISTORY_PICKER`                | `features.history_picker`                                          |
| `LUMOS_SUDO_TOGGLE`                   | `features.sudo_toggle`                                             |
| `LUMOS_ALIAS_TIP`                     | `features.alias_remind`                                            |
| `LUMOS_TYPO_FIX`                      | `features.typo_fix`                                                |
| `LUMOS_SMART_ENTER`                   | `features.smart_enter`                                             |
| `LUMOS_ALIAS_EXPAND`                  | `alias_expand.enabled`                                             |
| `LUMOS_ALIAS_PREVIEW`                 | `alias_expand.preview`                                             |
| `LUMOS_DOT_EXPAND`                    | `dot_expand.enabled`                                               |
| `LUMOS_HISTORY_STORE`                 | `history.enabled`                                                  |
| `LUMOS_HISTORY_SCRUB_SECRETS`         | `history.scrub_secrets`                                            |
| `LUMOS_HISTORY_DROP_NOT_FOUND`        | `history.drop_not_found`                                           |
| `LUMOS_HISTORY_EXPAND_HISTORICAL`     | `history.expand_historical`                                        |
| `LUMOS_HISTORY_DEDUP_BASH_HISTFILE`   | `history.dedup_bash_histfile`                                      |
| `LUMOS_HISTORY_PREFER_SESSION`        | `history.prefer_session`                                           |
| `LUMOS_SUGGEST_FAILURE_RANKING`       | `suggest.failure_ranking`                                          |
| `LUMOS_SUGGEST_GATE_DESTRUCTIVE`      | `suggest.gate_destructive`                                         |
| `LUMOS_SUGGEST_DESTRUCTIVE_MIN_CHARS` | `suggest.destructive_min_chars` (clamped to `0..=64`)              |
| `LUMOS_REQUIRE_ATTESTATION`           | Require `gh attestation verify` in `install.sh` when set to `1`    |
