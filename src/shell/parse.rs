//! Span-preserving structural parser for Bash command lines.

use std::ops::Range;

use super::scan::{
    ControlKind, HeredocDelimiter, find_matching_paren, heredoc_delimiter, is_chain_keyword,
    is_env_assignment, is_escaped_at, is_shell_keyword, is_wrapper_command,
    redirect_expects_target, scan_ansi_c_quote, scan_double_quote, scan_operator_or_redirect,
    scan_single_quote, scan_standalone_quoted, scan_word, skip_heredoc_bodies, unquote_word,
    wrapper_bypasses_aliases, wrapper_flag_takes_value,
};

/// A `NAME=VALUE` assignment preceding a command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnvAssignment {
    pub range: Range<usize>,
    pub name_range: Range<usize>,
    pub value_range: Range<usize>,
}

/// A wrapper command (`sudo`, `env`, `nice`, etc.) plus any flags and flag values attached to it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WrapperToken {
    pub range: Range<usize>,
    pub name: String,
    pub args: Vec<Range<usize>>,
}

/// A command-position word token with exact byte span and quoting/escape metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WordToken {
    pub range: Range<usize>,
    /// Unquoted/unescaped command text (for `\ls` -> `"ls"`, `'git'` -> `"git"`).
    pub text: String,
    /// True if the token contained quotes or backslash escapes (which bypasses Bash aliases).
    pub quoted_or_escaped: bool,
}

/// Structural classification of an argument-position token.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArgKind {
    /// Bare flag without an inline `=` value (e.g. `-n`, `--namespace`, `-la`).
    Flag,
    /// Flag with an inline value (e.g. `--namespace=prod`, `-o=yaml`).
    FlagWithValue,
    /// Redirection operator (`>`, `>>`, `2>&1`, etc.).
    Redirect,
    /// Word immediately following a redirection operator that expects a target (`> out.txt`).
    RedirectTarget,
    /// Quoted or partially quoted/escaped word.
    Quoted,
    /// Plain unquoted word (candidate for subcommands, paths, or positional arguments).
    Plain,
}

/// An argument-position token within a [`CommandSegment`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArgToken {
    pub range: Range<usize>,
    pub kind: ArgKind,
}

/// A single command stage separated by unquoted control operators or chain keywords.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandSegment {
    /// Byte span covering this segment (from first non-whitespace token or operator boundary to end).
    pub range: Range<usize>,
    /// Byte span of the operator (`|`, `&&`, `;`, ...) or chain keyword (`if`, `then`, ...) that
    /// preceded this segment, if any.
    pub preceding_operator: Option<Range<usize>>,
    /// Leading `NAME=VALUE` assignments before the command.
    pub env_assignments: Vec<EnvAssignment>,
    /// Leading wrapper commands (`sudo`, `env`, `nice`, `time`, ...) with their flags.
    pub wrappers: Vec<WrapperToken>,
    /// Non-chaining shell keyword (`fi`, `for`, `case`, `[[`, ...), if this segment starts with one.
    pub keyword: Option<Range<usize>>,
    /// The primary command token in this segment, if present.
    pub command: Option<WordToken>,
    /// All argument and redirect tokens following the command.
    pub args: Vec<ArgToken>,
    /// Byte spans of nested `$(...)`, `<(...)`, and `>(...)` substitutions encountered in this segment.
    pub substitutions: Vec<Range<usize>>,
}

impl CommandSegment {
    /// Return `true` if Bash alias expansion is bypassed for this segment's command
    /// (because it was quoted/escaped, or wrapped with `command` or `builtin`).
    #[must_use]
    pub fn bypasses_aliases(&self) -> bool {
        if self.command.as_ref().is_some_and(|c| c.quoted_or_escaped) {
            return true;
        }
        self.wrappers
            .iter()
            .any(|w| wrapper_bypasses_aliases(&w.name))
    }

    /// Return the raw slice for this segment in `line`.
    #[must_use]
    pub fn raw<'a>(&self, line: &'a str) -> &'a str {
        &line[self.range.clone()]
    }
}

/// Decomposed representation of a Bash command line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandLine {
    pub segments: Vec<CommandSegment>,
    /// Byte span of a trailing `# comment`, if present.
    pub comment_range: Option<Range<usize>>,
    /// True if any quote (`'`, `"`, `$'`) remained unclosed at the end of the line.
    pub unclosed_quote: bool,
    /// True if Bash would prompt for more input (`PS2`) before running this line: an unclosed
    /// quote, substitution, block, or here-document, or a trailing `|`, `&&`, `||`, or `\`.
    pub needs_continuation: bool,
}

impl CommandLine {
    /// Return the last segment, if any.
    #[must_use]
    pub fn last_segment(&self) -> Option<&CommandSegment> {
        self.segments.last()
    }

    /// Return the segment covering `cursor_byte` (or the segment immediately preceding `cursor_byte`
    /// when `cursor_byte` sits in trailing whitespace at the end of a segment).
    #[must_use]
    pub fn segment_at(&self, cursor_byte: usize) -> Option<&CommandSegment> {
        if let Some(comment) = &self.comment_range
            && cursor_byte >= comment.start
        {
            return None;
        }
        for seg in self.segments.iter().rev() {
            if cursor_byte >= seg.range.start {
                return Some(seg);
            }
        }
        self.segments.first()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Expecting {
    Command,
    WrapperArgValue,
    Argument,
    RedirectTarget { return_to_cmd: bool },
}

/// Compound command still waiting for its closing word or `)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Block {
    If,
    Loop,
    Case,
    Brace,
    Paren,
}

impl Block {
    fn opened_by(word: &str) -> Option<Self> {
        match word {
            "if" => Some(Self::If),
            "for" | "select" | "while" | "until" => Some(Self::Loop),
            "case" => Some(Self::Case),
            "{" => Some(Self::Brace),
            _ => None,
        }
    }

    fn closed_by(word: &str) -> Option<Self> {
        match word {
            "fi" => Some(Self::If),
            "done" => Some(Self::Loop),
            "esac" => Some(Self::Case),
            "}" => Some(Self::Brace),
            _ => None,
        }
    }
}

struct ParseState {
    segments: Vec<CommandSegment>,
    cur: CommandSegment,
    expecting: Expecting,
    unclosed_quote: bool,
    open_blocks: Vec<Block>,
    open_substitution: bool,
    /// Delimiters whose bodies have not been read yet; left set when a body is unterminated.
    pending_heredocs: Vec<HeredocDelimiter>,
    trailing_list_operator: bool,
}

impl ParseState {
    fn new() -> Self {
        Self {
            segments: Vec::new(),
            cur: new_segment(0, None),
            expecting: Expecting::Command,
            unclosed_quote: false,
            open_blocks: Vec::new(),
            open_substitution: false,
            pending_heredocs: Vec::new(),
            trailing_list_operator: false,
        }
    }

    fn track_reserved_word(&mut self, word: &str) {
        if let Some(block) = Block::opened_by(word) {
            self.open_blocks.push(block);
        } else if let Some(block) = Block::closed_by(word) {
            self.close_block(block);
        }
    }

    fn close_block(&mut self, block: Block) {
        if self.open_blocks.last() == Some(&block) {
            self.open_blocks.pop();
        }
    }

    /// End of the parenthesized group opened at `open` (`((`, `<(`, `>(`), or the line end when
    /// it is still open.
    fn paren_group_end(&mut self, bytes: &[u8], open: usize) -> usize {
        find_matching_paren(bytes, open, bytes.len()).map_or_else(
            || {
                self.open_substitution = true;
                bytes.len()
            },
            |close| close + 1,
        )
    }

    fn handle_control(&mut self, line: &str, range: Range<usize>, kind: ControlKind) -> usize {
        let op = &line[range.clone()];
        match kind {
            ControlKind::Operator if op == "\n" => {
                self.push_operator(range.clone());
                return self.skip_heredoc_bodies(line, range.end);
            }
            ControlKind::Operator => {
                self.trailing_list_operator = matches!(op, "|" | "||" | "&&" | "|&");
                if op == "(" {
                    self.open_blocks.push(Block::Paren);
                }
                self.push_operator(range.clone());
            }
            ControlKind::CloseParen => {
                self.close_block(Block::Paren);
                self.trailing_list_operator = false;
                self.cur.range.end = range.end;
            }
            ControlKind::Redirect => {
                self.trailing_list_operator = false;
                if let Some(delim) = heredoc_delimiter(line, range.start, range.end) {
                    self.pending_heredocs.push(delim);
                }
                self.cur.args.push(ArgToken {
                    range: range.clone(),
                    kind: ArgKind::Redirect,
                });
                self.cur.range.end = range.end;
                if redirect_expects_target(op) {
                    let return_to_cmd = matches!(self.expecting, Expecting::Command);
                    self.expecting = Expecting::RedirectTarget { return_to_cmd };
                }
            }
        }
        range.end
    }

    fn skip_heredoc_bodies(&mut self, line: &str, pos: usize) -> usize {
        if self.pending_heredocs.is_empty() {
            return pos;
        }
        match skip_heredoc_bodies(line, pos, line.len(), &self.pending_heredocs) {
            Some(body_end) => {
                self.pending_heredocs.clear();
                body_end
            }
            None => line.len(),
        }
    }

    fn push_operator(&mut self, op_range: Range<usize>) {
        let op_end = op_range.end;
        if segment_is_empty(&self.cur) {
            self.cur = new_segment(op_end, Some(op_range));
        } else {
            self.cur.range.end = self.cur.range.end.max(op_range.start);
            let finished = std::mem::replace(&mut self.cur, new_segment(op_end, Some(op_range)));
            self.segments.push(finished);
        }
        self.expecting = Expecting::Command;
    }

    fn handle_quoted(&mut self, line: &str, range: Range<usize>) {
        let end = range.end;
        match self.expecting {
            Expecting::RedirectTarget { return_to_cmd } => {
                self.cur.args.push(ArgToken {
                    range,
                    kind: ArgKind::RedirectTarget,
                });
                self.expecting = if return_to_cmd {
                    Expecting::Command
                } else {
                    Expecting::Argument
                };
            }
            Expecting::WrapperArgValue => {
                if let Some(w) = self.cur.wrappers.last_mut() {
                    w.args.push(range);
                }
                self.expecting = Expecting::Command;
            }
            Expecting::Command => {
                let raw = &line[range.clone()];
                self.cur.command = Some(WordToken {
                    range,
                    text: unquote_word(raw),
                    quoted_or_escaped: true,
                });
                self.expecting = Expecting::Argument;
            }
            Expecting::Argument => {
                self.cur.args.push(ArgToken {
                    range,
                    kind: ArgKind::Quoted,
                });
            }
        }
        self.cur.range.end = end;
    }

    fn handle_word(&mut self, line: &str, range: Range<usize>) {
        let word = &line[range.clone()];
        let quoted_or_escaped = word_is_quoted_or_escaped(word);
        let word_end = range.end;

        match self.expecting {
            Expecting::RedirectTarget { return_to_cmd } => {
                self.cur.args.push(ArgToken {
                    range,
                    kind: ArgKind::RedirectTarget,
                });
                self.expecting = if return_to_cmd {
                    Expecting::Command
                } else {
                    Expecting::Argument
                };
                self.cur.range.end = word_end;
                return;
            }
            Expecting::Argument => {
                self.cur.args.push(ArgToken {
                    range,
                    kind: classify_arg_kind(word, quoted_or_escaped),
                });
                self.cur.range.end = word_end;
                return;
            }
            Expecting::WrapperArgValue => {
                if let Some(w) = self.cur.wrappers.last_mut() {
                    w.args.push(range);
                }
                self.expecting = Expecting::Command;
                self.cur.range.end = word_end;
                return;
            }
            Expecting::Command => {}
        }

        if !quoted_or_escaped
            && is_env_assignment(word)
            && let Some(eq_rel) = word.find('=')
        {
            let eq_abs = range.start + eq_rel;
            if let Some(w) = self.cur.wrappers.last_mut()
                && matches!(w.name.as_str(), "sudo" | "env")
            {
                w.args.push(range);
            } else {
                self.cur.env_assignments.push(EnvAssignment {
                    range: range.clone(),
                    name_range: range.start..eq_abs,
                    value_range: eq_abs + 1..word_end,
                });
            }
            self.cur.range.end = word_end;
            return;
        }

        if let Some(w) = self.cur.wrappers.last_mut()
            && word.starts_with('-')
            && word.len() > 1
        {
            w.args.push(range);
            if word != "--" && !word.contains('=') && wrapper_flag_takes_value(&w.name, word) {
                self.expecting = Expecting::WrapperArgValue;
            }
            self.cur.range.end = word_end;
            return;
        }

        if !quoted_or_escaped && is_wrapper_command(word) {
            self.cur.wrappers.push(WrapperToken {
                range,
                name: word.to_string(),
                args: Vec::new(),
            });
            self.cur.range.end = word_end;
            return;
        }

        if !quoted_or_escaped && is_chain_keyword(word) {
            self.track_reserved_word(word);
            self.push_operator(range);
            return;
        }

        self.expecting = Expecting::Argument;
        if !quoted_or_escaped && is_shell_keyword(word) {
            self.track_reserved_word(word);
            self.cur.keyword = Some(range);
        } else {
            self.cur.command = Some(WordToken {
                range,
                text: if quoted_or_escaped {
                    unquote_word(word)
                } else {
                    word.to_string()
                },
                quoted_or_escaped,
            });
        }
        self.cur.range.end = word_end;
    }
}

/// Parse a Bash command line into span-preserving [`CommandSegment`]s.
///
/// Newlines separate commands like `;`, and here-document bodies are skipped entirely so their
/// text is never treated as commands or arguments.
#[must_use]
pub fn parse(line: &str) -> CommandLine {
    let bytes = line.as_bytes();
    let end = bytes.len();
    let mut pos = 0usize;
    let mut comment_range = None;
    let mut st = ParseState::new();

    while pos < end {
        let b = bytes[pos];
        if matches!(b, b' ' | b'\t' | b'\r') {
            pos += 1;
            continue;
        }
        if b == b'#'
            && (pos == 0
                || matches!(
                    bytes[pos - 1],
                    b' ' | b'\t' | b'\n' | b';' | b'|' | b'&' | b'('
                ))
        {
            if let Some(rel) = line[pos..].find('\n') {
                pos += rel;
                continue;
            }
            comment_range = Some(pos..end);
            break;
        }
        if b == b'('
            && pos + 1 < end
            && bytes[pos + 1] == b'('
            && st.expecting == Expecting::Command
        {
            // `(( ... ))` arithmetic: its `<<` and `<` are operators, not redirects.
            let tok_end = st.paren_group_end(bytes, pos);
            st.cur.keyword = Some(pos..tok_end);
            st.cur.range.end = tok_end;
            st.expecting = Expecting::Argument;
            st.trailing_list_operator = false;
            pos = tok_end;
            continue;
        }
        if matches!(b, b'<' | b'>') && pos + 1 < end && bytes[pos + 1] == b'(' {
            let tok_end = st.paren_group_end(bytes, pos + 1);
            st.cur.substitutions.push(pos..tok_end);
            st.cur.args.push(ArgToken {
                range: pos..tok_end,
                kind: ArgKind::Quoted,
            });
            st.cur.range.end = tok_end;
            st.expecting = Expecting::Argument;
            st.trailing_list_operator = false;
            pos = tok_end;
            continue;
        }
        if let Some((op_end, kind)) = scan_operator_or_redirect(bytes, pos, end) {
            pos = st.handle_control(line, pos..op_end, kind);
            continue;
        }
        st.trailing_list_operator = false;
        if let Some(q_end) = scan_standalone_quoted(bytes, pos, end) {
            if is_quote_unclosed(bytes, pos, q_end) {
                st.unclosed_quote = true;
            }
            st.handle_quoted(line, pos..q_end);
            pos = q_end;
            continue;
        }

        let start = pos;
        let word_end = scan_word(bytes, start, end, None);
        if word_has_unclosed_quote(bytes, start, word_end) {
            st.unclosed_quote = true;
        }
        if collect_substitutions(bytes, start, word_end, &mut st.cur.substitutions) {
            st.open_substitution = true;
        }
        st.handle_word(line, start..word_end);
        pos = word_end;
    }

    let trailing_limit = comment_range.as_ref().map_or(end, |c| c.start);
    let trailing_backslash = comment_range.is_none()
        && !st.unclosed_quote
        && st.pending_heredocs.is_empty()
        && is_escaped_at(bytes, 0, end);
    let needs_continuation = st.unclosed_quote
        || st.open_substitution
        || !st.open_blocks.is_empty()
        || !st.pending_heredocs.is_empty()
        || st.trailing_list_operator
        || trailing_backslash;

    if !segment_is_empty(&st.cur) || st.segments.is_empty() {
        st.cur.range.end = st.cur.range.end.max(trailing_limit);
        st.segments.push(st.cur);
    } else if st.cur.preceding_operator.is_some() {
        st.cur.range.end = trailing_limit;
        st.segments.push(st.cur);
    }

    CommandLine {
        segments: st.segments,
        comment_range,
        unclosed_quote: st.unclosed_quote,
        needs_continuation,
    }
}

fn classify_arg_kind(word: &str, quoted_or_escaped: bool) -> ArgKind {
    if !quoted_or_escaped && word.starts_with('-') && word.len() > 1 {
        if word.contains('=') {
            ArgKind::FlagWithValue
        } else {
            ArgKind::Flag
        }
    } else if quoted_or_escaped {
        ArgKind::Quoted
    } else {
        ArgKind::Plain
    }
}

fn new_segment(start: usize, preceding_operator: Option<Range<usize>>) -> CommandSegment {
    CommandSegment {
        range: start..start,
        preceding_operator,
        env_assignments: Vec::new(),
        wrappers: Vec::new(),
        keyword: None,
        command: None,
        args: Vec::new(),
        substitutions: Vec::new(),
    }
}

fn segment_is_empty(seg: &CommandSegment) -> bool {
    seg.env_assignments.is_empty()
        && seg.wrappers.is_empty()
        && seg.keyword.is_none()
        && seg.command.is_none()
        && seg.args.is_empty()
}

fn word_is_quoted_or_escaped(word: &str) -> bool {
    word.bytes().any(|b| matches!(b, b'\'' | b'"' | b'\\'))
}

fn is_quote_unclosed(bytes: &[u8], start: usize, end: usize) -> bool {
    if start >= end {
        return false;
    }
    if bytes[start] == b'\'' {
        end - start < 2 || bytes[end - 1] != b'\''
    } else if bytes[start] == b'"' {
        if end - start < 2 || bytes[end - 1] != b'"' {
            return true;
        }
        // Check that closing quote is not escaped.
        let mut bs = 0usize;
        let mut j = end - 1;
        while j > start + 1 && bytes[j - 1] == b'\\' {
            bs += 1;
            j -= 1;
        }
        bs % 2 == 1
    } else if bytes[start] == b'$' && start + 1 < end && bytes[start + 1] == b'\'' {
        if end - start < 3 || bytes[end - 1] != b'\'' {
            return true;
        }
        let mut bs = 0usize;
        let mut j = end - 1;
        while j > start + 2 && bytes[j - 1] == b'\\' {
            bs += 1;
            j -= 1;
        }
        bs % 2 == 1
    } else {
        false
    }
}

fn word_has_unclosed_quote(bytes: &[u8], start: usize, end: usize) -> bool {
    let mut i = start;
    while i < end {
        let b = bytes[i];
        if b == b'\\' {
            i = (i + 2).min(end);
            continue;
        }
        if b == b'\'' {
            let q_end = scan_single_quote(bytes, i, end);
            if is_quote_unclosed(bytes, i, q_end) {
                return true;
            }
            i = q_end;
            continue;
        }
        if b == b'"' {
            let q_end = scan_double_quote(bytes, i, end);
            if is_quote_unclosed(bytes, i, q_end) {
                return true;
            }
            i = q_end;
            continue;
        }
        if b == b'$' && i + 1 < end && bytes[i + 1] == b'\'' {
            let q_end = scan_ansi_c_quote(bytes, i, end);
            if is_quote_unclosed(bytes, i, q_end) {
                return true;
            }
            i = q_end;
            continue;
        }
        i += 1;
    }
    false
}

/// Record `$(...)` spans in the word, returning `true` if one is still open at `end`.
fn collect_substitutions(
    bytes: &[u8],
    start: usize,
    end: usize,
    out: &mut Vec<Range<usize>>,
) -> bool {
    let mut i = start;
    while i < end {
        let b = bytes[i];
        if b == b'\\' {
            i = (i + 2).min(end);
            continue;
        }
        if b == b'\'' {
            i = scan_single_quote(bytes, i, end);
            continue;
        }
        if b == b'$' && i + 1 < end && bytes[i + 1] == b'(' {
            if let Some(close) = find_matching_paren(bytes, i + 1, end) {
                out.push(i..close + 1);
                i = close + 1;
                continue;
            }
            out.push(i..end);
            return true;
        }
        i += 1;
    }
    false
}
