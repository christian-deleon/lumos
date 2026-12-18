//! Line-editing helpers: quick `sudo` toggle, alias reminders, and shell filename quoting.

use std::fmt::Write as _;

use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::render::is_terminal_control_char;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuoteContext {
    Unquoted,
    Single,
    Double,
    AnsiC,
}

/// Detect the active quote context and byte offset where the current completion token starts
/// (including any opening quote `'`, `"`, or `$'`).
pub fn detect_completion_token(prefix: &str) -> (QuoteContext, usize) {
    let bytes = prefix.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut ctx = QuoteContext::Unquoted;
    let mut token_start = 0usize;

    while i < len {
        let b = bytes[i];
        match ctx {
            QuoteContext::Unquoted => match b {
                b'\\' => {
                    let step = prefix[i + 1..].chars().next().map_or(0, char::len_utf8);
                    i += 1 + step;
                }
                b'$' if bytes.get(i + 1) == Some(&b'\'') => {
                    ctx = QuoteContext::AnsiC;
                    token_start = i;
                    i += 2;
                }
                b'\'' => {
                    ctx = QuoteContext::Single;
                    token_start = i;
                    i += 1;
                }
                b'"' => {
                    ctx = QuoteContext::Double;
                    token_start = i;
                    i += 1;
                }
                b' ' | b'\t' | b'\n' | b';' | b'&' | b'|' | b'(' | b')' | b'<' | b'>' | b'=' => {
                    i += 1;
                    token_start = i;
                }
                _ => {
                    let step = prefix[i..].chars().next().map_or(1, char::len_utf8);
                    i += step;
                }
            },
            QuoteContext::Single => {
                if b == b'\'' {
                    ctx = QuoteContext::Unquoted;
                }
                i += 1;
            }
            QuoteContext::Double => {
                if b == b'\\' {
                    let step = prefix[i + 1..].chars().next().map_or(0, char::len_utf8);
                    i += 1 + step;
                } else {
                    if b == b'"' {
                        ctx = QuoteContext::Unquoted;
                    }
                    i += 1;
                }
            }
            QuoteContext::AnsiC => {
                if b == b'\\' {
                    let step = prefix[i + 1..].chars().next().map_or(0, char::len_utf8);
                    i += 1 + step;
                } else {
                    if b == b'\'' {
                        ctx = QuoteContext::Unquoted;
                    }
                    i += 1;
                }
            }
        }
    }

    (ctx, token_start)
}

fn push_ansi_c_escaped(out: &mut String, ch: char) {
    match ch {
        '\n' => out.push_str(r"\n"),
        '\r' => out.push_str(r"\r"),
        '\t' => out.push_str(r"\t"),
        '\\' => out.push_str(r"\\"),
        '\'' => out.push_str(r"\'"),
        c if (c as u32) <= 0xff => {
            let _ = write!(out, "\\x{:02x}", c as u32);
        }
        c if (c as u32) <= 0xffff => {
            let _ = write!(out, "\\u{:04x}", c as u32);
        }
        c => {
            let _ = write!(out, "\\U{:08x}", c as u32);
        }
    }
}

fn push_ansi_c_run(
    out: &mut String,
    first: char,
    chars: &mut std::iter::Peekable<std::str::Chars<'_>>,
    prefix: &str,
    suffix: &str,
) {
    out.push_str(prefix);
    push_ansi_c_escaped(out, first);
    while let Some(&next) = chars.peek() {
        if is_terminal_control_char(next) {
            chars.next();
            push_ansi_c_escaped(out, next);
        } else {
            break;
        }
    }
    out.push_str(suffix);
}

/// Shell-quote `raw` for safe single-line insertion in `ctx` with zero raw control characters.
pub fn quote_filename_for_shell(raw: &str, ctx: QuoteContext, preserve_tilde: bool) -> String {
    let mut out = String::with_capacity(raw.len() + 8);
    let mut chars = raw.chars().peekable();
    let mut at_start = true;

    while let Some(ch) = chars.next() {
        match ctx {
            QuoteContext::Unquoted => {
                if at_start && ch == '~' {
                    if preserve_tilde && matches!(chars.peek(), None | Some('/')) {
                        out.push('~');
                    } else {
                        out.push_str(r"\~");
                    }
                } else if is_terminal_control_char(ch) {
                    push_ansi_c_run(&mut out, ch, &mut chars, "$'", "'");
                } else if matches!(
                    ch,
                    ' ' | '\t'
                        | '('
                        | ')'
                        | '['
                        | ']'
                        | '{'
                        | '}'
                        | '&'
                        | ';'
                        | '\''
                        | '"'
                        | '$'
                        | '`'
                        | '\\'
                        | '|'
                        | '*'
                        | '?'
                        | '<'
                        | '>'
                        | '!'
                        | '#'
                ) {
                    out.push('\\');
                    out.push(ch);
                } else {
                    out.push(ch);
                }
            }
            QuoteContext::Single => {
                if ch == '\'' {
                    out.push_str(r"'\''");
                } else if is_terminal_control_char(ch) {
                    push_ansi_c_run(&mut out, ch, &mut chars, "'$'", "''");
                } else {
                    out.push(ch);
                }
            }
            QuoteContext::Double => {
                if matches!(ch, '"' | '$' | '`' | '\\') {
                    out.push('\\');
                    out.push(ch);
                } else if ch == '!' {
                    out.push_str(r#""\!""#);
                } else if is_terminal_control_char(ch) {
                    push_ansi_c_run(&mut out, ch, &mut chars, "\"$'", "'\"");
                } else {
                    out.push(ch);
                }
            }
            QuoteContext::AnsiC => {
                if matches!(ch, '\\' | '\'') || is_terminal_control_char(ch) {
                    push_ansi_c_escaped(&mut out, ch);
                } else {
                    out.push(ch);
                }
            }
        }
        at_start = false;
    }

    out
}

/// Format a completed token replacement for `line[token_start..pt]`, preserving or closing open
/// quotes and appending `/` for directories or `' '` for finished non-directory completions
/// unless whitespace already follows the cursor.
pub fn format_completed_token(
    choice: &str,
    typed_token: &str,
    after_cursor: &str,
    ctx: QuoteContext,
    is_filename: bool,
    is_dir: bool,
) -> String {
    let append_space = !after_cursor.starts_with([' ', '\t']);
    if !is_filename && ctx == QuoteContext::Unquoted {
        let mut out = choice.to_string();
        if append_space && !choice.ends_with('/') && !choice.ends_with('=') {
            out.push(' ');
        }
        return out;
    }

    let preserve_tilde = ctx == QuoteContext::Unquoted
        && typed_token.starts_with('~')
        && (choice == "~" || choice.starts_with("~/"));
    let open = match ctx {
        QuoteContext::Unquoted => "",
        QuoteContext::Single => "'",
        QuoteContext::Double => "\"",
        QuoteContext::AnsiC => "$'",
    };
    let close = match ctx {
        QuoteContext::Unquoted => "",
        QuoteContext::Single | QuoteContext::AnsiC => "'",
        QuoteContext::Double => "\"",
    };

    let mut out = String::with_capacity(choice.len() + 8);
    out.push_str(open);
    out.push_str(&quote_filename_for_shell(choice, ctx, preserve_tilde));
    if is_dir {
        if !choice.ends_with('/') {
            out.push('/');
        }
    } else {
        out.push_str(close);
        if append_space && !choice.ends_with('/') && (is_filename || !choice.ends_with('=')) {
            out.push(' ');
        }
    }
    out
}

/// Toggle a leading `sudo ` prefix on `line` while keeping `cursor_byte` anchored to the
/// same character in the command.
pub fn toggle_sudo(line: &str, cursor_byte: usize) -> (String, usize) {
    let cursor = cursor_byte.min(line.len());
    let indent_len = line
        .bytes()
        .take_while(|b| matches!(b, b' ' | b'\t'))
        .count();
    let indent = &line[..indent_len];
    let rest = &line[indent_len..];

    if rest == "sudo" || rest.starts_with("sudo ") {
        let strip_len = if rest.starts_with("sudo ") { 5 } else { 4 };
        let updated = format!("{indent}{}", &rest[strip_len..]);
        let new_cursor = if cursor <= indent_len {
            cursor
        } else if cursor <= indent_len + strip_len {
            indent_len
        } else {
            cursor - strip_len
        };
        (updated, new_cursor)
    } else {
        let updated = format!("{indent}sudo {rest}");
        let new_cursor = if cursor < indent_len {
            cursor
        } else {
            cursor + 5
        };
        (updated, new_cursor)
    }
}

/// Direction of a cursor move between the logical lines of a multi-line buffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VerticalDir {
    Up,
    Down,
}

/// Byte offset `point` would move to on the adjacent logical line, keeping its display column
/// (clamped to that line's end), or `None` when there is no line in that direction.
pub fn vertical_move_target(buf: &str, point: usize, dir: VerticalDir) -> Option<usize> {
    let point = point.min(buf.len());
    let (start, end) = logical_line_bounds(buf, point);
    let col = UnicodeWidthStr::width(&buf[start..point]);
    let (target_start, target_end) = match dir {
        VerticalDir::Up if start > 0 => logical_line_bounds(buf, start - 1),
        VerticalDir::Down if end < buf.len() => logical_line_bounds(buf, end + 1),
        _ => return None,
    };
    let mut width = 0usize;
    for (idx, ch) in buf[target_start..target_end].char_indices() {
        width += UnicodeWidthChar::width(ch).unwrap_or(0);
        if width > col {
            return Some(target_start + idx);
        }
    }
    Some(target_end)
}

/// Start of the logical line containing `point`, or the buffer start when already there.
pub fn line_start_target(buf: &str, point: usize) -> usize {
    let point = point.min(buf.len());
    let (start, _) = logical_line_bounds(buf, point);
    if start == point { 0 } else { start }
}

/// End of the logical line containing `point`, or the buffer end when already there.
pub fn line_end_target(buf: &str, point: usize) -> usize {
    let point = point.min(buf.len());
    let (_, end) = logical_line_bounds(buf, point);
    if end == point { buf.len() } else { end }
}

const INDENT_WIDTH: usize = 2;

/// Spaces Tab inserts to reach the next indent level, when `point` sits in the leading blanks of a
/// line in a multi-line buffer; `None` leaves Tab to completion.
#[must_use]
pub fn indent_at(buf: &str, point: usize) -> Option<&'static str> {
    if !buf.contains('\n') || !buf.is_char_boundary(point.min(buf.len())) {
        return None;
    }
    let point = point.min(buf.len());
    let (start, _) = logical_line_bounds(buf, point);
    let mut col = 0;
    for b in buf[start..point].bytes() {
        col += match b {
            b' ' => 1,
            b'\t' => INDENT_WIDTH,
            _ => return None,
        };
    }
    Some(&"  "[..INDENT_WIDTH - col % INDENT_WIDTH])
}

fn logical_line_bounds(buf: &str, point: usize) -> (usize, usize) {
    let start = buf[..point].rfind('\n').map_or(0, |i| i + 1);
    let end = buf[point..].find('\n').map_or(buf.len(), |i| point + i);
    (start, end)
}

/// Check whether `line` begins with an expansion of any `(alias_name, alias_expansion)` pair
/// at a word boundary, returning the best (longest expansion, shortest alias name) reminder.
pub fn find_alias_tip<'a>(
    line: &str,
    aliases: &'a [(&'a str, &'a str)],
) -> Option<(&'a str, &'a str)> {
    let trimmed = line.trim_start();
    if trimmed.is_empty() {
        return None;
    }
    let first_word = trimmed.split_whitespace().next().unwrap_or("");

    let mut best: Option<(&'a str, &'a str)> = None;
    for &(name, exp) in aliases {
        let exp = exp.trim();
        if exp.is_empty() || name.len() >= exp.len() || name == first_word {
            continue;
        }
        let matches_boundary = trimmed == exp
            || (trimmed.starts_with(exp) && trimmed[exp.len()..].starts_with(char::is_whitespace));
        if !matches_boundary {
            continue;
        }
        let replace = match best {
            None => true,
            Some((best_name, best_exp)) => {
                exp.len() > best_exp.len()
                    || (exp.len() == best_exp.len() && name.len() < best_name.len())
            }
        };
        if replace {
            best = Some((name, exp));
        }
    }
    best
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn toggle_sudo_adds_and_removes_preserving_cursor_and_leading_indent() {
        assert_eq!(
            toggle_sudo("systemctl restart sshd", 10),
            ("sudo systemctl restart sshd".to_string(), 15)
        );
        assert_eq!(
            toggle_sudo("sudo systemctl restart sshd", 15),
            ("systemctl restart sshd".to_string(), 10)
        );
        // Cursor inside "sudo " clamps cleanly to start of command.
        assert_eq!(
            toggle_sudo("sudo apt update", 2),
            ("apt update".to_string(), 0)
        );
        // Empty line inserts "sudo " and places cursor after it.
        assert_eq!(toggle_sudo("", 0), ("sudo ".to_string(), 5));
        // Preserves leading space (HISTCONTROL=ignorespace).
        assert_eq!(
            toggle_sudo("  cat /etc/shadow", 6),
            ("  sudo cat /etc/shadow".to_string(), 11)
        );
        assert_eq!(
            toggle_sudo("  sudo cat /etc/shadow", 11),
            ("  cat /etc/shadow".to_string(), 6)
        );
    }

    #[test]
    fn alias_tip_prefers_longest_word_boundary_match_and_skips_self_expansions() {
        let aliases = [
            ("k", "kubectl"),
            ("kgp", "kubectl get pods"),
            ("ll", "eza -la --icons"),
            ("grep", "grep --color=auto"),
        ];

        assert_eq!(
            find_alias_tip("kubectl get pods -n kube-system", &aliases),
            Some(("kgp", "kubectl get pods"))
        );
        assert_eq!(
            find_alias_tip("kubectl describe pod x", &aliases),
            Some(("k", "kubectl"))
        );
        // Must respect word boundaries ("kubectllogs" does not start with "kubectl ").
        assert_eq!(find_alias_tip("kubectllogs foo", &aliases), None);
        // Never nag about self-wrapping flag aliases like alias grep='grep --color=auto'.
        assert_eq!(find_alias_tip("grep --color=auto foo file", &aliases), None);
    }

    #[test]
    fn quotes_completed_filenames_across_unquoted_single_double_and_control_chars() {
        assert_eq!(
            detect_completion_token("cat \"rep"),
            (QuoteContext::Double, 4)
        );
        assert_eq!(
            detect_completion_token("cat 'rep"),
            (QuoteContext::Single, 4)
        );
        assert_eq!(
            detect_completion_token("curl --out=/tmp/a"),
            (QuoteContext::Unquoted, 11)
        );
        assert_eq!(detect_completion_token("cat $'a"), (QuoteContext::AnsiC, 4));

        assert_eq!(
            format_completed_token(
                "rep$(touch x).txt",
                "\"rep",
                "",
                QuoteContext::Double,
                true,
                false
            ),
            "\"rep\\$(touch x).txt\" "
        );
        assert_eq!(
            format_completed_token("a'b.txt", "'a", "", QuoteContext::Single, true, false),
            "'a'\\''b.txt' "
        );
        assert_eq!(
            format_completed_token("a.txt\npwn", "a", "", QuoteContext::Unquoted, true, false),
            "a.txt$'\\n'pwn "
        );
        assert_eq!(
            format_completed_token("~/Docs", "~/D", "", QuoteContext::Unquoted, true, true),
            "~/Docs/"
        );
        assert_eq!(
            format_completed_token("~evil", "~", "", QuoteContext::Unquoted, true, false),
            "\\~evil "
        );
    }

    #[test]
    fn skips_trailing_space_when_whitespace_already_follows_cursor() {
        // Mid-line subcommand completion before an existing space must not double the space.
        assert_eq!(
            format_completed_token(
                "describe",
                "de",
                " pods -n kube-system",
                QuoteContext::Unquoted,
                false,
                false
            ),
            "describe"
        );
        // Tab character immediately after cursor also counts as existing whitespace.
        assert_eq!(
            format_completed_token(
                "describe",
                "de",
                "\tpods",
                QuoteContext::Unquoted,
                false,
                false
            ),
            "describe"
        );
        // Filename completion mid-line before an existing space (unquoted and quoted).
        assert_eq!(
            format_completed_token(
                "readme.md",
                "re",
                " -n",
                QuoteContext::Unquoted,
                true,
                false
            ),
            "readme.md"
        );
        assert_eq!(
            format_completed_token(
                "my file.txt",
                "\"my",
                " -n",
                QuoteContext::Double,
                true,
                false
            ),
            "\"my file.txt\""
        );
        // End of line or non-whitespace after cursor still appends a trailing space.
        assert_eq!(
            format_completed_token("describe", "de", "", QuoteContext::Unquoted, false, false),
            "describe "
        );
        assert_eq!(
            format_completed_token(
                "describe",
                "de",
                "pods",
                QuoteContext::Unquoted,
                false,
                false
            ),
            "describe "
        );
    }

    #[test]
    fn vertical_moves_keep_the_display_column_and_stop_at_the_outer_lines() {
        let buf = "echo one\n  two\nthree";
        assert_eq!(vertical_move_target(buf, 12, VerticalDir::Up), Some(3));
        assert_eq!(vertical_move_target(buf, 12, VerticalDir::Down), Some(18));
        assert_eq!(vertical_move_target(buf, 6, VerticalDir::Down), Some(14));
        assert_eq!(vertical_move_target(buf, 20, VerticalDir::Up), Some(14));
        assert_eq!(vertical_move_target(buf, 3, VerticalDir::Up), None);
        assert_eq!(vertical_move_target(buf, 18, VerticalDir::Down), None);
        assert_eq!(vertical_move_target("ls -la", 2, VerticalDir::Up), None);
        assert_eq!(vertical_move_target("ls -la", 2, VerticalDir::Down), None);

        assert_eq!(vertical_move_target("a\n\nb", 3, VerticalDir::Up), Some(2));
        assert_eq!(vertical_move_target("a\n\nb", 2, VerticalDir::Up), Some(0));

        let wide = "日本\nabcd";
        assert_eq!(vertical_move_target(wide, 3, VerticalDir::Down), Some(9));
        assert_eq!(vertical_move_target(wide, 10, VerticalDir::Up), Some(3));
        assert_eq!(vertical_move_target(wide, 9, VerticalDir::Up), Some(3));
    }

    #[test]
    fn tab_indents_only_in_the_leading_blanks_of_a_multiline_buffer_line() {
        assert_eq!(indent_at("for x in a; do\n", 15), Some("  "));
        assert_eq!(indent_at("for x in a; do\n  ", 17), Some("  "));
        assert_eq!(indent_at("for x in a; do\n ", 16), Some(" "));
        assert_eq!(indent_at("for x in a; do\n\tx", 16), Some("  "));
        assert_eq!(indent_at("for x in a; do\n  echo\ndone", 17), Some("  "));

        // After text on the line, or in a one-line buffer, Tab keeps completing.
        assert_eq!(indent_at("for x in a; do\n  ec", 19), None);
        assert_eq!(indent_at("", 0), None);
        assert_eq!(indent_at("  ", 2), None);
    }

    #[test]
    fn line_start_and_end_stay_on_the_current_line_then_jump_to_the_buffer_edges() {
        let buf = "echo one\n  two\nthree";
        assert_eq!(line_start_target(buf, 12), 9);
        assert_eq!(line_start_target(buf, 9), 0);
        assert_eq!(line_start_target(buf, 3), 0);
        assert_eq!(line_start_target(buf, 0), 0);
        assert_eq!(line_end_target(buf, 10), 14);
        assert_eq!(line_end_target(buf, 14), 20);
        assert_eq!(line_end_target(buf, 20), 20);
        assert_eq!(line_end_target(buf, 3), 8);
    }
}
