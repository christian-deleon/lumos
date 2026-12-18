//! Recursive Bash command-line lexer producing syntax-highlight spans.

use std::ops::Range;

use super::{CommandKind, HighlightEnv, Span, Style};
use crate::shell::{
    ControlKind, HeredocDelimiter, find_matching_paren, heredoc_delimiter, is_bracket_byte,
    is_chain_keyword, is_env_assignment, is_escaped_at, is_glob, is_number,
    is_plain_subcommand_token, is_shell_keyword, is_url, is_wrapper_command,
    redirect_expects_target, resolve_alias_target, scan_ansi_c_quote, scan_double_quote,
    scan_operator_or_redirect, scan_single_quote, scan_standalone_quoted, scan_variable_ref,
    scan_word, skip_heredoc_bodies, unescape_backslashes, wrapper_flag_takes_value,
};

const MAX_NESTING_DEPTH: u8 = 8;

#[derive(Debug, Default)]
struct SegmentCmd {
    root: Option<String>,
    sub: Option<String>,
    done: bool,
    prev_was_bare_flag: bool,
    expect_redir_target: bool,
}

impl SegmentCmd {
    fn from_command(word: &str, alias_value: Option<&str>) -> Self {
        let resolved = resolve_alias_target(word, alias_value);
        match resolved.baked_subcommands.as_slice() {
            [] => Self {
                root: Some(resolved.resolved),
                sub: None,
                done: false,
                prev_was_bare_flag: false,
                expect_redir_target: false,
            },
            [sub1] => Self {
                root: Some(resolved.resolved),
                sub: Some(sub1.clone()),
                done: false,
                prev_was_bare_flag: false,
                expect_redir_target: false,
            },
            [sub1, ..] => Self {
                root: Some(resolved.resolved),
                sub: Some(sub1.clone()),
                done: true,
                prev_was_bare_flag: false,
                expect_redir_target: false,
            },
        }
    }
}

pub(super) struct Lexer<'a> {
    line: &'a str,
    cursor_byte: Option<usize>,
    env: &'a dyn HighlightEnv,
    pub(super) brackets: Vec<(usize, u8)>,
    pub(super) saw_case: bool,
    pub(super) spans: Vec<Span>,
}

impl<'a> Lexer<'a> {
    pub(super) fn new(
        line: &'a str,
        cursor_byte: Option<usize>,
        env: &'a dyn HighlightEnv,
    ) -> Self {
        Self {
            line,
            cursor_byte,
            env,
            brackets: Vec::new(),
            saw_case: false,
            spans: Vec::new(),
        }
    }

    pub(super) fn highlight_range(&mut self, range: Range<usize>, depth: u8) {
        if range.is_empty() {
            return;
        }
        if depth >= MAX_NESTING_DEPTH {
            self.spans.push(Span {
                range,
                style: Style::Plain,
            });
            return;
        }

        let bytes = self.line.as_bytes();
        let end = range.end;
        let mut pos = range.start;
        let mut expect_cmd = true;
        let mut active_wrapper: Option<&'a str> = None;
        let mut wrapper_expects_value = false;
        let mut seg_cmd = SegmentCmd::default();
        let mut pending_heredocs = Vec::new();

        while pos < end {
            let b = bytes[pos];

            if let Some(next) = self.emit_blanks_or_comment(pos, range.start, end) {
                pos = next;
                continue;
            }

            // Process substitution `<(...)` / `>(...)`.
            if matches!(b, b'<' | b'>') && pos + 1 < end && bytes[pos + 1] == b'(' {
                pos = self.emit_subst_block(pos, end, depth, true);
                expect_cmd = false;
                active_wrapper = None;
                wrapper_expects_value = false;
                continue;
            }

            if let Some((op_end, kind)) = scan_operator_or_redirect(bytes, pos, end) {
                if op_end - pos == 1 && is_bracket_byte(b) {
                    self.brackets.push((pos, b));
                }
                let style = match kind {
                    ControlKind::Operator | ControlKind::CloseParen => Style::Operator,
                    ControlKind::Redirect => Style::Redirect,
                };
                self.spans.push(Span {
                    range: pos..op_end,
                    style,
                });
                if kind == ControlKind::Redirect
                    && let Some(delim) = heredoc_delimiter(self.line, pos, op_end)
                {
                    pending_heredocs.push(delim);
                }
                if kind.resets_command() {
                    expect_cmd = true;
                    active_wrapper = None;
                    wrapper_expects_value = false;
                    seg_cmd = SegmentCmd::default();
                } else if kind == ControlKind::Redirect {
                    seg_cmd.prev_was_bare_flag = false;
                    seg_cmd.expect_redir_target = redirect_expects_target(&self.line[pos..op_end]);
                }
                pos = if b == b'\n' && !pending_heredocs.is_empty() {
                    self.emit_heredoc_bodies(op_end, end, &mut pending_heredocs)
                } else {
                    op_end
                };
                continue;
            }

            if let Some(q_end) = scan_standalone_quoted(bytes, pos, end) {
                self.emit_quoted_spans(pos..q_end, depth);
                seg_cmd.prev_was_bare_flag = false;
                seg_cmd.expect_redir_target = false;
                if expect_cmd && wrapper_expects_value {
                    wrapper_expects_value = false;
                } else {
                    expect_cmd = false;
                    active_wrapper = None;
                    wrapper_expects_value = false;
                }
                pos = q_end;
                continue;
            }

            let start = pos;
            pos = scan_word(bytes, start, end, Some(&mut self.brackets));
            if expect_cmd {
                self.highlight_command_position(
                    start..pos,
                    depth,
                    &mut expect_cmd,
                    &mut active_wrapper,
                    &mut wrapper_expects_value,
                    &mut seg_cmd,
                );
            } else {
                self.highlight_argument_position(start..pos, depth, &mut seg_cmd);
            }
        }
    }

    /// Emit a run of blanks, or a `#` comment up to the next newline, starting at `pos`.
    fn emit_blanks_or_comment(
        &mut self,
        pos: usize,
        range_start: usize,
        end: usize,
    ) -> Option<usize> {
        let bytes = self.line.as_bytes();
        let (span_end, style) = if matches!(bytes[pos], b' ' | b'\t') {
            let blanks = bytes[pos..end]
                .iter()
                .take_while(|&&b| matches!(b, b' ' | b'\t'))
                .count();
            (pos + blanks, Style::Plain)
        } else if bytes[pos] == b'#'
            && (pos == range_start
                || matches!(
                    bytes[pos - 1],
                    b' ' | b'\t' | b'\n' | b';' | b'|' | b'&' | b'('
                ))
        {
            let comment_end = self.line[pos..end].find('\n').map_or(end, |rel| pos + rel);
            (comment_end, Style::Comment)
        } else {
            return None;
        };
        self.spans.push(Span {
            range: pos..span_end,
            style,
        });
        Some(span_end)
    }

    /// Style the here-document bodies starting at `start` as string text and return where
    /// command text resumes.
    fn emit_heredoc_bodies(
        &mut self,
        start: usize,
        end: usize,
        pending: &mut Vec<HeredocDelimiter>,
    ) -> usize {
        let body_end = skip_heredoc_bodies(self.line, start, end, pending).unwrap_or(end);
        pending.clear();
        if body_end > start {
            self.spans.push(Span {
                range: start..body_end,
                style: Style::String,
            });
        }
        body_end
    }

    fn highlight_command_position(
        &mut self,
        range: Range<usize>,
        depth: u8,
        expect_cmd: &mut bool,
        active_wrapper: &mut Option<&'a str>,
        wrapper_expects_value: &mut bool,
        seg_cmd: &mut SegmentCmd,
    ) {
        let word = &self.line[range.clone()];
        if *wrapper_expects_value {
            *wrapper_expects_value = false;
            self.emit_arg_value_spans(range, depth);
            return;
        }

        if is_env_assignment(word) {
            if let Some(eq_rel) = word.find('=') {
                let eq_abs = range.start + eq_rel;
                self.spans.push(Span {
                    range: range.start..eq_abs,
                    style: Style::Variable,
                });
                self.spans.push(Span {
                    range: eq_abs..eq_abs + 1,
                    style: Style::Operator,
                });
                self.emit_arg_value_spans(eq_abs + 1..range.end, depth);
            }
            return;
        }

        if let Some(wrapper) = *active_wrapper
            && word.starts_with('-')
            && word.len() > 1
        {
            if !word.contains('=') && wrapper_flag_takes_value(wrapper, word) {
                *wrapper_expects_value = true;
            }
            self.emit_flag_spans(range, depth);
            return;
        }

        if is_wrapper_command(word) && self.env.is_valid_command(word) {
            *active_wrapper = Some(word);
            self.spans.push(Span {
                range,
                style: Style::Wrapper,
            });
            return;
        }

        *active_wrapper = None;
        if is_chain_keyword(word) {
            self.spans.push(Span {
                range,
                style: Style::Keyword,
            });
            *expect_cmd = true;
            *seg_cmd = SegmentCmd::default();
            return;
        }

        *expect_cmd = false;
        if is_shell_keyword(word) {
            if word == "case" {
                self.saw_case = true;
            }
            self.spans.push(Span {
                range,
                style: Style::Keyword,
            });
            return;
        }

        let style = self.classify_command_word(word, seg_cmd);
        self.spans.push(Span { range, style });
    }

    fn highlight_argument_position(
        &mut self,
        range: Range<usize>,
        depth: u8,
        seg_cmd: &mut SegmentCmd,
    ) {
        let word = &self.line[range.clone()];
        if seg_cmd.expect_redir_target {
            seg_cmd.expect_redir_target = false;
            seg_cmd.prev_was_bare_flag = false;
            self.emit_arg_value_spans(range, depth);
            return;
        }

        if word.starts_with('-') && word.len() > 1 {
            seg_cmd.prev_was_bare_flag = !word.contains('=');
            self.emit_flag_spans(range, depth);
            return;
        }

        let after_bare_flag = seg_cmd.prev_was_bare_flag;
        seg_cmd.prev_was_bare_flag = false;

        if !seg_cmd.done
            && is_plain_subcommand_token(word)
            && let Some(ref root) = seg_cmd.root
        {
            if seg_cmd.sub.is_none() {
                if self.env.is_subcommand(root, word) {
                    seg_cmd.sub = Some(word.to_string());
                    self.spans.push(Span {
                        range,
                        style: Style::Subcommand,
                    });
                    return;
                }
                if !after_bare_flag
                    && self.env.has_subcommand_vocabulary(root)
                    && !is_url(word)
                    && !is_glob(word)
                    && !is_number(word)
                    && self.env.classify_path(word).is_none()
                {
                    let actively_typing = self.cursor_byte == Some(range.end);
                    if !(actively_typing && self.env.is_subcommand_prefix(root, word)) {
                        seg_cmd.done = true;
                        self.spans.push(Span {
                            range,
                            style: Style::InvalidSubcommand,
                        });
                        return;
                    }
                }
            } else if let Some(ref sub) = seg_cmd.sub {
                if self.env.is_nested_subcommand(root, sub, word) {
                    seg_cmd.done = true;
                    self.spans.push(Span {
                        range,
                        style: Style::Subcommand,
                    });
                    return;
                }
                if !after_bare_flag
                    && self.env.has_nested_subcommand_vocabulary(root, sub)
                    && !is_url(word)
                    && !is_glob(word)
                    && !is_number(word)
                    && self.env.classify_path(word).is_none()
                {
                    let actively_typing = self.cursor_byte == Some(range.end);
                    if !(actively_typing && self.env.is_nested_subcommand_prefix(root, sub, word)) {
                        seg_cmd.done = true;
                        self.spans.push(Span {
                            range,
                            style: Style::InvalidSubcommand,
                        });
                        return;
                    }
                }
            }
        }

        self.emit_arg_value_spans(range, depth);
    }

    fn classify_command_word(&self, word: &str, seg_cmd: &mut SegmentCmd) -> Style {
        if word.contains('\\') {
            let unescaped = unescape_backslashes(word);
            return match self.env.classify_command(&unescaped) {
                // Backslash-escaping a command bypasses Bash aliases.
                CommandKind::Alias | CommandKind::External => {
                    *seg_cmd = SegmentCmd::from_command(&unescaped, None);
                    Style::ValidCommand
                }
                CommandKind::Builtin | CommandKind::Function => {
                    *seg_cmd = SegmentCmd::from_command(&unescaped, None);
                    Style::Builtin
                }
                CommandKind::Invalid => {
                    *seg_cmd = SegmentCmd::default();
                    Style::InvalidCommand
                }
            };
        }

        match self.env.classify_command(word) {
            CommandKind::Alias => {
                *seg_cmd = SegmentCmd::from_command(word, self.env.resolve_alias(word));
                Style::Alias
            }
            CommandKind::Builtin | CommandKind::Function => {
                *seg_cmd = SegmentCmd::from_command(word, None);
                Style::Builtin
            }
            CommandKind::External => {
                *seg_cmd = SegmentCmd::from_command(word, None);
                Style::ValidCommand
            }
            CommandKind::Invalid => {
                *seg_cmd = SegmentCmd::default();
                Style::InvalidCommand
            }
        }
    }

    fn emit_flag_spans(&mut self, range: Range<usize>, depth: u8) {
        let word = &self.line[range.clone()];
        if let Some(eq_rel) = word.find('=') {
            let eq_abs = range.start + eq_rel;
            self.spans.push(Span {
                range: range.start..eq_abs,
                style: Style::Flag,
            });
            self.spans.push(Span {
                range: eq_abs..eq_abs + 1,
                style: Style::Operator,
            });
            self.emit_arg_value_spans(eq_abs + 1..range.end, depth);
        } else {
            self.spans.push(Span {
                range,
                style: Style::Flag,
            });
        }
    }

    fn emit_arg_value_spans(&mut self, range: Range<usize>, depth: u8) {
        if range.is_empty() {
            return;
        }
        let bytes = self.line.as_bytes();
        let word = &self.line[range.clone()];

        if let Some(q_end) = scan_standalone_quoted(bytes, range.start, range.end)
            && q_end == range.end
        {
            self.emit_quoted_spans(range, depth);
            return;
        }

        if word.contains(['\'', '"', '$', '\\']) {
            self.emit_composite_word_spans(range, depth);
            return;
        }

        let style = self.classify_atomic_arg(word);
        self.spans.push(Span { range, style });
    }

    fn classify_atomic_arg(&self, word: &str) -> Style {
        if is_url(word) {
            return Style::Url;
        }
        if let Some(code) = self.env.classify_path(word) {
            return Style::Path(code);
        }
        if is_glob(word) {
            return Style::Glob;
        }
        if is_number(word) {
            return Style::Number;
        }
        Style::Plain
    }

    fn emit_composite_word_spans(&mut self, range: Range<usize>, depth: u8) {
        let bytes = self.line.as_bytes();
        let end = range.end;
        let mut pos = range.start;
        let mut plain_start = pos;

        while pos < end {
            let b = bytes[pos];
            if b == b'\\' {
                self.flush_span(&mut plain_start, pos, Style::Plain);
                let next_len = self.line[pos + 1..end]
                    .chars()
                    .next()
                    .map_or(0, char::len_utf8);
                let esc_end = pos + 1 + next_len;
                self.spans.push(Span {
                    range: pos..esc_end,
                    style: Style::StringEscape,
                });
                pos = esc_end;
                plain_start = pos;
                continue;
            }
            if b == b'\'' || b == b'"' || (b == b'$' && pos + 1 < end && bytes[pos + 1] == b'\'') {
                self.flush_span(&mut plain_start, pos, Style::Plain);
                let q_end = if b == b'\'' {
                    scan_single_quote(bytes, pos, end)
                } else if b == b'"' {
                    scan_double_quote(bytes, pos, end)
                } else {
                    scan_ansi_c_quote(bytes, pos, end)
                };
                self.emit_quoted_spans(pos..q_end, depth);
                pos = q_end;
                plain_start = pos;
                continue;
            }
            if b == b'$' && pos + 1 < end && bytes[pos + 1] == b'(' {
                self.flush_span(&mut plain_start, pos, Style::Plain);
                pos = self.emit_subst_block(pos, end, depth, false);
                plain_start = pos;
                continue;
            }
            if b == b'$'
                && let Some((var_end, is_error)) = scan_variable_ref(bytes, pos, end)
            {
                self.flush_span(&mut plain_start, pos, Style::Plain);
                self.emit_var_span(pos, var_end, is_error);
                pos = var_end;
                plain_start = pos;
                continue;
            }
            pos += 1;
        }

        self.flush_span(&mut plain_start, end, Style::Plain);
    }

    fn emit_subst_block(
        &mut self,
        pos: usize,
        end: usize,
        depth: u8,
        record_outer_brackets: bool,
    ) -> usize {
        let bytes = self.line.as_bytes();
        if let Some(close) = find_matching_paren(bytes, pos + 1, end) {
            if record_outer_brackets {
                self.brackets.push((pos + 1, b'('));
            }
            self.spans.push(Span {
                range: pos..pos + 2,
                style: Style::Operator,
            });
            self.highlight_range(pos + 2..close, depth + 1);
            if record_outer_brackets {
                self.brackets.push((close, b')'));
            }
            self.spans.push(Span {
                range: close..close + 1,
                style: Style::Operator,
            });
            close + 1
        } else {
            self.spans.push(Span {
                range: pos..pos + 1,
                style: Style::Operator,
            });
            self.spans.push(Span {
                range: pos + 1..pos + 2,
                style: Style::Error,
            });
            self.highlight_range(pos + 2..end, depth + 1);
            end
        }
    }

    fn emit_quoted_spans(&mut self, range: Range<usize>, depth: u8) {
        let bytes = self.line.as_bytes();
        let start = range.start;
        let end = range.end;
        if start >= end {
            return;
        }

        if bytes[start] == b'\'' {
            self.emit_single_quoted_spans(range);
        } else if bytes[start] == b'$' && start + 1 < end && bytes[start + 1] == b'\'' {
            self.emit_ansi_c_quoted_spans(range);
        } else {
            self.emit_double_quoted_spans(range, depth);
        }
    }

    fn emit_single_quoted_spans(&mut self, range: Range<usize>) {
        let bytes = self.line.as_bytes();
        let start = range.start;
        let end = range.end;
        let closed = end > start + 1 && bytes[end - 1] == b'\'';
        if closed {
            self.spans.push(Span {
                range,
                style: Style::String,
            });
        } else {
            self.spans.push(Span {
                range: start..start + 1,
                style: Style::Error,
            });
            if start + 1 < end {
                self.spans.push(Span {
                    range: start + 1..end,
                    style: Style::String,
                });
            }
        }
    }

    fn emit_ansi_c_quoted_spans(&mut self, range: Range<usize>) {
        let bytes = self.line.as_bytes();
        let start = range.start;
        let end = range.end;
        let closed =
            end > start + 2 && bytes[end - 1] == b'\'' && !is_escaped_at(bytes, start + 2, end - 1);
        let open_end = start + 2;
        self.spans.push(Span {
            range: start..open_end,
            style: if closed { Style::String } else { Style::Error },
        });
        let body_end = if closed { end - 1 } else { end };
        let mut i = open_end;
        let mut seg_start = i;
        while i < body_end {
            if bytes[i] == b'\\' && i + 1 < body_end {
                self.flush_span(&mut seg_start, i, Style::String);
                let next_len = self.line[i + 1..body_end]
                    .chars()
                    .next()
                    .map_or(0, char::len_utf8);
                let esc_end = i + 1 + next_len;
                self.spans.push(Span {
                    range: i..esc_end,
                    style: Style::StringEscape,
                });
                i = esc_end;
                seg_start = i;
            } else {
                i += 1;
            }
        }
        self.flush_span(&mut seg_start, body_end, Style::String);
        if closed {
            self.spans.push(Span {
                range: body_end..end,
                style: Style::String,
            });
        }
    }

    fn emit_double_quoted_spans(&mut self, range: Range<usize>, depth: u8) {
        let bytes = self.line.as_bytes();
        let start = range.start;
        let end = range.end;
        let closed =
            end > start + 1 && bytes[end - 1] == b'"' && !is_escaped_at(bytes, start + 1, end - 1);
        self.spans.push(Span {
            range: start..start + 1,
            style: if closed { Style::String } else { Style::Error },
        });

        let body_end = if closed { end - 1 } else { end };
        let mut i = start + 1;
        let mut str_start = i;

        while i < body_end {
            let b = bytes[i];
            if b == b'\\' && i + 1 < body_end {
                let next = bytes[i + 1];
                if matches!(next, b'"' | b'\\' | b'$' | b'`' | b'n' | b'r' | b't' | b'0') {
                    self.flush_span(&mut str_start, i, Style::String);
                    self.spans.push(Span {
                        range: i..i + 2,
                        style: Style::StringEscape,
                    });
                    i += 2;
                    str_start = i;
                    continue;
                }
                i += 2;
                continue;
            }
            if b == b'$' && i + 1 < body_end && bytes[i + 1] == b'(' {
                self.flush_span(&mut str_start, i, Style::String);
                i = self.emit_subst_block(i, body_end, depth, false);
                str_start = i;
                continue;
            }
            if b == b'$'
                && let Some((var_end, is_error)) = scan_variable_ref(bytes, i, body_end)
            {
                self.flush_span(&mut str_start, i, Style::String);
                self.emit_var_span(i, var_end, is_error);
                i = var_end;
                str_start = i;
                continue;
            }
            i += 1;
        }

        self.flush_span(&mut str_start, body_end, Style::String);
        if closed {
            self.spans.push(Span {
                range: body_end..end,
                style: Style::String,
            });
        }
    }

    fn flush_span(&mut self, start: &mut usize, cur: usize, style: Style) {
        if cur > *start {
            self.spans.push(Span {
                range: *start..cur,
                style,
            });
            *start = cur;
        }
    }

    fn emit_var_span(&mut self, start: usize, var_end: usize, is_error: bool) {
        if is_error {
            self.spans.push(Span {
                range: start..(start + 2).min(var_end),
                style: Style::Error,
            });
            if start + 2 < var_end {
                self.spans.push(Span {
                    range: start + 2..var_end,
                    style: Style::Variable,
                });
            }
        } else {
            self.spans.push(Span {
                range: start..var_end,
                style: Style::Variable,
            });
        }
    }
}
