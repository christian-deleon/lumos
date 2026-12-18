//! Declarative Readline keybinding specifications, parser, safety validator, and binding planner.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::CStr;
use std::fmt::Write as _;

use serde::Deserialize;

use crate::config::FeaturesConfig;

/// Target GNU Readline top-level keymap.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum KeymapId {
    Emacs,
    ViInsert,
    ViCommand,
}

impl KeymapId {
    pub const ALL: &'static [Self] = &[Self::Emacs, Self::ViInsert, Self::ViCommand];
    pub const INSERT_MAPS: &'static [Self] = &[Self::Emacs, Self::ViInsert];
    pub const EMACS_ONLY: &'static [Self] = &[Self::Emacs];

    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Emacs => "emacs",
            Self::ViInsert => "vi-insert",
            Self::ViCommand => "vi-command",
        }
    }

    #[must_use]
    pub const fn c_name(self) -> &'static CStr {
        match self {
            Self::Emacs => c"emacs",
            Self::ViInsert => c"vi-insert",
            Self::ViCommand => c"vi-command",
        }
    }
}

/// Configurable Lumos Readline shortcut action.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum KeyAction {
    AcceptSuggestion,
    AcceptWord,
    FuzzyNext,
    FuzzyPrev,
    HistoryUp,
    HistoryDown,
    HistoryPicker,
    SubcommandTree,
    ToggleSudo,
    ExpandLine,
    TypoFix,
    InsertNewline,
    LineStart,
    LineEnd,
    Indent,
    RunNow,
}

impl KeyAction {
    pub const COUNT: usize = 16;

    pub const ALL: &'static [Self; Self::COUNT] = &[
        Self::AcceptSuggestion,
        Self::AcceptWord,
        Self::FuzzyNext,
        Self::FuzzyPrev,
        Self::HistoryUp,
        Self::HistoryDown,
        Self::HistoryPicker,
        Self::SubcommandTree,
        Self::ToggleSudo,
        Self::ExpandLine,
        Self::TypoFix,
        Self::InsertNewline,
        Self::LineStart,
        Self::LineEnd,
        Self::Indent,
        Self::RunNow,
    ];

    #[must_use]
    pub const fn index(self) -> usize {
        match self {
            Self::AcceptSuggestion => 0,
            Self::AcceptWord => 1,
            Self::FuzzyNext => 2,
            Self::FuzzyPrev => 3,
            Self::HistoryUp => 4,
            Self::HistoryDown => 5,
            Self::HistoryPicker => 6,
            Self::SubcommandTree => 7,
            Self::ToggleSudo => 8,
            Self::ExpandLine => 9,
            Self::TypoFix => 10,
            Self::InsertNewline => 11,
            Self::LineStart => 12,
            Self::LineEnd => 13,
            Self::Indent => 14,
            Self::RunNow => 15,
        }
    }

    #[must_use]
    pub const fn toml_key(self) -> &'static str {
        match self {
            Self::AcceptSuggestion => "accept_suggestion",
            Self::AcceptWord => "accept_word",
            Self::FuzzyNext => "fuzzy_next",
            Self::FuzzyPrev => "fuzzy_prev",
            Self::HistoryUp => "history_up",
            Self::HistoryDown => "history_down",
            Self::HistoryPicker => "history_picker",
            Self::SubcommandTree => "subcommand_tree",
            Self::ToggleSudo => "toggle_sudo",
            Self::ExpandLine => "expand_line",
            Self::TypoFix => "typo_fix",
            Self::InsertNewline => "insert_newline",
            Self::LineStart => "line_start",
            Self::LineEnd => "line_end",
            Self::Indent => "indent",
            Self::RunNow => "run_now",
        }
    }

    #[must_use]
    pub const fn default_specs(self) -> &'static [&'static str] {
        match self {
            Self::AcceptSuggestion => &["Right", "End", "Ctrl+F"],
            Self::AcceptWord => &["Alt+Right", "Ctrl+Right", "Alt+F"],
            Self::FuzzyNext => &["Alt+N"],
            Self::FuzzyPrev => &["Alt+P"],
            Self::HistoryUp => &["Up"],
            Self::HistoryDown => &["Down"],
            Self::HistoryPicker => &["Ctrl+R"],
            Self::SubcommandTree => &["Shift+Tab"],
            Self::ToggleSudo => &["Alt+S"],
            Self::ExpandLine => &["Alt+E"],
            Self::TypoFix => &["Alt+X"],
            Self::InsertNewline => &["Alt+Enter"],
            Self::LineStart => &["Home", "Ctrl+A"],
            Self::LineEnd => &["Ctrl+E"],
            Self::Indent => &["Tab"],
            Self::RunNow => &[],
        }
    }

    #[must_use]
    pub const fn default_toml(self) -> &'static str {
        match self {
            Self::AcceptSuggestion => "[\"Right\", \"End\", \"Ctrl+F\"]",
            Self::AcceptWord => "[\"Alt+Right\", \"Ctrl+Right\", \"Alt+F\"]",
            Self::FuzzyNext => "\"Alt+N\"",
            Self::FuzzyPrev => "\"Alt+P\"",
            Self::HistoryUp => "\"Up\"",
            Self::HistoryDown => "\"Down\"",
            Self::HistoryPicker => "\"Ctrl+R\"",
            Self::SubcommandTree => "\"Shift+Tab\"",
            Self::ToggleSudo => "\"Alt+S\"",
            Self::ExpandLine => "\"Alt+E\"",
            Self::TypoFix => "\"Alt+X\"",
            Self::InsertNewline => "\"Alt+Enter\"",
            Self::LineStart => "[\"Home\", \"Ctrl+A\"]",
            Self::LineEnd => "\"Ctrl+E\"",
            Self::Indent => "\"Tab\"",
            Self::RunNow => "[]",
        }
    }

    #[must_use]
    pub const fn description(self) -> &'static str {
        match self {
            Self::AcceptSuggestion => "Accept full ghost suggestion or inline fuzzy match",
            Self::AcceptWord => "Accept next word of ghost suggestion",
            Self::FuzzyNext => "Cycle to next inline fuzzy suggestion",
            Self::FuzzyPrev => "Cycle to previous inline fuzzy suggestion",
            Self::HistoryUp => "Prefix-filtered backward history navigation",
            Self::HistoryDown => "Prefix-filtered forward history navigation",
            Self::HistoryPicker => "Open fuzzy history and command catalog picker",
            Self::SubcommandTree => "Open subcommand-tree picker",
            Self::ToggleSudo => "Toggle leading sudo on the current command",
            Self::ExpandLine => "Expand aliases, dot-paths, and abbreviations in place",
            Self::TypoFix => "Accept offline command or subcommand typo fix",
            Self::InsertNewline => "Insert a newline without running the command",
            Self::LineStart => "Move to start of the current line, then of the whole command",
            Self::LineEnd => "Move to end of the current line, then of the whole command",
            Self::Indent => {
                "Indent a line of a multi-line command from its leading spaces; otherwise complete"
            }
            Self::RunNow => {
                "Run the command now, like Ctrl+J, even when smart Enter would add a line"
            }
        }
    }

    #[must_use]
    pub const fn keymaps(self) -> &'static [KeymapId] {
        match self {
            Self::AcceptSuggestion
            | Self::AcceptWord
            | Self::FuzzyNext
            | Self::FuzzyPrev
            | Self::LineStart
            | Self::LineEnd
            | Self::Indent => KeymapId::INSERT_MAPS,
            // In vi-insert, Alt+Enter's bytes are `Esc Enter`: leave insert mode and run.
            Self::InsertNewline => KeymapId::EMACS_ONLY,
            Self::HistoryUp
            | Self::HistoryDown
            | Self::HistoryPicker
            | Self::SubcommandTree
            | Self::ToggleSudo
            | Self::ExpandLine
            | Self::TypoFix
            | Self::RunNow => KeymapId::ALL,
        }
    }

    #[must_use]
    pub const fn is_enabled_by_features(self, features: &FeaturesConfig) -> bool {
        match self {
            Self::FuzzyNext | Self::FuzzyPrev => features.fuzzy_suggest,
            Self::HistoryPicker => features.history_picker,
            Self::SubcommandTree => features.subcommand_tree,
            Self::ToggleSudo => features.sudo_toggle,
            Self::TypoFix => features.typo_fix,
            Self::AcceptSuggestion
            | Self::AcceptWord
            | Self::HistoryUp
            | Self::HistoryDown
            | Self::ExpandLine
            | Self::InsertNewline
            | Self::LineStart
            | Self::LineEnd
            | Self::Indent
            | Self::RunNow => true,
        }
    }
}

/// Translated Readline key sequence carrying raw bytes, Readline escape notation, and UI label.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct KeySeq {
    pub raw_bytes: Vec<u8>,
    pub rl_keyseq: String,
    pub display: String,
}

impl KeySeq {
    fn from_raw_and_display(raw_bytes: Vec<u8>, display: String) -> Self {
        let rl_keyseq = encode_rl_keyseq(&raw_bytes);
        Self {
            raw_bytes,
            rl_keyseq,
            display,
        }
    }
}

/// Target handler category for a planned Readline keymap entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BindingTarget {
    Action(KeyAction),
    AcceptLine,
    TabComplete,
}

/// Single resolved `(keymap, sequence, target)` binding in a [`BindingPlan`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedBinding {
    pub keymap: KeymapId,
    pub seq: KeySeq,
    pub target: BindingTarget,
}

/// Deterministic Readline binding plan resolved from `[keybindings]` and `[features]`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BindingPlan {
    pub bindings: Vec<PlannedBinding>,
    pub tab_claimed_by_user: bool,
    pub warnings: Vec<String>,
}

impl BindingPlan {
    /// Return the primary human-readable shortcut label for `action` if it has at least one
    /// active binding in this plan.
    #[must_use]
    pub fn display_label(&self, action: KeyAction) -> Option<&str> {
        self.bindings
            .iter()
            .find(|b| b.target == BindingTarget::Action(action))
            .map(|b| b.seq.display.as_str())
    }
}

/// Parsed `[keybindings]` configuration table with permissive per-field fallback and warnings.
#[derive(Debug, Clone, Deserialize)]
#[serde(from = "RawKeybindingsConfig")]
pub struct KeybindingsConfig {
    entries: [Vec<KeySeq>; KeyAction::COUNT],
    explicit_mask: u32,
    warnings: Vec<String>,
}

impl PartialEq for KeybindingsConfig {
    fn eq(&self, other: &Self) -> bool {
        self.entries == other.entries
    }
}

impl Eq for KeybindingsConfig {}

impl Default for KeybindingsConfig {
    fn default() -> Self {
        let entries = std::array::from_fn(|idx| {
            let action = KeyAction::ALL[idx];
            let mut seqs = Vec::new();
            let mut seen = HashSet::new();
            for &spec in action.default_specs() {
                if let Ok(parsed) = parse_key_spec(spec) {
                    for seq in parsed {
                        if seen.insert(seq.raw_bytes.clone()) {
                            seqs.push(seq);
                        }
                    }
                }
            }
            seqs
        });
        Self {
            entries,
            explicit_mask: 0,
            warnings: Vec::new(),
        }
    }
}

impl KeybindingsConfig {
    #[must_use]
    pub fn bindings(&self, action: KeyAction) -> &[KeySeq] {
        &self.entries[action.index()]
    }

    #[must_use]
    pub fn is_explicit(&self, action: KeyAction) -> bool {
        (self.explicit_mask & (1u32 << action.index())) != 0
    }

    #[must_use]
    pub fn warnings(&self) -> &[String] {
        &self.warnings
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct RawKeybindingsConfig {
    accept_suggestion: Option<toml::Value>,
    accept_word: Option<toml::Value>,
    fuzzy_next: Option<toml::Value>,
    fuzzy_prev: Option<toml::Value>,
    history_up: Option<toml::Value>,
    history_down: Option<toml::Value>,
    history_picker: Option<toml::Value>,
    subcommand_tree: Option<toml::Value>,
    toggle_sudo: Option<toml::Value>,
    expand_line: Option<toml::Value>,
    typo_fix: Option<toml::Value>,
    insert_newline: Option<toml::Value>,
    line_start: Option<toml::Value>,
    line_end: Option<toml::Value>,
    indent: Option<toml::Value>,
    run_now: Option<toml::Value>,
    #[serde(flatten)]
    extra: BTreeMap<String, toml::Value>,
}

impl From<RawKeybindingsConfig> for KeybindingsConfig {
    fn from(raw: RawKeybindingsConfig) -> Self {
        let mut out = Self::default();
        let fields: [(KeyAction, Option<toml::Value>); KeyAction::COUNT] = [
            (KeyAction::AcceptSuggestion, raw.accept_suggestion),
            (KeyAction::AcceptWord, raw.accept_word),
            (KeyAction::FuzzyNext, raw.fuzzy_next),
            (KeyAction::FuzzyPrev, raw.fuzzy_prev),
            (KeyAction::HistoryUp, raw.history_up),
            (KeyAction::HistoryDown, raw.history_down),
            (KeyAction::HistoryPicker, raw.history_picker),
            (KeyAction::SubcommandTree, raw.subcommand_tree),
            (KeyAction::ToggleSudo, raw.toggle_sudo),
            (KeyAction::ExpandLine, raw.expand_line),
            (KeyAction::TypoFix, raw.typo_fix),
            (KeyAction::InsertNewline, raw.insert_newline),
            (KeyAction::LineStart, raw.line_start),
            (KeyAction::LineEnd, raw.line_end),
            (KeyAction::Indent, raw.indent),
            (KeyAction::RunNow, raw.run_now),
        ];

        for (action, opt_val) in fields {
            let Some(val) = opt_val else {
                continue;
            };
            match parse_toml_binding_value(action, &val) {
                Ok(seqs) => {
                    out.entries[action.index()] = seqs;
                    out.explicit_mask |= 1u32 << action.index();
                }
                Err(warn) => out.warnings.push(warn),
            }
        }

        for unknown in raw.extra.keys() {
            out.warnings
                .push(format!("keybindings: unknown action {unknown:?} (ignored)"));
        }

        out
    }
}

fn parse_toml_binding_value(action: KeyAction, val: &toml::Value) -> Result<Vec<KeySeq>, String> {
    let key_name = action.toml_key();
    match val {
        toml::Value::Boolean(false) => Ok(Vec::new()),
        toml::Value::String(s) => parse_key_spec(s).map(dedup_keyseqs).map_err(|err| {
            format!("keybindings.{key_name}: invalid key {s:?} ({err}); falling back to default")
        }),
        toml::Value::Array(items) => {
            if items.is_empty() {
                return Ok(Vec::new());
            }
            if items.len() == 1
                && let Some(toml::Value::String(s)) = items.first()
            {
                return parse_key_spec(s).map(dedup_keyseqs).map_err(|err| {
                    format!(
                        "keybindings.{key_name}: invalid key {s:?} ({err}); falling back to default"
                    )
                });
            }
            let mut combined = Vec::new();
            for item in items {
                let Some(s) = item.as_str() else {
                    return Err(format!(
                        "keybindings.{key_name}: array elements must be key strings; falling back to default"
                    ));
                };
                let parsed = parse_key_spec(s).map_err(|err| {
                    format!(
                        "keybindings.{key_name}: invalid key {s:?} ({err}); falling back to default"
                    )
                })?;
                if parsed.is_empty() {
                    return Err(format!(
                        "keybindings.{key_name}: cannot mix disable keyword {s:?} with other keys; falling back to default"
                    ));
                }
                combined.extend(parsed);
            }
            Ok(dedup_keyseqs(combined))
        }
        _ => Err(format!(
            "keybindings.{key_name}: expected key string, array of key strings, or false (to disable); falling back to default"
        )),
    }
}

fn dedup_keyseqs(seqs: Vec<KeySeq>) -> Vec<KeySeq> {
    let mut seen = HashSet::with_capacity(seqs.len());
    let mut out = Vec::with_capacity(seqs.len());
    for seq in seqs {
        if seen.insert(seq.raw_bytes.clone()) {
            out.push(seq);
        }
    }
    out
}

/// Parse a single key specification string into one or more terminal byte sequences.
///
/// Disable forms (`""`, `"none"`, `"off"`, `"disabled"`) return `Ok(Vec::new())`.
pub fn parse_key_spec(raw: &str) -> Result<Vec<KeySeq>, String> {
    if raw.is_empty() {
        return Ok(Vec::new());
    }

    // Handle strings that already contain decoded control bytes (e.g. TOML `"\t"` or `"\u001b[Z"`)
    // before `.trim()` can strip `\t`, `\r`, or `\n`.
    if raw.bytes().any(|b| b < 0x20 || b == 0x7f) {
        let bytes = raw.as_bytes().to_vec();
        validate_raw_sequence(&bytes)?;
        let display = format_raw_bytes_display(&bytes);
        return Ok(vec![KeySeq::from_raw_and_display(bytes, display)]);
    }

    if raw.bytes().all(|b| b == b' ') {
        return Err("bare Space cannot be bound; use \"\" or \"none\" to disable".to_string());
    }

    let trimmed = raw.trim();
    if matches!(
        trimmed.to_ascii_lowercase().as_str(),
        "none" | "off" | "disabled"
    ) {
        return Ok(Vec::new());
    }

    if trimmed.starts_with('\\') {
        let bytes = parse_readline_escapes(trimmed)?;
        validate_raw_sequence(&bytes)?;
        let display = format_raw_bytes_display(&bytes);
        return Ok(vec![KeySeq::from_raw_and_display(bytes, display)]);
    }

    let strokes: Vec<&str> = trimmed.split_whitespace().collect();
    let mut chord_bytes: Vec<Vec<u8>> = vec![Vec::new()];
    let mut display_parts: Vec<String> = Vec::with_capacity(strokes.len());

    for (idx, stroke) in strokes.iter().enumerate() {
        let (stroke_seqs, stroke_display) = parse_human_stroke(stroke, idx > 0)?;
        display_parts.push(stroke_display);

        let mut next_product = Vec::with_capacity(chord_bytes.len() * stroke_seqs.len());
        for prefix in &chord_bytes {
            for suffix in &stroke_seqs {
                let mut combined = Vec::with_capacity(prefix.len() + suffix.len());
                combined.extend_from_slice(prefix);
                combined.extend_from_slice(suffix);
                next_product.push(combined);
            }
        }
        chord_bytes = next_product;
    }

    let display = display_parts.join(" ");
    let mut out = Vec::with_capacity(chord_bytes.len());
    for bytes in chord_bytes {
        validate_raw_sequence(&bytes)?;
        out.push(KeySeq::from_raw_and_display(bytes, display.clone()));
    }
    Ok(dedup_keyseqs(out))
}

#[derive(Debug, Default, Clone, Copy)]
struct Modifiers {
    ctrl: bool,
    alt: bool,
    shift: bool,
}

impl Modifiers {
    const fn any(self) -> bool {
        self.ctrl || self.alt || self.shift
    }

    const fn xterm_param(self) -> u8 {
        1 + if self.shift { 1 } else { 0 }
            + if self.alt { 2 } else { 0 }
            + if self.ctrl { 4 } else { 0 }
    }

    fn display_prefix(self) -> String {
        let mut s = String::new();
        if self.ctrl {
            s.push_str("Ctrl+");
        }
        if self.alt {
            s.push_str("Alt+");
        }
        if self.shift {
            s.push_str("Shift+");
        }
        s
    }
}

fn strip_modifiers(mut stroke: &str) -> Result<(Modifiers, &str), String> {
    if stroke.len() == 2 && stroke.starts_with('^') && stroke != "^^" {
        return Ok((
            Modifiers {
                ctrl: true,
                alt: false,
                shift: false,
            },
            &stroke[1..],
        ));
    }

    let mut mods = Modifiers::default();
    loop {
        let lower = stroke.to_ascii_lowercase();
        let matched = [
            ("control+", "ctrl"),
            ("control-", "ctrl"),
            ("ctrl+", "ctrl"),
            ("ctrl-", "ctrl"),
            ("c+", "ctrl"),
            ("c-", "ctrl"),
            ("option+", "alt"),
            ("option-", "alt"),
            ("meta+", "alt"),
            ("meta-", "alt"),
            ("opt+", "alt"),
            ("opt-", "alt"),
            ("alt+", "alt"),
            ("alt-", "alt"),
            ("m+", "alt"),
            ("m-", "alt"),
            ("shift+", "shift"),
            ("shift-", "shift"),
            ("s+", "shift"),
            ("s-", "shift"),
        ]
        .into_iter()
        .find(|(prefix, _)| lower.starts_with(prefix));

        let Some((prefix, kind)) = matched else {
            break;
        };
        match kind {
            "ctrl" => mods.ctrl = true,
            "alt" => mods.alt = true,
            "shift" => mods.shift = true,
            _ => unreachable!(),
        }
        stroke = &stroke[prefix.len()..];
    }

    if stroke.is_empty() {
        return Err("missing key name after modifier".to_string());
    }
    Ok((mods, stroke))
}

#[allow(clippy::too_many_lines)]
fn parse_human_stroke(
    stroke: &str,
    allow_bare_printable: bool,
) -> Result<(Vec<Vec<u8>>, String), String> {
    let (mods, base) = strip_modifiers(stroke)?;

    if base.len() == 1 {
        let ch = base.as_bytes()[0];
        if !(0x21..=0x7e).contains(&ch) {
            return Err(format!("unsupported key character {base:?}"));
        }
        return parse_single_ascii_stroke(ch, mods, allow_bare_printable);
    }

    let norm = base.to_ascii_lowercase().replace(['_', '-'], "");
    match norm.as_str() {
        "tab" => {
            if mods.ctrl {
                return Err(
                    "Ctrl+Tab has no universal terminal sequence; bind a raw CSI-u escape instead"
                        .to_string(),
                );
            }
            let seq = match (mods.alt, mods.shift) {
                (false, false) => b"\t".to_vec(),
                (false, true) => b"\x1b[Z".to_vec(),
                (true, false) => b"\x1b\t".to_vec(),
                (true, true) => b"\x1b\x1b[Z".to_vec(),
            };
            Ok((vec![seq], format!("{}Tab", mods.display_prefix())))
        }
        "backtab" | "btab" => {
            if mods.ctrl || mods.shift {
                return Err("BackTab already implies Shift+Tab".to_string());
            }
            let (seq, label) = if mods.alt {
                (b"\x1b\x1b[Z".to_vec(), "Alt+Shift+Tab".to_string())
            } else {
                (b"\x1b[Z".to_vec(), "Shift+Tab".to_string())
            };
            Ok((vec![seq], label))
        }
        "space" | "spc" => {
            if mods.shift {
                return Err("Shift+Space has no distinct standard terminal sequence".to_string());
            }
            match (mods.ctrl, mods.alt) {
                (true, false) => Ok((vec![vec![0x00]], "Ctrl+Space".to_string())),
                (true, true) => Ok((vec![vec![0x1b, 0x00]], "Ctrl+Alt+Space".to_string())),
                (false, true) => Ok((vec![b"\x1b ".to_vec()], "Alt+Space".to_string())),
                (false, false) if allow_bare_printable => {
                    Ok((vec![vec![b' ']], "Space".to_string()))
                }
                (false, false) => Err("bare Space cannot be bound".to_string()),
            }
        }
        "enter" | "return" | "ret" | "cr" => {
            if !mods.any() {
                return Ok((vec![vec![b'\r']], "Enter".to_string()));
            }
            if mods.alt && !mods.ctrl && !mods.shift {
                return Ok((vec![b"\x1b\r".to_vec()], "Alt+Enter".to_string()));
            }
            Err(
                "modified Enter requires a raw CSI-u escape sequence (only Alt+Enter is standard)"
                    .to_string(),
            )
        }
        "esc" | "escape" => {
            if !mods.any() {
                return Ok((vec![vec![0x1b]], "Escape".to_string()));
            }
            Err("modified Escape cannot be bound".to_string())
        }
        "backspace" | "bs" | "bspace" => {
            if mods.shift {
                return Err(
                    "Shift+Backspace has no distinct standard terminal sequence".to_string()
                );
            }
            let seq = match (mods.ctrl, mods.alt) {
                (false, false) => vec![0x7f],
                (false, true) => vec![0x1b, 0x7f],
                (true, false) => vec![0x08],
                (true, true) => vec![0x1b, 0x08],
            };
            Ok((vec![seq], format!("{}Backspace", mods.display_prefix())))
        }
        "up" => Ok(arrow_sequences(b'A', "Up", mods)),
        "down" => Ok(arrow_sequences(b'B', "Down", mods)),
        "right" => Ok(arrow_sequences(b'C', "Right", mods)),
        "left" => Ok(arrow_sequences(b'D', "Left", mods)),
        "home" => Ok(home_end_sequences(b'H', 1, "Home", mods)),
        "end" => Ok(home_end_sequences(b'F', 4, "End", mods)),
        "insert" | "ins" => Ok(tilde_sequences(2, "Insert", mods)),
        "delete" | "del" => Ok(tilde_sequences(3, "Delete", mods)),
        "pageup" | "pgup" => Ok(tilde_sequences(5, "PageUp", mods)),
        "pagedown" | "pgdn" => Ok(tilde_sequences(6, "PageDown", mods)),
        "f1" => Ok(f1_to_f4_sequences(b'P', 11, "F1", mods)),
        "f2" => Ok(f1_to_f4_sequences(b'Q', 12, "F2", mods)),
        "f3" => Ok(f1_to_f4_sequences(b'R', 13, "F3", mods)),
        "f4" => Ok(f1_to_f4_sequences(b'S', 14, "F4", mods)),
        "f5" => Ok(tilde_sequences(15, "F5", mods)),
        "f6" => Ok(tilde_sequences(17, "F6", mods)),
        "f7" => Ok(tilde_sequences(18, "F7", mods)),
        "f8" => Ok(tilde_sequences(19, "F8", mods)),
        "f9" => Ok(tilde_sequences(20, "F9", mods)),
        "f10" => Ok(tilde_sequences(21, "F10", mods)),
        "f11" => Ok(tilde_sequences(23, "F11", mods)),
        "f12" => Ok(tilde_sequences(24, "F12", mods)),
        _ => Err(format!("unrecognized key name {base:?}")),
    }
}

fn parse_single_ascii_stroke(
    ch: u8,
    mods: Modifiers,
    allow_bare_printable: bool,
) -> Result<(Vec<Vec<u8>>, String), String> {
    if !mods.any() {
        if allow_bare_printable {
            return Ok((vec![vec![ch]], (ch as char).to_string()));
        }
        return Err(format!(
            "bare printable character {:?} cannot be bound; add a modifier such as Alt+ or Ctrl+",
            ch as char
        ));
    }

    if mods.ctrl {
        if mods.shift {
            return Err(
                "Ctrl+Shift+<char> is not distinguishable in standard terminals; use a raw CSI-u escape instead"
                    .to_string(),
            );
        }
        let ctrl_byte = ctrl_byte_for(ch)?;
        let label_ch = ch.to_ascii_uppercase() as char;
        let bytes = if mods.alt {
            vec![0x1b, ctrl_byte]
        } else {
            vec![ctrl_byte]
        };
        return Ok((vec![bytes], format!("{}{label_ch}", mods.display_prefix())));
    }

    if !mods.alt {
        // Shift+<char> without Ctrl or Alt is just a bare printable uppercase character.
        if allow_bare_printable && ch.is_ascii_alphabetic() {
            let up = ch.to_ascii_uppercase();
            return Ok((vec![vec![up]], (up as char).to_string()));
        }
        return Err(
            "Shift+<char> produces a bare printable character and cannot be bound".to_string(),
        );
    }

    if ch.is_ascii_alphabetic() {
        let (target_byte, label) = if mods.shift {
            let up = ch.to_ascii_uppercase();
            (up, format!("Alt+Shift+{}", up as char))
        } else {
            (
                ch.to_ascii_lowercase(),
                format!("Alt+{}", ch.to_ascii_uppercase() as char),
            )
        };
        Ok((vec![vec![0x1b, target_byte]], label))
    } else {
        if mods.shift {
            return Err(format!(
                "use the shifted symbol directly instead of Shift+{:?}",
                ch as char
            ));
        }
        Ok((vec![vec![0x1b, ch]], format!("Alt+{}", ch as char)))
    }
}

fn ctrl_byte_for(ch: u8) -> Result<u8, String> {
    match ch {
        b'a'..=b'z' | b'A'..=b'Z' => Ok(ch.to_ascii_uppercase() & 0x1f),
        b'@' | b' ' => Ok(0x00),
        b'[' => Ok(0x1b),
        b'\\' => Ok(0x1c),
        b']' => Ok(0x1d),
        b'^' => Ok(0x1e),
        b'_' | b'/' => Ok(0x1f),
        b'?' => Ok(0x7f),
        _ => Err(format!(
            "Ctrl+{:?} has no standard ASCII control code",
            ch as char
        )),
    }
}

fn arrow_sequences(letter: u8, name: &str, mods: Modifiers) -> (Vec<Vec<u8>>, String) {
    let ch = letter as char;
    let seqs = if mods.any() {
        let m = mods.xterm_param();
        vec![format!("\x1b[1;{m}{ch}").into_bytes()]
    } else {
        vec![
            format!("\x1b[{ch}").into_bytes(),
            format!("\x1bO{ch}").into_bytes(),
        ]
    };
    (seqs, format!("{}{name}", mods.display_prefix()))
}

fn home_end_sequences(
    letter: u8,
    tilde_code: u8,
    name: &str,
    mods: Modifiers,
) -> (Vec<Vec<u8>>, String) {
    let ch = letter as char;
    let seqs = if mods.any() {
        let m = mods.xterm_param();
        vec![
            format!("\x1b[1;{m}{ch}").into_bytes(),
            format!("\x1b[{tilde_code};{m}~").into_bytes(),
        ]
    } else {
        vec![
            format!("\x1b[{ch}").into_bytes(),
            format!("\x1bO{ch}").into_bytes(),
            format!("\x1b[{tilde_code}~").into_bytes(),
        ]
    };
    (seqs, format!("{}{name}", mods.display_prefix()))
}

fn tilde_sequences(code: u8, name: &str, mods: Modifiers) -> (Vec<Vec<u8>>, String) {
    let seq = if mods.any() {
        let m = mods.xterm_param();
        format!("\x1b[{code};{m}~").into_bytes()
    } else {
        format!("\x1b[{code}~").into_bytes()
    };
    (vec![seq], format!("{}{name}", mods.display_prefix()))
}

fn f1_to_f4_sequences(
    ss3_letter: u8,
    tilde_code: u8,
    name: &str,
    mods: Modifiers,
) -> (Vec<Vec<u8>>, String) {
    let ch = ss3_letter as char;
    let seqs = if mods.any() {
        let m = mods.xterm_param();
        vec![
            format!("\x1b[1;{m}{ch}").into_bytes(),
            format!("\x1b[{tilde_code};{m}~").into_bytes(),
        ]
    } else {
        vec![
            format!("\x1bO{ch}").into_bytes(),
            format!("\x1b[{tilde_code}~").into_bytes(),
        ]
    };
    (seqs, format!("{}{name}", mods.display_prefix()))
}

fn parse_readline_escapes(input: &str) -> Result<Vec<u8>, String> {
    let bytes = input.as_bytes();
    let mut i = 0usize;
    let mut out = Vec::with_capacity(bytes.len());

    while i < bytes.len() {
        let mut ctrl = false;
        let mut meta = false;
        while i + 2 < bytes.len() && bytes[i] == b'\\' {
            if matches!(bytes[i + 1], b'C' | b'c') && bytes[i + 2] == b'-' {
                ctrl = true;
                i += 3;
            } else if matches!(bytes[i + 1], b'M' | b'm') && bytes[i + 2] == b'-' {
                meta = true;
                i += 3;
            } else {
                break;
            }
        }
        if (ctrl || meta) && i >= bytes.len() {
            return Err("incomplete \\C- or \\M- escape".to_string());
        }

        let mut ch = if bytes[i] == b'\\' {
            i += 1;
            if i >= bytes.len() {
                return Err("trailing backslash in key escape".to_string());
            }
            let esc = bytes[i];
            i += 1;
            match esc {
                b'e' | b'E' => 0x1b,
                b'\\' => b'\\',
                b'"' => b'"',
                b'\'' => b'\'',
                b'a' => 0x07,
                b'b' => 0x08,
                b'd' => 0x7f,
                b'f' => 0x0c,
                b'n' => b'\n',
                b'r' => b'\r',
                b't' => b'\t',
                b'v' => 0x0b,
                b'x' | b'X' => {
                    let start = i;
                    while i < bytes.len() && i - start < 2 && bytes[i].is_ascii_hexdigit() {
                        i += 1;
                    }
                    if i == start {
                        return Err("expected hex digits after \\x".to_string());
                    }
                    let hex_str = std::str::from_utf8(&bytes[start..i]).unwrap_or("");
                    u8::from_str_radix(hex_str, 16).map_err(|_| "invalid hex escape".to_string())?
                }
                b'0'..=b'7' => {
                    let start = i - 1;
                    while i < bytes.len() && i - start < 3 && matches!(bytes[i], b'0'..=b'7') {
                        i += 1;
                    }
                    let oct_str = std::str::from_utf8(&bytes[start..i]).unwrap_or("");
                    let val = u16::from_str_radix(oct_str, 8)
                        .map_err(|_| "invalid octal escape".to_string())?;
                    u8::try_from(val)
                        .map_err(|_| format!("octal escape \\{oct_str} out of u8 range"))?
                }
                b'C' | b'c' | b'M' | b'm' => {
                    return Err(format!("expected '-' after \\{}", esc as char));
                }
                other => {
                    return Err(format!("unrecognized escape '\\{}'", other as char));
                }
            }
        } else {
            let b = bytes[i];
            i += 1;
            b
        };

        if ctrl {
            ch = ctrl_byte_for(ch)?;
        }
        if meta {
            out.push(0x1b);
        }
        out.push(ch);
    }

    Ok(out)
}

fn validate_raw_sequence(bytes: &[u8]) -> Result<(), String> {
    if bytes.is_empty() {
        return Err("key sequence cannot be empty".to_string());
    }
    if matches!(bytes[0], b'\r' | b'\n') {
        return Err("Enter (\\r / \\n) is reserved for accept-line handling".to_string());
    }
    if (0x20..=0x7e).contains(&bytes[0]) {
        return Err(
            "key sequence cannot start with a bare printable character; add a modifier such as Alt+ or Ctrl+"
                .to_string(),
        );
    }
    if bytes == b"\x1b" {
        return Err(
            "bare Escape (\\e) is Readline's Meta/CSI prefix key and cannot be bound".to_string(),
        );
    }
    if bytes == b"\x18" {
        return Err(
            "bare Ctrl+X is a Readline chord prefix key; use a two-key chord such as \"Ctrl+X s\""
                .to_string(),
        );
    }
    if bytes == b"\x1b[" {
        return Err(
            "Alt+[ (\\e[) is the terminal CSI escape prefix and cannot be bound".to_string(),
        );
    }
    if bytes == b"\x1bO" {
        return Err(
            "Alt+Shift+O (\\eO) is the terminal SS3 escape prefix and cannot be bound".to_string(),
        );
    }
    Ok(())
}

fn format_raw_bytes_display(bytes: &[u8]) -> String {
    match bytes {
        b"\x1b[Z" => "Shift+Tab".to_string(),
        b"\t" => "Tab".to_string(),
        b"\x7f" => "Backspace".to_string(),
        b"\x00" => "Ctrl+Space".to_string(),
        b"\x1b\r" => "Alt+Enter".to_string(),
        b"\x1b " => "Alt+Space".to_string(),
        b"\x1b\t" => "Alt+Tab".to_string(),
        b"\x1b\x7f" => "Alt+Backspace".to_string(),
        [0x1b, c] if c.is_ascii_lowercase() => {
            format!("Alt+{}", (*c as char).to_ascii_uppercase())
        }
        [0x1b, c] if c.is_ascii_uppercase() => format!("Alt+Shift+{}", *c as char),
        [0x1b, c] if (0x21..=0x7e).contains(c) => format!("Alt+{}", *c as char),
        [0x1b, c] if (0x01..=0x1a).contains(c) => {
            format!("Ctrl+Alt+{}", (*c + b'A' - 1) as char)
        }
        [c] if (0x01..=0x1a).contains(c) => format!("Ctrl+{}", (*c + b'A' - 1) as char),
        _ => encode_rl_keyseq(bytes),
    }
}

/// Encode raw key bytes as a deterministic, NUL-safe GNU Readline keyseq string.
#[must_use]
pub fn encode_rl_keyseq(raw_bytes: &[u8]) -> String {
    let mut out = String::with_capacity(raw_bytes.len() * 2);
    for &b in raw_bytes {
        match b {
            0x00 => out.push_str("\\C-@"),
            0x1b => out.push_str("\\e"),
            b'\\' => out.push_str("\\\\"),
            b'"' => out.push_str("\\\""),
            b'\t' => out.push_str("\\t"),
            b'\r' => out.push_str("\\r"),
            b'\n' => out.push_str("\\n"),
            0x20..=0x7e => out.push(b as char),
            _ => {
                let _ = write!(out, "\\x{b:02x}");
            }
        }
    }
    out
}

type Occupied = HashMap<(KeymapId, Vec<u8>), BindingTarget>;

/// Bind a single raw byte to `target` in each of `keymaps` where no earlier binding holds it.
fn bind_where_vacant(
    bindings: &mut Vec<PlannedBinding>,
    occupied: &mut Occupied,
    keymaps: &[KeymapId],
    (byte, rl_keyseq, display): (u8, &str, &str),
    target: BindingTarget,
) {
    for &keymap in keymaps {
        if let std::collections::hash_map::Entry::Vacant(vacant) =
            occupied.entry((keymap, vec![byte]))
        {
            vacant.insert(target);
            bindings.push(PlannedBinding {
                keymap,
                seq: KeySeq {
                    raw_bytes: vec![byte],
                    rl_keyseq: rl_keyseq.to_string(),
                    display: display.to_string(),
                },
                target,
            });
        }
    }
}

/// Bind Tab to Readline completion where it is free, returning `true` if an action other than
/// `indent` (which completes whenever it does not indent) holds it in some insert keymap.
fn bind_tab_complete(bindings: &mut Vec<PlannedBinding>, occupied: &mut Occupied) -> bool {
    let claimed = KeymapId::INSERT_MAPS.iter().any(|&keymap| {
        occupied
            .get(&(keymap, vec![b'\t']))
            .is_some_and(|&t| t != BindingTarget::Action(KeyAction::Indent))
    });
    bind_where_vacant(
        bindings,
        occupied,
        KeymapId::INSERT_MAPS,
        (b'\t', "\\t", "Tab"),
        BindingTarget::TabComplete,
    );
    claimed
}

/// Resolve `[keybindings]` and `[features]` into a deduplicated Readline [`BindingPlan`].
#[must_use]
pub fn resolve_bindings(keybindings: &KeybindingsConfig, features: &FeaturesConfig) -> BindingPlan {
    let mut warnings = keybindings.warnings.clone();
    let mut bindings = Vec::new();
    let mut occupied: Occupied = HashMap::new();
    let mut reported_collisions: HashSet<(KeyAction, KeyAction, Vec<u8>)> = HashSet::new();

    for key in [(b'\r', "\\r", "Enter"), (b'\n', "\\n", "LineFeed")] {
        bind_where_vacant(
            &mut bindings,
            &mut occupied,
            KeymapId::ALL,
            key,
            BindingTarget::AcceptLine,
        );
    }

    for explicit_pass in [true, false] {
        for &action in KeyAction::ALL {
            if keybindings.is_explicit(action) != explicit_pass {
                continue;
            }
            if !action.is_enabled_by_features(features) {
                continue;
            }
            for seq in keybindings.bindings(action) {
                for &keymap in action.keymaps() {
                    let slot = (keymap, seq.raw_bytes.clone());
                    if let Some(&existing) = occupied.get(&slot) {
                        // An explicit binding may take Tab from `indent` quietly; Tab then completes.
                        let quiet = action == KeyAction::Indent && !explicit_pass;
                        if let BindingTarget::Action(winner) = existing
                            && winner != action
                            && !quiet
                            && reported_collisions.insert((winner, action, seq.raw_bytes.clone()))
                        {
                            let msg = if keybindings.is_explicit(winner) && !explicit_pass {
                                format!(
                                    "keybindings: {:?} is bound to explicit `{}`, overriding default `{}`",
                                    seq.display,
                                    winner.toml_key(),
                                    action.toml_key()
                                )
                            } else {
                                format!(
                                    "keybindings: {:?} is bound to both `{}` and `{}`; keeping `{}`",
                                    seq.display,
                                    winner.toml_key(),
                                    action.toml_key(),
                                    winner.toml_key()
                                )
                            };
                            warnings.push(msg);
                        }
                        continue;
                    }
                    occupied.insert(slot, BindingTarget::Action(action));
                    bindings.push(PlannedBinding {
                        keymap,
                        seq: seq.clone(),
                        target: BindingTarget::Action(action),
                    });
                }
            }
        }
    }

    let tab_claimed_by_user =
        features.tab_picker && bind_tab_complete(&mut bindings, &mut occupied);

    BindingPlan {
        bindings,
        tab_claimed_by_user,
        warnings,
    }
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    fn raw_set(seqs: &[KeySeq]) -> Vec<Vec<u8>> {
        seqs.iter().map(|s| s.raw_bytes.clone()).collect()
    }

    #[test]
    fn parse_key_spec_supports_modifiers_named_keys_and_terminal_expansions() {
        let right = parse_key_spec("Right").expect("Right");
        assert_eq!(
            raw_set(&right),
            vec![b"\x1b[C".to_vec(), b"\x1bOC".to_vec()]
        );
        assert_eq!(right[0].display, "Right");
        assert_eq!(right[0].rl_keyseq, "\\e[C");

        let end = parse_key_spec("End").expect("End");
        assert_eq!(
            raw_set(&end),
            vec![b"\x1b[F".to_vec(), b"\x1bOF".to_vec(), b"\x1b[4~".to_vec()]
        );

        let home = parse_key_spec("Home").expect("Home");
        assert_eq!(
            raw_set(&home),
            vec![b"\x1b[H".to_vec(), b"\x1bOH".to_vec(), b"\x1b[1~".to_vec()]
        );

        let ctrl_f = parse_key_spec("Ctrl+F").expect("Ctrl+F");
        assert_eq!(raw_set(&ctrl_f), vec![vec![0x06]]);
        assert_eq!(ctrl_f[0].display, "Ctrl+F");
        assert_eq!(ctrl_f[0].rl_keyseq, "\\x06");

        let c_r = parse_key_spec("C-r").expect("C-r");
        assert_eq!(raw_set(&c_r), vec![vec![0x12]]);
        assert_eq!(c_r[0].display, "Ctrl+R");

        // Alt+S / M-s maps to lowercase \x1bs; Alt+Shift+S maps to uppercase \x1bS.
        let alt_s = parse_key_spec("Alt+S").expect("Alt+S");
        assert_eq!(raw_set(&alt_s), vec![b"\x1bs".to_vec()]);
        assert_eq!(alt_s[0].display, "Alt+S");
        assert_eq!(alt_s[0].rl_keyseq, "\\es");

        let meta_s = parse_key_spec("M-s").expect("M-s");
        assert_eq!(raw_set(&meta_s), vec![b"\x1bs".to_vec()]);
        assert_eq!(meta_s[0].display, "Alt+S");

        let alt_shift_s = parse_key_spec("Alt+Shift+S").expect("Alt+Shift+S");
        assert_eq!(raw_set(&alt_shift_s), vec![b"\x1bS".to_vec()]);
        assert_eq!(alt_shift_s[0].display, "Alt+Shift+S");

        let ctrl_alt_x = parse_key_spec("Ctrl+Alt+X").expect("Ctrl+Alt+X");
        assert_eq!(raw_set(&ctrl_alt_x), vec![vec![0x1b, 0x18]]);
        assert_eq!(ctrl_alt_x[0].display, "Ctrl+Alt+X");

        let shift_tab = parse_key_spec("Shift+Tab").expect("Shift+Tab");
        assert_eq!(raw_set(&shift_tab), vec![b"\x1b[Z".to_vec()]);
        assert_eq!(shift_tab[0].display, "Shift+Tab");

        let backtab = parse_key_spec("BackTab").expect("BackTab");
        assert_eq!(raw_set(&backtab), vec![b"\x1b[Z".to_vec()]);

        let alt_right = parse_key_spec("Alt+Right").expect("Alt+Right");
        assert_eq!(raw_set(&alt_right), vec![b"\x1b[1;3C".to_vec()]);

        let ctrl_right = parse_key_spec("Ctrl+Right").expect("Ctrl+Right");
        assert_eq!(raw_set(&ctrl_right), vec![b"\x1b[1;5C".to_vec()]);

        let ctrl_shift_right = parse_key_spec("Ctrl+Shift+Right").expect("Ctrl+Shift+Right");
        assert_eq!(raw_set(&ctrl_shift_right), vec![b"\x1b[1;6C".to_vec()]);

        let ctrl_space = parse_key_spec("Ctrl+Space").expect("Ctrl+Space");
        assert_eq!(raw_set(&ctrl_space), vec![vec![0x00]]);
        assert_eq!(ctrl_space[0].rl_keyseq, "\\C-@");
        assert!(!ctrl_space[0].rl_keyseq.contains('\0'));

        let alt_enter = parse_key_spec("Alt+Enter").expect("Alt+Enter");
        assert_eq!(raw_set(&alt_enter), vec![b"\x1b\r".to_vec()]);

        let f1 = parse_key_spec("F1").expect("F1");
        assert_eq!(raw_set(&f1), vec![b"\x1bOP".to_vec(), b"\x1b[11~".to_vec()]);

        let f5 = parse_key_spec("F5").expect("F5");
        assert_eq!(raw_set(&f5), vec![b"\x1b[15~".to_vec()]);

        let alt_minus = parse_key_spec("Alt+-").expect("Alt+-");
        assert_eq!(raw_set(&alt_minus), vec![b"\x1b-".to_vec()]);
    }

    #[test]
    fn parse_key_spec_supports_chords_raw_readline_escapes_and_disable_forms() {
        let chord = parse_key_spec("Ctrl+X s").expect("Ctrl+X s");
        assert_eq!(raw_set(&chord), vec![b"\x18s".to_vec()]);
        assert_eq!(chord[0].display, "Ctrl+X s");
        assert_eq!(chord[0].rl_keyseq, "\\x18s");

        let chord_upper = parse_key_spec("Ctrl+X S").expect("Ctrl+X S");
        assert_eq!(raw_set(&chord_upper), vec![b"\x18S".to_vec()]);
        assert_eq!(chord_upper[0].display, "Ctrl+X S");

        let chord_ctrl = parse_key_spec("Ctrl+X Ctrl+R").expect("Ctrl+X Ctrl+R");
        assert_eq!(raw_set(&chord_ctrl), vec![vec![0x18, 0x12]]);
        assert_eq!(chord_ctrl[0].display, "Ctrl+X Ctrl+R");

        let raw_esc = parse_key_spec(r"\e[Z").expect(r"\e[Z");
        assert_eq!(raw_set(&raw_esc), vec![b"\x1b[Z".to_vec()]);
        assert_eq!(raw_esc[0].display, "Shift+Tab");

        let raw_ctrl = parse_key_spec(r"\C-x\C-e").expect(r"\C-x\C-e");
        assert_eq!(raw_set(&raw_ctrl), vec![vec![0x18, 0x05]]);

        let raw_meta = parse_key_spec(r"\M-g").expect(r"\M-g");
        assert_eq!(raw_set(&raw_meta), vec![b"\x1bg".to_vec()]);
        assert_eq!(raw_meta[0].display, "Alt+G");

        let raw_hex = parse_key_spec(r"\x1b[27;5;13~").expect("CSI-u");
        assert_eq!(raw_set(&raw_hex), vec![b"\x1b[27;5;13~".to_vec()]);

        // TOML basic-string decoded "\t" must bind Tab, not trim into "".
        let decoded_tab = parse_key_spec("\t").expect("decoded tab");
        assert_eq!(raw_set(&decoded_tab), vec![b"\t".to_vec()]);
        assert_eq!(decoded_tab[0].display, "Tab");

        for off in ["", "none", "NONE", "off", "disabled", "  off  "] {
            assert_eq!(parse_key_spec(off).expect(off), Vec::<KeySeq>::new());
        }
    }

    #[test]
    fn parse_key_spec_rejects_unsafe_printable_enter_and_prefix_keys() {
        for bad in [
            "s",
            "S",
            " ",
            "g s",
            "Shift+S",
            "Enter",
            "Return",
            "Ctrl+M",
            "Ctrl+J",
            "\r",
            "\n",
            r"\r",
            r"\n",
            "Escape",
            "Esc",
            "Ctrl+[",
            r"\e",
            "\x1b",
            "Ctrl+X",
            r"\C-x",
            "Alt+[",
            r"\e[",
            "Alt+Shift+O",
            r"\eO",
            "Ctrl+",
            "Alt+Bogus",
            r"\z",
        ] {
            let err = parse_key_spec(bad).expect_err(&format!(
                "expected {bad:?} to be rejected as unsafe or invalid"
            ));
            assert_ne!(err, "");
        }
    }

    #[test]
    fn default_bindings_give_tab_to_indent_and_leave_run_now_unbound() {
        let plan = resolve_bindings(&KeybindingsConfig::default(), &FeaturesConfig::default());
        let lookup = |map: KeymapId, raw: &[u8]| {
            plan.bindings
                .iter()
                .find(|b| b.keymap == map && b.seq.raw_bytes == raw)
                .map(|b| b.target)
        };
        assert!(!plan.tab_claimed_by_user);
        for &map in KeymapId::INSERT_MAPS {
            assert_eq!(
                lookup(map, b"\t"),
                Some(BindingTarget::Action(KeyAction::Indent))
            );
        }
        assert_eq!(lookup(KeymapId::ViCommand, b"\t"), None);
        assert!(
            !plan
                .bindings
                .iter()
                .any(|b| b.target == BindingTarget::Action(KeyAction::RunNow))
        );
    }

    #[test]
    fn resolve_bindings_default_matches_exact_stock_lumos_sequences_across_keymaps() {
        let kb = KeybindingsConfig::default();
        let features = FeaturesConfig::default();
        let plan = resolve_bindings(&kb, &features);

        assert!(plan.warnings.is_empty(), "warnings: {:?}", plan.warnings);
        assert!(!plan.tab_claimed_by_user);
        assert_eq!(plan.display_label(KeyAction::TypoFix), Some("Alt+X"));

        let lookup = |map: KeymapId, bytes: &[u8]| -> Option<BindingTarget> {
            plan.bindings
                .iter()
                .find(|b| b.keymap == map && b.seq.raw_bytes == bytes)
                .map(|b| b.target)
        };

        for map in [KeymapId::Emacs, KeymapId::ViInsert] {
            for seq in [
                b"\x1b[C".as_slice(),
                b"\x1bOC",
                b"\x06",
                b"\x1b[F",
                b"\x1bOF",
                b"\x1b[4~",
            ] {
                assert_eq!(
                    lookup(map, seq),
                    Some(BindingTarget::Action(KeyAction::AcceptSuggestion))
                );
            }
            for seq in [b"\x1bf".as_slice(), b"\x1b[1;3C", b"\x1b[1;5C"] {
                assert_eq!(
                    lookup(map, seq),
                    Some(BindingTarget::Action(KeyAction::AcceptWord))
                );
            }
            assert_eq!(
                lookup(map, b"\x1bn"),
                Some(BindingTarget::Action(KeyAction::FuzzyNext))
            );
            assert_eq!(
                lookup(map, b"\x1bp"),
                Some(BindingTarget::Action(KeyAction::FuzzyPrev))
            );
            assert_ne!(lookup(map, b"\t"), None);
            for seq in [b"\x1b[H".as_slice(), b"\x1bOH", b"\x1b[1~", b"\x01"] {
                assert_eq!(
                    lookup(map, seq),
                    Some(BindingTarget::Action(KeyAction::LineStart))
                );
            }
            assert_eq!(
                lookup(map, b"\x05"),
                Some(BindingTarget::Action(KeyAction::LineEnd))
            );
        }

        // In vi mode `Esc Enter` (the same bytes as Alt+Enter) must still leave insert mode and run.
        assert_eq!(
            lookup(KeymapId::Emacs, b"\x1b\r"),
            Some(BindingTarget::Action(KeyAction::InsertNewline))
        );
        assert_eq!(lookup(KeymapId::ViInsert, b"\x1b\r"), None);

        // Insert-only actions must not be bound in vi-command.
        assert_eq!(lookup(KeymapId::ViCommand, b"\x1b\r"), None);
        assert_eq!(lookup(KeymapId::ViCommand, b"\x01"), None);
        assert_eq!(lookup(KeymapId::ViCommand, b"\x05"), None);
        assert_eq!(lookup(KeymapId::ViCommand, b"\x06"), None);
        assert_eq!(lookup(KeymapId::ViCommand, b"\x1bn"), None);
        assert_eq!(lookup(KeymapId::ViCommand, b"\t"), None);

        for map in KeymapId::ALL.iter().copied() {
            for seq in [b"\x1b[A".as_slice(), b"\x1bOA"] {
                assert_eq!(
                    lookup(map, seq),
                    Some(BindingTarget::Action(KeyAction::HistoryUp))
                );
            }
            for seq in [b"\x1b[B".as_slice(), b"\x1bOB"] {
                assert_eq!(
                    lookup(map, seq),
                    Some(BindingTarget::Action(KeyAction::HistoryDown))
                );
            }
            assert_eq!(
                lookup(map, b"\x12"),
                Some(BindingTarget::Action(KeyAction::HistoryPicker))
            );
            assert_eq!(
                lookup(map, b"\x1b[Z"),
                Some(BindingTarget::Action(KeyAction::SubcommandTree))
            );
            assert_eq!(
                lookup(map, b"\x1bs"),
                Some(BindingTarget::Action(KeyAction::ToggleSudo))
            );
            assert_eq!(
                lookup(map, b"\x1be"),
                Some(BindingTarget::Action(KeyAction::ExpandLine))
            );
            assert_eq!(
                lookup(map, b"\x1bx"),
                Some(BindingTarget::Action(KeyAction::TypoFix))
            );
            for seq in [b"\r".as_slice(), b"\n"] {
                assert_eq!(lookup(map, seq), Some(BindingTarget::AcceptLine));
            }
        }
    }

    #[test]
    fn resolve_bindings_omits_disabled_features_and_handles_collisions_and_tab() {
        // 1. Disabled features omit their gated actions; Tab stays bound so it can indent lines.
        let features = FeaturesConfig {
            history_picker: false,
            subcommand_tree: false,
            sudo_toggle: false,
            typo_fix: false,
            fuzzy_suggest: false,
            tab_picker: false,
            ..FeaturesConfig::default()
        };

        let plan_gated = resolve_bindings(&KeybindingsConfig::default(), &features);
        assert_eq!(plan_gated.display_label(KeyAction::TypoFix), None);
        for b in &plan_gated.bindings {
            assert!(!matches!(
                b.target,
                BindingTarget::Action(
                    KeyAction::HistoryPicker
                        | KeyAction::SubcommandTree
                        | KeyAction::ToggleSudo
                        | KeyAction::TypoFix
                        | KeyAction::FuzzyNext
                        | KeyAction::FuzzyPrev
                )
            ));
        }

        for &map in KeymapId::INSERT_MAPS {
            assert!(plan_gated.bindings.iter().any(|b| b.keymap == map
                && b.seq.raw_bytes == b"\t"
                && b.target == BindingTarget::Action(KeyAction::Indent)));
        }

        // Moving `indent` elsewhere hands Tab back to completion; `run_now` adds a key, and Ctrl+J
        // keeps running the command.
        let kb_moved: KeybindingsConfig = toml::from_str(
            r#"
indent = "Alt+I"
run_now = "Alt+R"
"#,
        )
        .expect("parse keybindings");
        let plan_moved = resolve_bindings(&kb_moved, &FeaturesConfig::default());
        assert!(!plan_moved.tab_claimed_by_user);
        let lookup_moved = |map: KeymapId, raw: &[u8]| {
            plan_moved
                .bindings
                .iter()
                .find(|b| b.keymap == map && b.seq.raw_bytes == raw)
                .map(|b| b.target)
        };
        assert_eq!(
            lookup_moved(KeymapId::Emacs, b"\t"),
            Some(BindingTarget::TabComplete)
        );
        assert_eq!(
            lookup_moved(KeymapId::Emacs, b"\n"),
            Some(BindingTarget::AcceptLine)
        );
        assert_eq!(
            lookup_moved(KeymapId::Emacs, b"\x1bi"),
            Some(BindingTarget::Action(KeyAction::Indent))
        );
        assert_eq!(
            lookup_moved(KeymapId::ViCommand, b"\x1br"),
            Some(BindingTarget::Action(KeyAction::RunNow))
        );

        // 2. Explicit user binding wins over an earlier default binding and emits one deduplicated warning.
        let kb_override: KeybindingsConfig = toml::from_str(
            r#"
typo_fix = "Alt+S"
"#,
        )
        .expect("parse keybindings");
        let plan_override = resolve_bindings(&kb_override, &FeaturesConfig::default());
        assert_eq!(plan_override.warnings.len(), 1);
        assert!(plan_override.warnings[0].contains("typo_fix"));
        assert!(plan_override.warnings[0].contains("toggle_sudo"));
        for map in KeymapId::ALL.iter().copied() {
            let target = plan_override
                .bindings
                .iter()
                .find(|b| b.keymap == map && b.seq.raw_bytes == b"\x1bs")
                .map(|b| b.target);
            assert_eq!(target, Some(BindingTarget::Action(KeyAction::TypoFix)));
        }

        // 3. Explicit `accept_suggestion = "Tab"` claims `\t` cleanly while flagging `tab_claimed_by_user`.
        let kb_tab: KeybindingsConfig = toml::from_str(
            r#"
accept_suggestion = "Tab"
"#,
        )
        .expect("parse tab keybinding");
        let plan_tab = resolve_bindings(&kb_tab, &FeaturesConfig::default());
        assert_eq!(plan_tab.warnings, Vec::<String>::new());
        assert!(plan_tab.tab_claimed_by_user);
        for map in KeymapId::INSERT_MAPS.iter().copied() {
            let target = plan_tab
                .bindings
                .iter()
                .find(|b| b.keymap == map && b.seq.raw_bytes == b"\t")
                .map(|b| b.target);
            assert_eq!(
                target,
                Some(BindingTarget::Action(KeyAction::AcceptSuggestion))
            );
        }
    }

    #[test]
    fn keybindings_config_deserializes_disable_forms_and_falls_back_on_invalid_entries() {
        let kb: KeybindingsConfig = toml::from_str(
            r#"
accept_suggestion = ["Right", "Ctrl+Y", "Right"]
toggle_sudo = "none"
expand_line = false
history_picker = []
fuzzy_next = ""
typo_fix = "Alt+Bogus"
fuzzy_prev = 123
subcommand_tree = true
togle_sudo = "Alt+G"
"#,
        )
        .expect("permissive deserialization");

        // Deduplicated valid list (Right expands to 2 seqs + Ctrl+Y = 3 seqs).
        assert_eq!(kb.bindings(KeyAction::AcceptSuggestion).len(), 3);
        assert!(kb.is_explicit(KeyAction::AcceptSuggestion));

        // Disabled forms produce empty bindings and mark explicit.
        for disabled in [
            KeyAction::ToggleSudo,
            KeyAction::ExpandLine,
            KeyAction::HistoryPicker,
            KeyAction::FuzzyNext,
        ] {
            assert!(kb.bindings(disabled).is_empty(), "{disabled:?}");
            assert!(kb.is_explicit(disabled), "{disabled:?}");
        }

        // Invalid spec / wrong types fall back to defaults and record warnings.
        assert_eq!(
            kb.bindings(KeyAction::TypoFix),
            KeybindingsConfig::default().bindings(KeyAction::TypoFix)
        );
        assert!(!kb.is_explicit(KeyAction::TypoFix));
        assert_eq!(
            kb.bindings(KeyAction::FuzzyPrev),
            KeybindingsConfig::default().bindings(KeyAction::FuzzyPrev)
        );
        assert_eq!(
            kb.bindings(KeyAction::SubcommandTree),
            KeybindingsConfig::default().bindings(KeyAction::SubcommandTree)
        );
        assert_eq!(kb.warnings().len(), 4, "warnings: {:?}", kb.warnings());
    }
}
