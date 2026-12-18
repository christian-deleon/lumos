//! Low-level byte scanners and lexical predicates for Bash command lines.

/// Control operator or redirect kind recognized by [`scan_operator_or_redirect`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ControlKind {
    /// Control operator that starts a new command segment (`|`, `|&`, `&&`, `||`, `;`, `;;`, `&`, `(`).
    Operator,
    /// Closing subshell parenthesis `)` (does not reset command position).
    CloseParen,
    /// I/O redirection (`>`, `>>`, `<`, `<<`, `<<<`, `2>&1`, `&>`, etc.).
    Redirect,
}

impl ControlKind {
    /// Whether this operator resets parsing to command position.
    #[must_use]
    pub const fn resets_command(self) -> bool {
        matches!(self, Self::Operator)
    }
}

/// Find the closing `)` matching the `(` at `open_paren`, respecting quotes and escapes.
#[must_use]
pub fn find_matching_paren(bytes: &[u8], open_paren: usize, end: usize) -> Option<usize> {
    let mut i = open_paren + 1;
    let mut paren_depth = 1usize;
    while i < end {
        let b = bytes[i];
        match b {
            b'\\' => i = (i + 2).min(end),
            b'\'' => i = scan_single_quote(bytes, i, end),
            b'"' => i = scan_double_quote(bytes, i, end),
            b'$' if i + 1 < end && bytes[i + 1] == b'\'' => {
                i = scan_ansi_c_quote(bytes, i, end);
            }
            b'(' => {
                paren_depth += 1;
                i += 1;
            }
            b')' => {
                paren_depth -= 1;
                if paren_depth == 0 {
                    return Some(i);
                }
                i += 1;
            }
            _ => i += 1,
        }
    }
    None
}

/// Return `true` if the byte at `idx` is preceded by an odd number of backslashes starting from `body_start`.
#[must_use]
pub fn is_escaped_at(bytes: &[u8], body_start: usize, idx: usize) -> bool {
    let mut backslashes = 0usize;
    let mut j = idx;
    while j > body_start && bytes[j - 1] == b'\\' {
        backslashes += 1;
        j -= 1;
    }
    backslashes % 2 == 1
}

/// Scan `$VAR`, `${...}`, or special shell variables (`$?`, `$1`, `$@`, etc.).
/// Returns `(end_byte, is_unclosed_brace_error)`.
#[must_use]
pub fn scan_variable_ref(bytes: &[u8], pos: usize, end: usize) -> Option<(usize, bool)> {
    if pos + 1 >= end || bytes[pos] != b'$' {
        return None;
    }
    let next = bytes[pos + 1];
    if next == b'{' {
        let mut i = pos + 2;
        let mut depth = 1usize;
        while i < end {
            match bytes[i] {
                b'\\' => i = (i + 2).min(end),
                b'{' => {
                    depth += 1;
                    i += 1;
                }
                b'}' => {
                    depth -= 1;
                    i += 1;
                    if depth == 0 {
                        return Some((i, false));
                    }
                }
                _ => i += 1,
            }
        }
        return Some((end, true));
    }
    if next.is_ascii_alphabetic() || next == b'_' {
        let mut i = pos + 2;
        while i < end && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
            i += 1;
        }
        return Some((i, false));
    }
    if next.is_ascii_digit() || matches!(next, b'?' | b'!' | b'$' | b'#' | b'@' | b'*' | b'-') {
        return Some((pos + 2, false));
    }
    None
}

/// Scan a shell control operator or redirection starting at `pos`.
#[must_use]
pub fn scan_operator_or_redirect(
    bytes: &[u8],
    pos: usize,
    end: usize,
) -> Option<(usize, ControlKind)> {
    let b = bytes[pos];

    // Numeric fd prefix directly preceding > or < (e.g. 2>&1, 2>/dev/null).
    if b.is_ascii_digit() {
        let mut d = pos;
        while d < end && bytes[d].is_ascii_digit() {
            d += 1;
        }
        if d < end && matches!(bytes[d], b'>' | b'<') {
            return Some((scan_redir_tail(bytes, d, end), ControlKind::Redirect));
        }
    }

    match b {
        b'|' => {
            if pos + 1 < end && matches!(bytes[pos + 1], b'|' | b'&') {
                Some((pos + 2, ControlKind::Operator))
            } else {
                Some((pos + 1, ControlKind::Operator))
            }
        }
        b'&' => {
            if pos + 1 < end && bytes[pos + 1] == b'&' {
                Some((pos + 2, ControlKind::Operator))
            } else if pos + 1 < end && bytes[pos + 1] == b'>' {
                Some((scan_redir_tail(bytes, pos + 1, end), ControlKind::Redirect))
            } else {
                Some((pos + 1, ControlKind::Operator))
            }
        }
        b';' => {
            if pos + 1 < end && bytes[pos + 1] == b';' {
                Some((pos + 2, ControlKind::Operator))
            } else {
                Some((pos + 1, ControlKind::Operator))
            }
        }
        b'\n' | b'(' => Some((pos + 1, ControlKind::Operator)),
        b')' => Some((pos + 1, ControlKind::CloseParen)),
        b'>' | b'<' => Some((scan_redir_tail(bytes, pos, end), ControlKind::Redirect)),
        _ => None,
    }
}

/// Return `true` if a redirect operator like `>` or `2>` expects a separate target word
/// (as opposed to self-contained fd duplication like `2>&1` or `>&-`).
#[must_use]
pub fn redirect_expects_target(op: &str) -> bool {
    // Fd-duplication forms like `2>&1`, `>&2`, `<&0`, `>&-` already contain their target.
    if let Some((_, rhs)) = op.split_once(">&").or_else(|| op.split_once("<&"))
        && !rhs.is_empty()
        && rhs.bytes().all(|b| b.is_ascii_digit() || b == b'-')
    {
        return false;
    }
    true
}

fn scan_redir_tail(bytes: &[u8], pos: usize, limit: usize) -> usize {
    let ch = bytes[pos];
    let mut end = pos + 1;
    if end < limit && bytes[end] == ch {
        end += 1;
        if ch == b'<' && end < limit && matches!(bytes[end], b'<' | b'-') {
            end += 1;
        }
    } else if end < limit && bytes[end] == b'&' {
        end += 1;
        while end < limit && (bytes[end].is_ascii_digit() || bytes[end] == b'-') {
            end += 1;
        }
    }
    end
}

/// Delimiter of a here-document opened by `<<` or `<<-`; its body starts on the next line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeredocDelimiter {
    pub word: String,
    pub strip_tabs: bool,
}

/// Read the here-document delimiter after the redirect token `line[op_start..op_end]`, or `None`
/// when that token is not `<<`/`<<-` (optionally fd-prefixed) or has no delimiter word yet.
#[must_use]
pub fn heredoc_delimiter(line: &str, op_start: usize, op_end: usize) -> Option<HeredocDelimiter> {
    let strip_tabs = match line[op_start..op_end].trim_start_matches(|c: char| c.is_ascii_digit()) {
        "<<" => false,
        "<<-" => true,
        _ => return None,
    };
    let bytes = line.as_bytes();
    let mut pos = op_end;
    while pos < bytes.len() && matches!(bytes[pos], b' ' | b'\t') {
        pos += 1;
    }
    let word_end = scan_word(bytes, pos, bytes.len(), None);
    let word: String = line[pos..word_end]
        .chars()
        .filter(|c| !matches!(c, '\'' | '"' | '\\'))
        .collect();
    (!word.is_empty()).then_some(HeredocDelimiter { word, strip_tabs })
}

/// Skip the here-document bodies that start at `start` (just after the newline ending their
/// command line), returning the offset after the last terminator line, or `None` when a body
/// runs to `end` without its terminator.
#[must_use]
pub fn skip_heredoc_bodies(
    line: &str,
    start: usize,
    end: usize,
    pending: &[HeredocDelimiter],
) -> Option<usize> {
    let mut pos = start;
    for delim in pending {
        loop {
            if pos >= end {
                return None;
            }
            let line_end = line[pos..end].find('\n').map_or(end, |i| pos + i);
            let text = &line[pos..line_end];
            let text = if delim.strip_tabs {
                text.trim_start_matches('\t')
            } else {
                text
            };
            let next = (line_end + 1).min(end);
            if text == delim.word {
                pos = next;
                break;
            }
            if line_end >= end {
                return None;
            }
            pos = next;
        }
    }
    Some(pos)
}

/// Scan a standalone single-, double-, or ANSI-C-quoted token that ends on a word break or `limit`.
#[must_use]
pub fn scan_standalone_quoted(bytes: &[u8], pos: usize, limit: usize) -> Option<usize> {
    let end = if bytes[pos] == b'\'' {
        scan_single_quote(bytes, pos, limit)
    } else if bytes[pos] == b'"' {
        scan_double_quote(bytes, pos, limit)
    } else if bytes[pos] == b'$' && pos + 1 < limit && bytes[pos + 1] == b'\'' {
        scan_ansi_c_quote(bytes, pos, limit)
    } else {
        return None;
    };

    if end == limit || is_word_break(bytes[end]) {
        Some(end)
    } else {
        None
    }
}

/// Scan a single-quoted string starting at `start` (pointing at `'`).
/// Returns the byte offset immediately after the closing `'`, or `limit` if unclosed.
#[must_use]
pub fn scan_single_quote(bytes: &[u8], start: usize, limit: usize) -> usize {
    let mut i = start + 1;
    while i < limit {
        if bytes[i] == b'\'' {
            return i + 1;
        }
        i += 1;
    }
    limit
}

/// Scan an ANSI-C quoted string starting at `start` (pointing at `$'`).
/// Returns the byte offset immediately after the closing `'`, or `limit` if unclosed.
#[must_use]
pub fn scan_ansi_c_quote(bytes: &[u8], start: usize, limit: usize) -> usize {
    let mut i = start + 2;
    while i < limit {
        if bytes[i] == b'\\' {
            i = (i + 2).min(limit);
            continue;
        }
        if bytes[i] == b'\'' {
            return i + 1;
        }
        i += 1;
    }
    limit
}

/// Scan a double-quoted string starting at `start` (pointing at `"`).
/// Returns the byte offset immediately after the closing `"`, or `limit` if unclosed.
#[must_use]
pub fn scan_double_quote(bytes: &[u8], start: usize, limit: usize) -> usize {
    let mut i = start + 1;
    while i < limit {
        if bytes[i] == b'\\' {
            i = (i + 2).min(limit);
            continue;
        }
        if bytes[i] == b'"' {
            return i + 1;
        }
        i += 1;
    }
    limit
}

/// Scan a shell word starting at `start` until a word break or `limit`, optionally recording
/// unquoted bracket positions into `brackets`.
#[must_use]
pub fn scan_word(
    bytes: &[u8],
    start: usize,
    limit: usize,
    mut brackets: Option<&mut Vec<(usize, u8)>>,
) -> usize {
    let mut i = start;
    while i < limit {
        let b = bytes[i];
        if is_word_break(b) {
            break;
        }
        if b == b'\\' {
            i = (i + 2).min(limit);
            continue;
        }
        if b == b'\'' {
            i = scan_single_quote(bytes, i, limit);
            continue;
        }
        if b == b'"' {
            i = scan_double_quote(bytes, i, limit);
            continue;
        }
        if b == b'$' && i + 1 < limit && bytes[i + 1] == b'\'' {
            i = scan_ansi_c_quote(bytes, i, limit);
            continue;
        }
        if b == b'$' && i + 1 < limit && bytes[i + 1] == b'(' {
            if let Some(close) = find_matching_paren(bytes, i + 1, limit) {
                i = close + 1;
                continue;
            }
            return limit;
        }
        if is_bracket_byte(b)
            && let Some(ref mut out) = brackets
        {
            out.push((i, b));
        }
        i += 1;
    }
    i
}

/// Strip single-level backslash escapes from `word` (e.g. `\ls` -> `ls`).
#[must_use]
pub fn unescape_backslashes(word: &str) -> String {
    let mut out = String::with_capacity(word.len());
    let mut chars = word.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            if let Some(next) = chars.next() {
                out.push(next);
            }
        } else {
            out.push(ch);
        }
    }
    out
}

/// Strip surrounding quotes and backslash escapes from a simple command word.
#[must_use]
pub fn unquote_word(word: &str) -> String {
    if word.len() >= 2
        && ((word.starts_with('\'') && word.ends_with('\''))
            || (word.starts_with('"') && word.ends_with('"')))
    {
        let inner = &word[1..word.len() - 1];
        if word.starts_with('"') {
            return unescape_backslashes(inner);
        }
        return inner.to_string();
    }
    if word.contains('\\') {
        return unescape_backslashes(word);
    }
    word.to_string()
}

/// Return `true` if `word` has the lexical shape of a plain subcommand token (no paths,
/// assignments, quotes, variables, globs, or parens).
#[must_use]
pub fn is_plain_subcommand_token(word: &str) -> bool {
    !word.is_empty() && !word.contains(['/', '=', '$', '\'', '"', '\\', '*', '?', '(', ')'])
}

/// Return `true` if `word` looks like a URL or `git@host:path` remote.
#[must_use]
pub fn is_url(word: &str) -> bool {
    const SCHEMES: [&str; 9] = [
        "https://", "http://", "oci://", "ssh://", "s3://", "ftp://", "ws://", "wss://", "file://",
    ];
    if SCHEMES
        .iter()
        .any(|s| word.starts_with(s) && word.len() > s.len())
    {
        return true;
    }
    if let Some(rest) = word.strip_prefix("git@")
        && let Some((host, path)) = rest.split_once(':')
    {
        return !host.is_empty() && !path.is_empty();
    }
    false
}

/// Return `true` if `word` contains glob wildcards `*` or `?`.
#[must_use]
pub fn is_glob(word: &str) -> bool {
    word.contains('*') || word.contains('?')
}

/// Return `true` if `word` is an integer, decimal, hex (`0x..`), or octal (`0o..`) literal.
#[must_use]
pub fn is_number(word: &str) -> bool {
    if word.is_empty() {
        return false;
    }
    if let Some(hex) = word.strip_prefix("0x").or_else(|| word.strip_prefix("0X")) {
        return !hex.is_empty() && hex.bytes().all(|b| b.is_ascii_hexdigit());
    }
    if let Some(oct) = word.strip_prefix("0o").or_else(|| word.strip_prefix("0O")) {
        return !oct.is_empty() && oct.bytes().all(|b| matches!(b, b'0'..=b'7'));
    }
    let digits = word.strip_prefix('+').unwrap_or(word);
    if digits.is_empty() {
        return false;
    }
    let mut saw_digit = false;
    let mut saw_dot = false;
    for b in digits.bytes() {
        if b.is_ascii_digit() {
            saw_digit = true;
        } else if b == b'.' && !saw_dot {
            saw_dot = true;
        } else {
            return false;
        }
    }
    saw_digit
}

/// Return `true` for bytes that terminate an unquoted shell word.
#[must_use]
pub const fn is_word_break(b: u8) -> bool {
    matches!(
        b,
        b' ' | b'\t' | b'\n' | b'|' | b'&' | b';' | b'(' | b')' | b'<' | b'>'
    )
}

/// Return `true` for bracket characters tracked for cursor matching.
#[must_use]
pub const fn is_bracket_byte(b: u8) -> bool {
    matches!(b, b'(' | b')' | b'[' | b']' | b'{' | b'}')
}

/// Return `true` if `word` is a valid POSIX/Bash `NAME=VALUE` environment assignment.
#[must_use]
pub fn is_env_assignment(word: &str) -> bool {
    let Some((name, _)) = word.split_once('=') else {
        return false;
    };
    let mut bytes = name.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == b'_')
        && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// Return `true` for wrapper commands that execute a following command word.
#[must_use]
pub fn is_wrapper_command(word: &str) -> bool {
    matches!(
        word,
        "sudo" | "command" | "builtin" | "exec" | "env" | "nohup" | "time" | "nice"
    )
}

/// Return `true` if `flag` on `wrapper` consumes the following word as its option value
/// (for example `sudo -u root`, `sudo -g wheel`, `env -u FOO`, `env -C /tmp`, `nice -n 10`).
#[must_use]
pub fn wrapper_flag_takes_value(wrapper: &str, flag: &str) -> bool {
    match wrapper {
        "sudo" => matches!(
            flag,
            "-u" | "--user"
                | "-g"
                | "--group"
                | "-C"
                | "--close-from"
                | "-D"
                | "--chdir"
                | "-h"
                | "--host"
                | "-p"
                | "--prompt"
                | "-r"
                | "--role"
                | "-t"
                | "--type"
                | "-T"
                | "--command-timeout"
                | "-U"
                | "--other-user"
        ),
        "env" => matches!(
            flag,
            "-u" | "--unset" | "-C" | "--chdir" | "-S" | "--split-string"
        ),
        "nice" => matches!(flag, "-n" | "--adjustment"),
        "exec" => flag == "-a",
        _ => false,
    }
}

/// Return `true` for wrapper commands that explicitly bypass Bash alias expansion.
#[must_use]
pub fn wrapper_bypasses_aliases(word: &str) -> bool {
    matches!(word, "command" | "builtin")
}

/// Return `true` for Bash keywords that introduce a new command position immediately after them.
#[must_use]
pub fn is_chain_keyword(word: &str) -> bool {
    matches!(
        word,
        "if" | "elif" | "else" | "then" | "while" | "until" | "do" | "!" | "{"
    )
}

/// Return `true` for non-chaining Bash reserved words.
#[must_use]
pub fn is_shell_keyword(word: &str) -> bool {
    matches!(
        word,
        "fi" | "for" | "in" | "done" | "case" | "esac" | "select" | "function" | "[[" | "]]" | "}"
    )
}
