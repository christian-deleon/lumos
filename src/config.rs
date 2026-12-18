//! TOML configuration file loader with environment-variable overrides.

pub mod schema;

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde::Deserialize;

pub use crate::keybindings::KeybindingsConfig;

/// Palette source selection (`theme = "auto" | "omarchy" | "ansi"`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ThemeMode {
    /// Follow Omarchy's active `colors.toml` when present; otherwise use ANSI defaults.
    #[default]
    Auto,
    /// Explicitly follow Omarchy's active `colors.toml`.
    Omarchy,
    /// Use terminal ANSI defaults only (ignore Omarchy `colors.toml`).
    Ansi,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Default)]
#[serde(default)]
pub struct LumosConfig {
    pub theme: ThemeMode,
    pub features: FeaturesConfig,
    pub alias_expand: AliasExpandConfig,
    pub dot_expand: DotExpandConfig,
    pub abbreviations: HashMap<String, String>,
    pub colors: ColorsConfig,
    pub history: HistoryConfig,
    pub suggest: SuggestConfig,
    pub keybindings: KeybindingsConfig,
}

/// Configuration for failure-aware suggestion ranking and destructive command gating.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct SuggestConfig {
    pub failure_ranking: bool,
    pub gate_destructive: bool,
    pub destructive_min_chars: usize,
    pub destructive_extra: Vec<String>,
    pub destructive_ignore: Vec<String>,
}

impl Default for SuggestConfig {
    fn default() -> Self {
        Self {
            failure_ranking: true,
            gate_destructive: true,
            destructive_min_chars: 2,
            destructive_extra: Vec::new(),
            destructive_ignore: Vec::new(),
        }
    }
}

impl LumosConfig {
    /// Layer a base theme palette (e.g. from Omarchy's `colors.toml`) underneath any explicit
    /// `[colors]` overrides the user configured in `config.toml`.
    pub fn apply_base_palette(&mut self, base: &ColorsConfig) {
        self.colors.apply_base_palette(base);
    }
}

/// Configuration for Lumos's structured history store and automatic hygiene rules.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct HistoryConfig {
    pub enabled: bool,
    pub max_entries: usize,
    pub scrub_secrets: bool,
    pub drop_not_found: bool,
    pub expand_historical: bool,
    pub dedup_bash_histfile: bool,
    pub prefer_session: bool,
    pub ignore: Vec<String>,
}

impl Default for HistoryConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            max_entries: 100_000,
            scrub_secrets: true,
            drop_not_found: true,
            expand_historical: true,
            dedup_bash_histfile: false,
            prefer_session: true,
            ignore: Vec::new(),
        }
    }
}

/// Customizable ANSI SGR color palette for syntax highlighting and ghost text.
///
/// Each field accepts raw SGR parameters (`"1;36"`, `"38;5;208"`), `#RRGGBB` truecolor hex,
/// human-readable names (`"bold bright_cyan"`, `"underline bright blue"`), or `"none"` to disable
/// styling for that token class. Invalid or escape-containing strings fall back to defaults.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(from = "RawColorsConfig")]
pub struct ColorsConfig {
    pub plain: Option<String>,
    pub command: Option<String>,
    pub builtin: Option<String>,
    pub alias: Option<String>,
    pub wrapper: Option<String>,
    pub keyword: Option<String>,
    pub subcommand: Option<String>,
    pub invalid_subcommand: Option<String>,
    pub invalid: Option<String>,
    pub error: Option<String>,
    pub flag: Option<String>,
    pub variable: Option<String>,
    pub string: Option<String>,
    pub escape: Option<String>,
    pub operator: Option<String>,
    pub redirect: Option<String>,
    pub number: Option<String>,
    pub glob: Option<String>,
    pub url: Option<String>,
    pub comment: Option<String>,
    pub matching_bracket: Option<String>,
    pub ghost: Option<String>,
    pub picker_accent: Option<String>,
    pub picker_selection_bg: Option<String>,
    pub picker_border: Option<String>,
    pub picker_muted: Option<String>,
    pub picker_preview: Option<String>,
    pub picker_scope_dot: Option<String>,
    /// Bitmask of fields explicitly configured by the user in `config.toml`.
    pub(crate) explicit_mask: u64,
}

impl Default for ColorsConfig {
    fn default() -> Self {
        Self {
            plain: None,
            command: Some("32".to_string()),
            builtin: Some("92".to_string()),
            alias: Some("1;36".to_string()),
            wrapper: Some("1;32".to_string()),
            keyword: Some("1;35".to_string()),
            subcommand: Some("94".to_string()),
            invalid_subcommand: Some("4;33".to_string()),
            invalid: Some("1;31".to_string()),
            error: Some("1;91".to_string()),
            flag: Some("36".to_string()),
            variable: Some("95".to_string()),
            string: Some("33".to_string()),
            escape: Some("1;93".to_string()),
            operator: Some("35".to_string()),
            redirect: Some("93".to_string()),
            number: Some("96".to_string()),
            glob: Some("1;95".to_string()),
            url: Some("4;94".to_string()),
            comment: Some("38;5;242".to_string()),
            matching_bracket: Some("1;93".to_string()),
            ghost: Some("38;5;242".to_string()),
            picker_accent: Some("1;36".to_string()),
            picker_selection_bg: Some("48;5;236".to_string()),
            picker_border: Some("38;5;239".to_string()),
            picker_muted: Some("38;5;242".to_string()),
            picker_preview: None,
            picker_scope_dot: Some("32".to_string()),
            explicit_mask: 0,
        }
    }
}

impl ColorsConfig {
    /// Apply `base` palette values for every color slot the user did not explicitly override.
    pub fn apply_base_palette(&mut self, base: &Self) {
        let mask = self.explicit_mask;
        let set_if_unset = |bit: u32, dst: &mut Option<String>, src: &Option<String>| {
            if (mask & (1u64 << bit)) == 0 {
                dst.clone_from(src);
            }
        };
        set_if_unset(0, &mut self.plain, &base.plain);
        set_if_unset(1, &mut self.command, &base.command);
        set_if_unset(2, &mut self.builtin, &base.builtin);
        set_if_unset(3, &mut self.alias, &base.alias);
        set_if_unset(4, &mut self.wrapper, &base.wrapper);
        set_if_unset(5, &mut self.keyword, &base.keyword);
        set_if_unset(6, &mut self.subcommand, &base.subcommand);
        set_if_unset(7, &mut self.invalid, &base.invalid);
        set_if_unset(8, &mut self.error, &base.error);
        set_if_unset(9, &mut self.flag, &base.flag);
        set_if_unset(10, &mut self.variable, &base.variable);
        set_if_unset(11, &mut self.string, &base.string);
        set_if_unset(12, &mut self.escape, &base.escape);
        set_if_unset(13, &mut self.operator, &base.operator);
        set_if_unset(14, &mut self.redirect, &base.redirect);
        set_if_unset(15, &mut self.number, &base.number);
        set_if_unset(16, &mut self.glob, &base.glob);
        set_if_unset(17, &mut self.url, &base.url);
        set_if_unset(18, &mut self.comment, &base.comment);
        set_if_unset(19, &mut self.matching_bracket, &base.matching_bracket);
        set_if_unset(20, &mut self.ghost, &base.ghost);
        set_if_unset(21, &mut self.picker_accent, &base.picker_accent);
        set_if_unset(22, &mut self.picker_selection_bg, &base.picker_selection_bg);
        set_if_unset(23, &mut self.picker_border, &base.picker_border);
        set_if_unset(24, &mut self.picker_muted, &base.picker_muted);
        set_if_unset(25, &mut self.picker_preview, &base.picker_preview);
        set_if_unset(26, &mut self.picker_scope_dot, &base.picker_scope_dot);
        set_if_unset(27, &mut self.invalid_subcommand, &base.invalid_subcommand);
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct RawColorsConfig {
    plain: Option<String>,
    command: Option<String>,
    builtin: Option<String>,
    alias: Option<String>,
    wrapper: Option<String>,
    keyword: Option<String>,
    subcommand: Option<String>,
    invalid_subcommand: Option<String>,
    invalid: Option<String>,
    error: Option<String>,
    flag: Option<String>,
    variable: Option<String>,
    string: Option<String>,
    escape: Option<String>,
    operator: Option<String>,
    redirect: Option<String>,
    number: Option<String>,
    glob: Option<String>,
    url: Option<String>,
    comment: Option<String>,
    matching_bracket: Option<String>,
    ghost: Option<String>,
    picker_accent: Option<String>,
    picker_selection_bg: Option<String>,
    picker_border: Option<String>,
    picker_muted: Option<String>,
    picker_preview: Option<String>,
    picker_scope_dot: Option<String>,
}

impl From<RawColorsConfig> for ColorsConfig {
    fn from(raw: RawColorsConfig) -> Self {
        let mut out = Self::default();
        let mut mask = 0u64;
        let mut apply = |bit: u32, slot: &mut Option<String>, val: Option<String>| {
            if let Some(s) = val
                && let Some(parsed) = parse_color_spec(&s)
            {
                *slot = parsed;
                mask |= 1u64 << bit;
            }
        };
        apply(0, &mut out.plain, raw.plain);
        apply(1, &mut out.command, raw.command);
        apply(2, &mut out.builtin, raw.builtin);
        apply(3, &mut out.alias, raw.alias);
        apply(4, &mut out.wrapper, raw.wrapper);
        apply(5, &mut out.keyword, raw.keyword);
        apply(6, &mut out.subcommand, raw.subcommand);
        apply(7, &mut out.invalid, raw.invalid);
        apply(8, &mut out.error, raw.error);
        apply(9, &mut out.flag, raw.flag);
        apply(10, &mut out.variable, raw.variable);
        apply(11, &mut out.string, raw.string);
        apply(12, &mut out.escape, raw.escape);
        apply(13, &mut out.operator, raw.operator);
        apply(14, &mut out.redirect, raw.redirect);
        apply(15, &mut out.number, raw.number);
        apply(16, &mut out.glob, raw.glob);
        apply(17, &mut out.url, raw.url);
        apply(18, &mut out.comment, raw.comment);
        apply(19, &mut out.matching_bracket, raw.matching_bracket);
        apply(20, &mut out.ghost, raw.ghost);
        apply(21, &mut out.picker_accent, raw.picker_accent);
        apply(22, &mut out.picker_selection_bg, raw.picker_selection_bg);
        apply(23, &mut out.picker_border, raw.picker_border);
        apply(24, &mut out.picker_muted, raw.picker_muted);
        apply(25, &mut out.picker_preview, raw.picker_preview);
        apply(26, &mut out.picker_scope_dot, raw.picker_scope_dot);
        apply(27, &mut out.invalid_subcommand, raw.invalid_subcommand);
        out.explicit_mask = mask;
        out
    }
}

/// Parse a user color specification into sanitized SGR parameters (`0-9` and `;` only).
/// Returns `None` for invalid/unsafe inputs, `Some(None)` for explicit `"none"`, and
/// `Some(Some(sgr))` for valid color specs.
pub fn parse_color_spec(raw: &str) -> Option<Option<String>> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Some(None);
    }
    let lower = trimmed.to_ascii_lowercase();
    if matches!(lower.as_str(), "none" | "off" | "plain" | "default") {
        return Some(None);
    }
    if let Some(hex) = lower.strip_prefix('#') {
        if hex.len() != 6 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
        let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
        let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
        return Some(Some(format!("38;2;{r};{g};{b}")));
    }
    if trimmed.bytes().all(|b| b.is_ascii_digit() || b == b';') {
        let parts: Vec<&str> = trimmed.split(';').filter(|p| !p.is_empty()).collect();
        if parts.is_empty() {
            return None;
        }
        return Some(Some(parts.join(";")));
    }

    let words: Vec<&str> = lower.split_whitespace().collect();
    let mut codes: Vec<&'static str> = Vec::with_capacity(words.len());
    let mut saw_fg = false;
    let mut pending_bright = false;

    for word in words {
        if pending_bright {
            pending_bright = false;
            if saw_fg {
                return None;
            }
            let code = base_color_code(word, true)?;
            codes.push(code);
            saw_fg = true;
            continue;
        }
        match word {
            "bold" => codes.push("1"),
            "dim" => codes.push("2"),
            "italic" => codes.push("3"),
            "underline" => codes.push("4"),
            "bright" => pending_bright = true,
            other => {
                if saw_fg {
                    return None;
                }
                let normalized = other.replace('-', "_");
                let (name, bright) = match normalized.strip_prefix("bright_") {
                    Some(rest) => (rest, true),
                    None => (normalized.as_str(), false),
                };
                let code = base_color_code(name, bright)?;
                codes.push(code);
                saw_fg = true;
            }
        }
    }

    if pending_bright || codes.is_empty() {
        return None;
    }
    Some(Some(codes.join(";")))
}

fn base_color_code(name: &str, bright: bool) -> Option<&'static str> {
    match (name, bright) {
        ("black", false) => Some("30"),
        ("red", false) => Some("31"),
        ("green", false) => Some("32"),
        ("yellow", false) => Some("33"),
        ("blue", false) => Some("34"),
        ("magenta" | "purple", false) => Some("35"),
        ("cyan", false) => Some("36"),
        ("white", false) => Some("37"),
        ("gray" | "grey", _) | ("black", true) => Some("90"),
        ("red", true) => Some("91"),
        ("green", true) => Some("92"),
        ("yellow", true) => Some("93"),
        ("blue", true) => Some("94"),
        ("magenta" | "purple", true) => Some("95"),
        ("cyan", true) => Some("96"),
        ("white", true) => Some("97"),
        _ => None,
    }
}

#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct FeaturesConfig {
    pub highlight: bool,
    pub suggest: bool,
    pub predict_next: bool,
    pub fuzzy_suggest: bool,
    pub frecency: bool,
    #[serde(alias = "fzf_tab")]
    pub tab_picker: bool,
    pub subcommand_tree: bool,
    pub auto_probe: bool,
    pub history_search: bool,
    pub history_picker: bool,
    pub sudo_toggle: bool,
    pub alias_remind: bool,
    pub typo_fix: bool,
    pub smart_enter: bool,
}

impl Default for FeaturesConfig {
    fn default() -> Self {
        Self {
            highlight: true,
            suggest: true,
            predict_next: true,
            fuzzy_suggest: true,
            frecency: true,
            tab_picker: true,
            subcommand_tree: true,
            auto_probe: false,
            history_search: true,
            history_picker: true,
            sudo_toggle: true,
            alias_remind: true,
            typo_fix: true,
            smart_enter: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct AliasExpandConfig {
    pub enabled: bool,
    pub preview: bool,
    pub skip_self_wrapping: bool,
    pub ignore: Vec<String>,
}

impl Default for AliasExpandConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            preview: true,
            skip_self_wrapping: true,
            ignore: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct DotExpandConfig {
    pub enabled: bool,
}

impl Default for DotExpandConfig {
    fn default() -> Self {
        Self { enabled: true }
    }
}

/// Resolve the default config file path (`LUMOS_CONFIG`, `XDG_CONFIG_HOME`, or `HOME`).
pub fn default_config_path(
    lumos_config: Option<&str>,
    xdg_config_home: Option<&str>,
    home: Option<&str>,
) -> Option<PathBuf> {
    if let Some(p) = lumos_config.filter(|s| !s.is_empty()) {
        return Some(PathBuf::from(p));
    }
    if let Some(xdg) = xdg_config_home.filter(|s| !s.is_empty()) {
        return Some(PathBuf::from(xdg).join("lumos").join("config.toml"));
    }
    home.filter(|s| !s.is_empty()).map(|h| {
        PathBuf::from(h)
            .join(".config")
            .join("lumos")
            .join("config.toml")
    })
}

/// Parse a TOML config string, falling back to defaults on invalid syntax.
pub fn parse_config(raw: &str) -> LumosConfig {
    toml::from_str(raw).unwrap_or_default()
}

const MAX_CONFIG_FILE_BYTES: u64 = 1024 * 1024;

/// Read a UTF-8 regular file up to `max_bytes` without blocking on FIFOs or device nodes.
pub(crate) fn read_bounded_regular_file(path: &Path, max_bytes: u64) -> Option<String> {
    use std::io::Read;
    #[cfg(unix)]
    use std::os::unix::fs::OpenOptionsExt;

    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    opts.custom_flags(libc::O_NONBLOCK);

    let file = opts.open(path).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() > max_bytes {
        return None;
    }
    let mut buf = Vec::new();
    let read = file
        .take(max_bytes.saturating_add(1))
        .read_to_end(&mut buf)
        .ok()?;
    if (read as u64) > max_bytes {
        return None;
    }
    String::from_utf8(buf).ok()
}

/// Load config from `path` if present and valid; otherwise return defaults.
pub fn load_config_file(path: Option<&Path>) -> LumosConfig {
    let Some(path) = path else {
        return LumosConfig::default();
    };
    let Some(raw) = read_bounded_regular_file(path, MAX_CONFIG_FILE_BYTES) else {
        return LumosConfig::default();
    };
    parse_config(&raw)
}

fn parse_env_bool(val: &str) -> Option<bool> {
    match val {
        "0" | "false" | "off" | "no" => Some(false),
        "1" | "true" | "on" | "yes" => Some(true),
        _ => None,
    }
}

/// Resolve Omarchy's active theme `colors.toml` path if present on disk.
pub fn default_omarchy_theme_path(
    xdg_state_home: Option<&str>,
    home: Option<&str>,
) -> Option<PathBuf> {
    if let Some(xdg) = xdg_state_home.filter(|s| !s.is_empty()) {
        let candidate = PathBuf::from(xdg)
            .join("omarchy")
            .join("current")
            .join("theme")
            .join("colors.toml");
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    if let Some(h) = home.filter(|s| !s.is_empty()) {
        let state_candidate = PathBuf::from(h)
            .join(".local")
            .join("state")
            .join("omarchy")
            .join("current")
            .join("theme")
            .join("colors.toml");
        if state_candidate.is_file() {
            return Some(state_candidate);
        }
        let legacy_candidate = PathBuf::from(h)
            .join(".config")
            .join("omarchy")
            .join("current")
            .join("theme")
            .join("colors.toml");
        if legacy_candidate.is_file() {
            return Some(legacy_candidate);
        }
    }
    None
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct OmarchyColorsToml {
    mode: Option<String>,
    accent: Option<String>,
    selection: Option<String>,
    muted: Option<String>,
    foreground: Option<String>,
    dark_foreground: Option<String>,
    red: Option<String>,
    yellow: Option<String>,
    orange: Option<String>,
    green: Option<String>,
    cyan: Option<String>,
    blue: Option<String>,
    magenta: Option<String>,
    bright_red: Option<String>,
    bright_yellow: Option<String>,
    bright_green: Option<String>,
    bright_cyan: Option<String>,
    bright_blue: Option<String>,
    bright_magenta: Option<String>,
}

fn parse_hex_rgb(raw: &str) -> Option<(u8, u8, u8)> {
    let hex = raw.trim().strip_prefix('#')?;
    if hex.len() != 6 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
    let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
    let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
    Some((r, g, b))
}

fn fg_rgb(raw: Option<&str>) -> Option<String> {
    let (r, g, b) = parse_hex_rgb(raw?)?;
    Some(format!("38;2;{r};{g};{b}"))
}

fn fg_styled(prefix: &str, raw: Option<&str>) -> Option<String> {
    let (r, g, b) = parse_hex_rgb(raw?)?;
    Some(format!("{prefix};38;2;{r};{g};{b}"))
}

fn bg_rgb(raw: Option<&str>) -> Option<String> {
    let (r, g, b) = parse_hex_rgb(raw?)?;
    Some(format!("48;2;{r};{g};{b}"))
}

/// Parse an Omarchy `colors.toml` theme file into a Lumos [`ColorsConfig`] palette.
pub fn parse_omarchy_colors_toml(raw: &str) -> Option<ColorsConfig> {
    parse_omarchy_colors_with_mode(raw).map(|(c, _)| c)
}

/// Parse an Omarchy `colors.toml` theme file into `(ColorsConfig, optional_mode_string)`.
pub fn parse_omarchy_colors_with_mode(raw: &str) -> Option<(ColorsConfig, Option<String>)> {
    let parsed: OmarchyColorsToml = toml::from_str(raw).ok()?;
    let mut colors = ColorsConfig::default();
    let mut applied_any = false;

    let mut set = |dst: &mut Option<String>, val: Option<String>| {
        if let Some(v) = val {
            *dst = Some(v);
            applied_any = true;
        }
    };

    let green = parsed.green.as_deref();
    let bright_green = parsed.bright_green.as_deref().or(green);
    let red = parsed.red.as_deref();
    let bright_red = parsed.bright_red.as_deref().or(red);
    let yellow = parsed.yellow.as_deref();
    let orange = parsed
        .orange
        .as_deref()
        .or(parsed.bright_yellow.as_deref())
        .or(yellow);
    let cyan = parsed.cyan.as_deref();
    let bright_cyan = parsed.bright_cyan.as_deref().or(cyan);
    let blue = parsed.blue.as_deref();
    let bright_blue = parsed.bright_blue.as_deref().or(blue);
    let magenta = parsed.magenta.as_deref();
    let bright_magenta = parsed.bright_magenta.as_deref().or(magenta);
    let accent = parsed.accent.as_deref().or(bright_cyan).or(blue);
    let muted_fg = parsed
        .dark_foreground
        .as_deref()
        .or(parsed.muted.as_deref());

    set(&mut colors.command, fg_rgb(green));
    set(&mut colors.builtin, fg_rgb(bright_green));
    set(&mut colors.alias, fg_styled("1", bright_cyan.or(accent)));
    set(&mut colors.wrapper, fg_styled("1", green));
    set(&mut colors.keyword, fg_styled("1", magenta));
    set(&mut colors.subcommand, fg_rgb(blue));
    set(&mut colors.invalid_subcommand, fg_styled("4", orange));
    set(&mut colors.invalid, fg_styled("1", red));
    set(&mut colors.error, fg_styled("1", bright_red));
    set(&mut colors.flag, fg_rgb(cyan));
    set(&mut colors.variable, fg_rgb(bright_magenta));
    set(&mut colors.string, fg_rgb(yellow));
    set(&mut colors.escape, fg_styled("1", orange));
    set(&mut colors.operator, fg_rgb(magenta));
    set(&mut colors.redirect, fg_rgb(orange));
    set(&mut colors.number, fg_rgb(bright_cyan));
    set(&mut colors.glob, fg_styled("1", bright_magenta));
    set(&mut colors.url, fg_styled("4", bright_blue));
    set(&mut colors.comment, fg_rgb(muted_fg));
    set(
        &mut colors.matching_bracket,
        fg_styled("1", orange.or(accent)),
    );
    set(&mut colors.ghost, fg_rgb(muted_fg));

    set(&mut colors.picker_accent, fg_styled("1", accent));
    set(
        &mut colors.picker_selection_bg,
        bg_rgb(parsed.selection.as_deref()),
    );
    set(
        &mut colors.picker_border,
        fg_rgb(parsed.muted.as_deref().or(muted_fg)),
    );
    set(&mut colors.picker_muted, fg_rgb(muted_fg));
    set(
        &mut colors.picker_preview,
        fg_rgb(parsed.foreground.as_deref()),
    );
    set(&mut colors.picker_scope_dot, fg_rgb(green));

    applied_any.then_some((colors, parsed.mode))
}

/// Apply `LUMOS_*` environment variable overrides onto `cfg` using the given lookup closure.
pub fn apply_env_overrides<F>(cfg: &mut LumosConfig, get: F)
where
    F: Fn(&str) -> Option<String>,
{
    if let Some(raw_theme) = get("LUMOS_THEME") {
        match raw_theme.trim().to_ascii_lowercase().as_str() {
            "auto" => cfg.theme = ThemeMode::Auto,
            "omarchy" => cfg.theme = ThemeMode::Omarchy,
            "ansi" | "default" | "none" => cfg.theme = ThemeMode::Ansi,
            _ => {}
        }
    }
    let apply = |name: &str, target: &mut bool| {
        if let Some(raw) = get(name)
            && let Some(b) = parse_env_bool(raw.trim())
        {
            *target = b;
        }
    };

    apply("LUMOS_HIGHLIGHT", &mut cfg.features.highlight);
    apply("LUMOS_GHOST", &mut cfg.features.suggest);
    apply("LUMOS_PREDICT_NEXT", &mut cfg.features.predict_next);
    apply("LUMOS_FUZZY_SUGGEST", &mut cfg.features.fuzzy_suggest);
    apply("LUMOS_FRECENCY", &mut cfg.features.frecency);
    apply("LUMOS_FZF_TAB", &mut cfg.features.tab_picker);
    apply("LUMOS_TAB_PICKER", &mut cfg.features.tab_picker);
    apply("LUMOS_SUBCOMMAND_TREE", &mut cfg.features.subcommand_tree);
    apply("LUMOS_AUTO_PROBE", &mut cfg.features.auto_probe);
    apply("LUMOS_HISTORY_SEARCH", &mut cfg.features.history_search);
    apply("LUMOS_HISTORY_PICKER", &mut cfg.features.history_picker);
    apply("LUMOS_SUDO_TOGGLE", &mut cfg.features.sudo_toggle);
    apply("LUMOS_ALIAS_TIP", &mut cfg.features.alias_remind);
    apply("LUMOS_TYPO_FIX", &mut cfg.features.typo_fix);
    apply("LUMOS_SMART_ENTER", &mut cfg.features.smart_enter);
    apply("LUMOS_ALIAS_EXPAND", &mut cfg.alias_expand.enabled);
    apply("LUMOS_ALIAS_PREVIEW", &mut cfg.alias_expand.preview);
    apply("LUMOS_DOT_EXPAND", &mut cfg.dot_expand.enabled);
    apply("LUMOS_HISTORY_STORE", &mut cfg.history.enabled);
    apply(
        "LUMOS_HISTORY_SCRUB_SECRETS",
        &mut cfg.history.scrub_secrets,
    );
    apply(
        "LUMOS_HISTORY_DROP_NOT_FOUND",
        &mut cfg.history.drop_not_found,
    );
    apply(
        "LUMOS_HISTORY_EXPAND_HISTORICAL",
        &mut cfg.history.expand_historical,
    );
    apply(
        "LUMOS_HISTORY_DEDUP_BASH_HISTFILE",
        &mut cfg.history.dedup_bash_histfile,
    );
    apply(
        "LUMOS_HISTORY_PREFER_SESSION",
        &mut cfg.history.prefer_session,
    );
    apply(
        "LUMOS_SUGGEST_FAILURE_RANKING",
        &mut cfg.suggest.failure_ranking,
    );
    apply(
        "LUMOS_SUGGEST_GATE_DESTRUCTIVE",
        &mut cfg.suggest.gate_destructive,
    );
    if let Some(raw) = get("LUMOS_SUGGEST_DESTRUCTIVE_MIN_CHARS")
        && let Ok(n) = raw.trim().parse::<usize>()
    {
        cfg.suggest.destructive_min_chars = n.min(64);
    }
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn default_config_path_follows_precedence() {
        assert_eq!(
            default_config_path(Some("/tmp/custom.toml"), Some("/xdg"), Some("/home/u")),
            Some(PathBuf::from("/tmp/custom.toml"))
        );
        assert_eq!(
            default_config_path(Some(""), Some("/xdg"), Some("/home/u")),
            Some(PathBuf::from("/xdg/lumos/config.toml"))
        );
        assert_eq!(
            default_config_path(None, None, Some("/home/u")),
            Some(PathBuf::from("/home/u/.config/lumos/config.toml"))
        );
        assert_eq!(default_config_path(None, None, None), None);
    }

    #[test]
    fn parse_config_loads_partial_toml_and_preserves_unspecified_defaults() {
        let raw = r#"
[features]
alias_remind = false

[alias_expand]
enabled = true
preview = false
ignore = ["ls", "la", "assume"]

[dot_expand]
enabled = false

[abbreviations]
L = "| less"
J = "| jq"
"#;
        let cfg = parse_config(raw);
        assert!(cfg.features.highlight);
        assert!(cfg.features.suggest);
        assert!(!cfg.features.alias_remind);
        assert!(cfg.alias_expand.enabled);
        assert!(!cfg.alias_expand.preview);
        assert!(cfg.alias_expand.skip_self_wrapping);
        assert_eq!(cfg.alias_expand.ignore, vec!["ls", "la", "assume"]);
        assert!(!cfg.dot_expand.enabled);
        assert_eq!(
            cfg.abbreviations.get("L").map(String::as_str),
            Some("| less")
        );
        assert_eq!(cfg.abbreviations.get("J").map(String::as_str), Some("| jq"));
    }

    #[test]
    fn parse_config_falls_back_to_defaults_on_malformed_toml() {
        let cfg = parse_config("[features\nnot valid toml ====");
        assert_eq!(cfg, LumosConfig::default());
    }

    #[test]
    fn env_overrides_take_precedence_over_file_values() {
        let mut cfg = parse_config(
            r"
[features]
highlight = true
suggest = true

[alias_expand]
enabled = false
preview = true

[dot_expand]
enabled = true
",
        );
        let env: HashMap<&str, &str> = HashMap::from([
            ("LUMOS_HIGHLIGHT", "0"),
            ("LUMOS_GHOST", "off"),
            ("LUMOS_ALIAS_EXPAND", "true"),
            ("LUMOS_ALIAS_PREVIEW", "false"),
            ("LUMOS_DOT_EXPAND", "0"),
        ]);
        apply_env_overrides(&mut cfg, |k| env.get(k).map(|v| (*v).to_string()));
        assert!(!cfg.features.highlight);
        assert!(!cfg.features.suggest);
        assert!(cfg.alias_expand.enabled);
        assert!(!cfg.alias_expand.preview);
        assert!(!cfg.dot_expand.enabled);
    }

    #[test]
    fn load_config_file_reads_from_disk_and_handles_missing_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let missing = dir.path().join("nope.toml");
        assert_eq!(load_config_file(Some(&missing)), LumosConfig::default());

        let path = dir.path().join("config.toml");
        std::fs::write(&path, "[dot_expand]\nenabled = false\n").expect("write");
        let loaded = load_config_file(Some(&path));
        assert!(!loaded.dot_expand.enabled);
    }

    #[test]
    fn colors_config_parses_sgr_hex_named_none_and_rejects_escape_injections() {
        let raw = r##"
[colors]
command = "#89b4fa"
alias = "bold bright_cyan"
subcommand = "underline bright blue"
flag = "none"
variable = "38;5;214"
invalid = "31m\u001b[6n"
error = "not-a-real-color"
"##;
        let cfg = parse_config(raw);
        assert_eq!(cfg.colors.command.as_deref(), Some("38;2;137;180;250"));
        assert_eq!(cfg.colors.alias.as_deref(), Some("1;96"));
        assert_eq!(cfg.colors.subcommand.as_deref(), Some("4;94"));
        assert_eq!(cfg.colors.flag, None);
        assert_eq!(cfg.colors.variable.as_deref(), Some("38;5;214"));
        // Unspecified styles preserve built-in defaults.
        assert_eq!(cfg.colors.builtin.as_deref(), Some("92"));
        assert_eq!(cfg.colors.ghost.as_deref(), Some("38;5;242"));
        // Malformed or escape-injected specs fall back safely to built-in defaults.
        assert_eq!(cfg.colors.invalid.as_deref(), Some("1;31"));
        assert_eq!(cfg.colors.error.as_deref(), Some("1;91"));
    }

    #[test]
    fn history_config_parses_toml_and_env_overrides() {
        let raw = r#"
[history]
max_entries = 12000
scrub_secrets = false
drop_not_found = true
ignore = ["secret-*", "tmp *"]
"#;
        let mut cfg = parse_config(raw);
        assert!(cfg.history.enabled);
        assert_eq!(cfg.history.max_entries, 12_000);
        assert!(!cfg.history.scrub_secrets);
        assert!(cfg.history.drop_not_found);
        assert!(cfg.history.expand_historical);
        assert_eq!(cfg.history.ignore, vec!["secret-*", "tmp *"]);

        let env: HashMap<&str, &str> = HashMap::from([
            ("LUMOS_HISTORY_SCRUB_SECRETS", "1"),
            ("LUMOS_HISTORY_DROP_NOT_FOUND", "0"),
        ]);
        apply_env_overrides(&mut cfg, |k| env.get(k).map(|v| (*v).to_string()));
        assert!(cfg.history.scrub_secrets);
        assert!(!cfg.history.drop_not_found);
    }

    #[test]
    fn prefer_session_defaults_true_and_honors_toml_and_env_override() {
        assert!(LumosConfig::default().history.prefer_session);

        let mut cfg = parse_config("[history]\nprefer_session = false\n");
        assert!(!cfg.history.prefer_session);

        let env: HashMap<&str, &str> = HashMap::from([("LUMOS_HISTORY_PREFER_SESSION", "1")]);
        apply_env_overrides(&mut cfg, |k| env.get(k).map(|v| (*v).to_string()));
        assert!(cfg.history.prefer_session);

        let env_off: HashMap<&str, &str> = HashMap::from([("LUMOS_HISTORY_PREFER_SESSION", "0")]);
        apply_env_overrides(&mut cfg, |k| env_off.get(k).map(|v| (*v).to_string()));
        assert!(!cfg.history.prefer_session);
    }

    #[test]
    fn smart_enter_defaults_off_and_honors_toml_and_env_override() {
        assert!(!LumosConfig::default().features.smart_enter);

        let mut cfg = parse_config("[features]\nsmart_enter = true\n");
        assert!(cfg.features.smart_enter);

        let env_off: HashMap<&str, &str> = HashMap::from([("LUMOS_SMART_ENTER", "0")]);
        apply_env_overrides(&mut cfg, |k| env_off.get(k).map(|v| (*v).to_string()));
        assert!(!cfg.features.smart_enter);
    }

    #[test]
    fn parses_omarchy_colors_toml_for_dark_and_light_and_preserves_user_overrides() {
        let tokyo_night = r##"
mode = "dark"
accent = "#7aa2f7"
selection = "#292e42"
muted = "#414868"
background = "#1a1b26"
foreground = "#a9b1d6"
dark_foreground = "#565f89"
red = "#f7768e"
yellow = "#e0af68"
orange = "#eb927b"
green = "#9ece6a"
cyan = "#449dab"
blue = "#7aa2f7"
magenta = "#ad8ee6"
bright_red = "#ff7a93"
bright_yellow = "#ff9e64"
bright_green = "#b9f27c"
bright_cyan = "#0db9d7"
bright_blue = "#7da6ff"
bright_magenta = "#bb9af7"
"##;
        let base = parse_omarchy_colors_toml(tokyo_night).expect("omarchy palette");
        assert_eq!(base.command.as_deref(), Some("38;2;158;206;106"));
        assert_eq!(base.picker_selection_bg.as_deref(), Some("48;2;41;46;66"));
        assert_eq!(base.picker_accent.as_deref(), Some("1;38;2;122;162;247"));
        assert_eq!(base.ghost.as_deref(), Some("38;2;86;95;137"));

        // Explicit user `[colors]` override in config.toml must win on top of Omarchy theme.
        let mut cfg = parse_config("[colors]\ncommand = \"#ff0000\"\n");
        cfg.apply_base_palette(&base);
        assert_eq!(cfg.colors.command.as_deref(), Some("38;2;255;0;0"));
        assert_eq!(
            cfg.colors.picker_selection_bg.as_deref(),
            Some("48;2;41;46;66")
        );
    }

    #[test]
    fn dedup_bash_histfile_defaults_off_and_env_override_enables_it() {
        let mut cfg = LumosConfig::default();
        assert!(!cfg.history.dedup_bash_histfile);
        assert!(!cfg.features.auto_probe);

        let env: HashMap<&str, &str> = HashMap::from([
            ("LUMOS_HISTORY_DEDUP_BASH_HISTFILE", "1"),
            ("LUMOS_AUTO_PROBE", "1"),
        ]);
        apply_env_overrides(&mut cfg, |k| env.get(k).map(|v| (*v).to_string()));
        assert!(cfg.history.dedup_bash_histfile);
        assert!(cfg.features.auto_probe);
    }

    #[test]
    fn predict_next_defaults_true_and_honors_toml_and_env_override() {
        assert!(LumosConfig::default().features.predict_next);

        let mut cfg = parse_config("[features]\npredict_next = false\n");
        assert!(!cfg.features.predict_next);

        let env_on: HashMap<&str, &str> = HashMap::from([("LUMOS_PREDICT_NEXT", "1")]);
        apply_env_overrides(&mut cfg, |k| env_on.get(k).map(|v| (*v).to_string()));
        assert!(cfg.features.predict_next);

        let env_off: HashMap<&str, &str> = HashMap::from([("LUMOS_PREDICT_NEXT", "0")]);
        apply_env_overrides(&mut cfg, |k| env_off.get(k).map(|v| (*v).to_string()));
        assert!(!cfg.features.predict_next);
    }

    #[test]
    fn load_config_file_rejects_oversized_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("huge.toml");
        let huge = format!(
            "[features]\nhighlight = false\n# {}\n",
            "a".repeat(1024 * 1024 + 64)
        );
        std::fs::write(&path, huge).expect("write huge");
        assert_eq!(load_config_file(Some(&path)), LumosConfig::default());
    }

    #[test]
    fn suggest_config_parses_toml_env_overrides_and_syncs_schema() {
        let mut cfg = parse_config(
            r#"
[suggest]
failure_ranking = false
gate_destructive = false
destructive_min_chars = 4
destructive_extra = ["just nuke"]
destructive_ignore = ["cp"]
"#,
        );
        assert!(!cfg.suggest.failure_ranking);
        assert!(!cfg.suggest.gate_destructive);
        assert_eq!(cfg.suggest.destructive_min_chars, 4);
        assert_eq!(cfg.suggest.destructive_extra, vec!["just nuke"]);
        assert_eq!(cfg.suggest.destructive_ignore, vec!["cp"]);

        let env: HashMap<&str, &str> = HashMap::from([
            ("LUMOS_SUGGEST_FAILURE_RANKING", "1"),
            ("LUMOS_SUGGEST_GATE_DESTRUCTIVE", "true"),
            ("LUMOS_SUGGEST_DESTRUCTIVE_MIN_CHARS", "3"),
        ]);
        apply_env_overrides(&mut cfg, |k| env.get(k).map(|v| (*v).to_string()));
        assert!(cfg.suggest.failure_ranking);
        assert!(cfg.suggest.gate_destructive);
        assert_eq!(cfg.suggest.destructive_min_chars, 3);

        let rendered = schema::render_default_config();
        assert!(rendered.contains("[suggest]"));
        assert!(rendered.contains("# failure_ranking = true"));
        assert!(rendered.contains("# gate_destructive = true"));
        assert!(rendered.contains("# destructive_min_chars = 2"));
        assert!(rendered.contains("# destructive_extra = []"));
        assert!(rendered.contains("# destructive_ignore = []"));
    }

    #[test]
    fn keybindings_config_parses_in_lumos_config_stays_toml_only_and_syncs_schema() {
        use crate::keybindings::{KeyAction, resolve_bindings};

        let mut cfg = parse_config(
            r#"
[keybindings]
toggle_sudo = "Alt+G"
typo_fix = ["Alt+T", "Ctrl+X t"]
history_picker = "none"
expand_line = "Alt+Bogus"
"#,
        );
        assert!(cfg.keybindings.is_explicit(KeyAction::ToggleSudo));
        assert_eq!(
            cfg.keybindings.bindings(KeyAction::ToggleSudo)[0].raw_bytes,
            b"\x1bg"
        );
        assert_eq!(cfg.keybindings.bindings(KeyAction::TypoFix).len(), 2);
        assert_eq!(cfg.keybindings.bindings(KeyAction::HistoryPicker).len(), 0);
        // Invalid spec falls back to default Alt+E and records a warning.
        assert_eq!(
            cfg.keybindings.bindings(KeyAction::ExpandLine)[0].raw_bytes,
            b"\x1be"
        );
        assert_eq!(cfg.keybindings.warnings().len(), 1);

        // `[keybindings]` is TOML-only: LUMOS_KEY_* env vars must not alter bindings.
        let env: HashMap<&str, &str> = HashMap::from([("LUMOS_KEY_TOGGLE_SUDO", "Alt+Z")]);
        apply_env_overrides(&mut cfg, |k| env.get(k).map(|v| (*v).to_string()));
        assert_eq!(
            cfg.keybindings.bindings(KeyAction::ToggleSudo)[0].raw_bytes,
            b"\x1bg"
        );

        let plan = resolve_bindings(&cfg.keybindings, &cfg.features);
        assert_eq!(plan.display_label(KeyAction::TypoFix), Some("Alt+T"));

        // Every KeyAction::ALL entry must be present in CONFIG_SCHEMA under `[keybindings]`.
        let rendered = schema::render_default_config();
        assert!(rendered.contains("[keybindings]\n"));
        for &action in KeyAction::ALL {
            assert!(
                rendered.contains(&format!(
                    "# {} = {}",
                    action.toml_key(),
                    action.default_toml()
                )),
                "missing schema entry for {}",
                action.toml_key()
            );
        }
    }
}
