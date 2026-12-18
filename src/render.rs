//! Synchronized ANSI screen frame composer layered over Readline's `rl_redisplay`.

use std::fmt::Write as _;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::config::ColorsConfig;
use crate::highlight::Span;

pub struct FrameParams<'a> {
    pub prompt_cols: usize,
    pub screen_width: usize,
    /// Terminal rows, when known: a frame taller than the screen is left to Readline, because
    /// its top rows have scrolled out of reach of relative cursor moves.
    pub screen_height: Option<usize>,
    pub line: &'a str,
    pub cursor_byte: usize,
    pub spans: &'a [Span],
    pub ghost: Option<&'a str>,
    pub colors: Option<&'a ColorsConfig>,
}

/// Key hints shown on the prompt row while the buffer spans several lines.
pub struct MultilineHint<'a> {
    /// Labels of the keys bound in the active keymap; an unbound action is left out of the hint.
    pub insert_newline: Option<&'a str>,
    pub indent: Option<&'a str>,
    /// Keys that move to the previous and next line.
    pub switch_lines: Option<(&'a str, &'a str)>,
    pub smart_enter: bool,
    /// SGR parameters for the hint text; `None` writes it uncolored.
    pub sgr: Option<&'a str>,
}

/// Readline prompt for a multi-line buffer: `original`, then `hint` on its last row, then a
/// newline, so Readline prints that row as prompt header and starts every buffer line at column 0.
/// Hints that would reach the last screen column are dropped from the end, so the row never wraps.
#[must_use]
pub fn multiline_prompt(
    original: &str,
    hint: Option<&MultilineHint<'_>>,
    screen_width: usize,
) -> String {
    let mut out = String::with_capacity(original.len() + 128);
    out.push_str(original);
    if let Some(hint) = hint {
        let budget = screen_width.saturating_sub(prompt_last_line_cols(original) + 2);
        let text = fit_hint_items(&multiline_hint_items(hint), budget);
        if !text.is_empty() {
            out.push(' ');
            match hint.sgr {
                Some(sgr) => {
                    let _ = write!(out, "\x01\x1b[{sgr}m\x02{text}\x01\x1b[0m\x02");
                }
                None => out.push_str(&text),
            }
        }
    }
    out.push('\n');
    out
}

fn multiline_hint_items(hint: &MultilineHint<'_>) -> Vec<String> {
    let mut items = vec!["[multi-line]".to_string()];
    if hint.smart_enter {
        items.push("Enter run when complete".to_string());
        items.push("Ctrl+J run now".to_string());
    } else {
        items.push("Enter run".to_string());
    }
    if let Some(key) = hint.insert_newline {
        items.push(format!("{key} new line"));
    }
    if let Some(key) = hint.indent {
        items.push(format!("{key} indent"));
    }
    if let Some((up, down)) = hint.switch_lines {
        items.push(format!("{up}/{down} switch lines"));
    }
    items
}

fn fit_hint_items(items: &[String], budget: usize) -> String {
    let mut text = String::new();
    for (idx, item) in items.iter().enumerate() {
        let sep = match idx {
            0 => "",
            1 => " ",
            _ => " · ",
        };
        if text.width() + sep.width() + item.width() > budget {
            break;
        }
        text.push_str(sep);
        text.push_str(item);
    }
    text
}

/// Visible column width of the last line of a Readline prompt (skipping `\x01..\x02`
/// ignore blocks and raw ANSI CSI/OSC sequences).
pub fn prompt_last_line_cols(prompt: &str) -> usize {
    let last_line = prompt.rsplit('\n').next().unwrap_or(prompt);
    let mut chars = last_line.chars().peekable();
    let mut in_ignore = false;
    let mut cols = 0usize;

    while let Some(ch) = chars.next() {
        match ch {
            '\x01' => in_ignore = true,
            '\x02' => in_ignore = false,
            _ if in_ignore => {}
            '\x1b' => match chars.peek().copied() {
                Some('[') => {
                    chars.next();
                    for c in chars.by_ref() {
                        if ('\x40'..='\x7e').contains(&c) {
                            break;
                        }
                    }
                }
                Some(']') => {
                    chars.next();
                    while let Some(c) = chars.next() {
                        if c == '\x07' {
                            break;
                        }
                        if c == '\x1b' && chars.peek() == Some(&'\\') {
                            chars.next();
                            break;
                        }
                    }
                }
                Some(_) => {
                    chars.next();
                }
                None => {}
            },
            c => cols += UnicodeWidthChar::width(c).unwrap_or(0),
        }
    }
    cols
}

/// Build a flicker-free `\x1b[?2026h...\x1b[?2026l` overpaint string assuming the physical
/// cursor starts at `cursor_byte` (where `rl_redisplay()` left it) and must return there.
pub fn compose_frame(params: &FrameParams<'_>) -> Option<String> {
    let width = params.screen_width;
    if width < 4
        || params.cursor_byte > params.line.len()
        || !params.line.is_char_boundary(params.cursor_byte)
        || params
            .line
            .chars()
            .any(|c| c != '\n' && is_terminal_control_char(c))
    {
        return None;
    }

    let start_col = params.prompt_cols % width;
    let layout = layout_rows(params.line, params.cursor_byte, start_col, width);
    let (point_row, point_col) = layout.point;
    let (end_row, end_col) = layout.end;
    if params.screen_height.is_some_and(|rows| end_row >= rows) {
        return None;
    }

    let at_end = params.cursor_byte == params.line.len();
    // At the end of a middle line the ghost fits in the rest of the cursor's row.
    let ghost_mid_buffer = !at_end && params.line[params.cursor_byte..].starts_with('\n');
    let ghost_col = if at_end { end_col } else { point_col };
    let ghost_sgr = params
        .colors
        .and_then(|c| c.ghost.as_deref())
        .unwrap_or("38;5;242");
    let ghost_rendered = if (at_end || ghost_mid_buffer)
        && ghost_col + 1 < width
        && let Some(raw_ghost) = params.ghost
        && !raw_ghost.is_empty()
        && !has_terminal_control_chars(raw_ghost)
    {
        truncate_ghost(raw_ghost, (width - 1) - ghost_col)
    } else {
        String::new()
    };

    let mut out = String::with_capacity(params.line.len() + ghost_rendered.len() + 96);
    out.push_str("\x1b[?2026h");

    if point_row > 0 {
        let _ = write!(out, "\x1b[{point_row}A");
    }
    out.push('\r');
    if start_col > 0 {
        let _ = write!(out, "\x1b[{start_col}C");
    }

    let mut newlines = layout.newline_after_wrap.into_iter();
    let mut active_sgr: Option<&str> = None;
    if params.spans.is_empty() {
        push_text_rows(&mut out, params.line, &mut newlines, None);
    } else {
        for span in params.spans {
            let want = span.style.sgr_with(params.colors);
            if want != active_sgr {
                match want {
                    Some(code) => {
                        let _ = write!(out, "\x1b[0;{code}m");
                    }
                    None => out.push_str("\x1b[0m"),
                }
                active_sgr = want;
            }
            let text = params.line.get(span.range.clone())?;
            push_text_rows(&mut out, text, &mut newlines, active_sgr);
        }
    }

    if !params.line.is_empty() && layout.ends_in_pending_wrap {
        out.push_str("\r\n");
    }

    if at_end && !ghost_rendered.is_empty() {
        let _ = write!(out, "\x1b[0;{ghost_sgr}m");
        out.push_str(&ghost_rendered);
        active_sgr = Some(ghost_sgr);
    }

    if active_sgr.is_some() {
        out.push_str("\x1b[0m");
    }
    out.push_str("\x1b[K");

    if end_row > point_row {
        let up = end_row - point_row;
        let _ = write!(out, "\x1b[{up}A");
    }
    let return_to_point = if point_col > 0 {
        format!("\r\x1b[{point_col}C")
    } else {
        "\r".to_string()
    };
    out.push_str(&return_to_point);
    if ghost_mid_buffer && !ghost_rendered.is_empty() {
        let _ = write!(out, "\x1b[0;{ghost_sgr}m{ghost_rendered}\x1b[0m");
        out.push_str(&return_to_point);
    }

    out.push_str("\x1b[?2026l");
    Some(out)
}

/// Screen positions of a buffer as Readline lays it out after the prompt.
struct RowLayout {
    point: (usize, usize),
    end: (usize, usize),
    /// For each `\n`, whether the terminal was holding a pending wrap when it was reached.
    newline_after_wrap: Vec<bool>,
    ends_in_pending_wrap: bool,
}

fn layout_rows(line: &str, cursor_byte: usize, start_col: usize, width: usize) -> RowLayout {
    let (mut row, mut col) = (0usize, start_col);
    let mut point = None;
    // VT100 xenl: after filling the last column the terminal holds the cursor on that row
    // until the next printable character, while Readline already counts the next row.
    let mut pending_wrap = false;
    let mut newline_after_wrap = Vec::new();

    for (byte_idx, ch) in line.char_indices() {
        if byte_idx == cursor_byte {
            point = Some((row, col));
        }
        if ch == '\n' {
            newline_after_wrap.push(pending_wrap);
            pending_wrap = false;
            row += 1;
            col = 0;
            continue;
        }
        let ch_w = UnicodeWidthChar::width(ch).unwrap_or(0);
        if col + ch_w > width {
            row += 1;
            col = 0;
        }
        col += ch_w;
        pending_wrap = col == width;
        if pending_wrap {
            row += 1;
            col = 0;
        }
    }
    RowLayout {
        point: point.unwrap_or((row, col)),
        end: (row, col),
        newline_after_wrap,
        ends_in_pending_wrap: pending_wrap,
    }
}

/// Write `text`, turning each newline into a cursor-down move (never a line feed, which could
/// scroll) after clearing stale ghost text from the rest of the row.
fn push_text_rows(
    out: &mut String,
    text: &str,
    newline_after_wrap: &mut impl Iterator<Item = bool>,
    active_sgr: Option<&str>,
) {
    for (idx, piece) in text.split('\n').enumerate() {
        if idx > 0 {
            if newline_after_wrap.next().unwrap_or(false) {
                out.push_str("\r\x1b[2B");
            } else {
                if active_sgr.is_some() {
                    out.push_str("\x1b[0m");
                }
                out.push_str("\x1b[K\r\x1b[1B");
                if let Some(code) = active_sgr {
                    let _ = write!(out, "\x1b[0;{code}m");
                }
            }
        }
        out.push_str(piece);
    }
}

/// Returns `true` for ASCII C0/DEL, 8-bit C1 controls, or Unicode bidirectional override/isolate codepoints.
pub fn is_terminal_control_char(ch: char) -> bool {
    let code = ch as u32;
    code < 0x20
        || code == 0x7f
        || (0x80..=0x9f).contains(&code)
        || matches!(
            ch,
            '\u{061C}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
        )
}

pub fn has_terminal_control_chars(text: &str) -> bool {
    text.chars().any(is_terminal_control_char)
}

/// Replace terminal control and bidirectional override characters with single-column visible glyphs (1-to-1 char map).
pub fn sanitize_for_terminal(text: &str) -> String {
    if !has_terminal_control_chars(text) {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '\n' => out.push('↵'),
            '\r' => out.push('␍'),
            '\t' => out.push('⇥'),
            '\x1b' => out.push('␛'),
            c if is_terminal_control_char(c) => out.push('·'),
            c => out.push(c),
        }
    }
    out
}

fn truncate_ghost(ghost: &str, max_cols: usize) -> String {
    if max_cols == 0 {
        return String::new();
    }
    let total_cols: usize = ghost
        .chars()
        .map(|c| UnicodeWidthChar::width(c).unwrap_or(0))
        .sum();
    if total_cols <= max_cols {
        return ghost.to_string();
    }
    if max_cols == 1 {
        return "…".to_string();
    }
    let budget = max_cols - 1;
    let mut used = 0usize;
    let mut out = String::with_capacity(max_cols + 4);
    for ch in ghost.chars() {
        let w = UnicodeWidthChar::width(ch).unwrap_or(0);
        if used + w > budget {
            break;
        }
        out.push(ch);
        used += w;
    }
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;
    use crate::highlight::{Span, Style};

    fn hint(insert_newline: Option<&str>, smart_enter: bool) -> MultilineHint<'_> {
        MultilineHint {
            insert_newline,
            indent: Some("Tab"),
            switch_lines: Some(("Up", "Down")),
            smart_enter,
            sgr: Some("2"),
        }
    }

    #[test]
    fn multiline_prompt_ends_the_prompt_row_with_hints_so_every_buffer_line_starts_at_column_0() {
        assert_eq!(
            multiline_prompt("PS> ", Some(&hint(Some("Alt+Enter"), false)), 120),
            "PS>  \x01\x1b[2m\x02[multi-line] Enter run · Alt+Enter new line · Tab indent · Up/Down switch lines\x01\x1b[0m\x02\n"
        );
        assert_eq!(
            multiline_prompt("PS> ", Some(&hint(None, true)), 120),
            "PS>  \x01\x1b[2m\x02[multi-line] Enter run when complete · Ctrl+J run now · Tab indent · Up/Down switch lines\x01\x1b[0m\x02\n"
        );
        let plain = MultilineHint {
            sgr: None,
            indent: None,
            switch_lines: Some(("Ctrl+P", "Ctrl+N")),
            ..hint(None, false)
        };
        assert_eq!(
            multiline_prompt("PS> ", Some(&plain), 120),
            "PS>  [multi-line] Enter run · Ctrl+P/Ctrl+N switch lines\n"
        );
    }

    #[test]
    fn multiline_prompt_without_hints_keeps_the_layout_and_any_prompt_header() {
        assert_eq!(multiline_prompt("PS> ", None, 80), "PS> \n");
        assert_eq!(
            multiline_prompt("\n~/src\n\x01\x1b[32m\x02❯\x01\x1b[0m\x02 ", None, 80),
            "\n~/src\n\x01\x1b[32m\x02❯\x01\x1b[0m\x02 \n"
        );
    }

    #[test]
    fn multiline_prompt_drops_trailing_hints_that_would_reach_the_last_column() {
        let h = MultilineHint {
            sgr: None,
            ..hint(Some("Alt+Enter"), false)
        };
        // "PS> " is 4 columns, plus 1 space: 30 columns leave 24 for hints before the last column.
        assert_eq!(
            multiline_prompt("PS> ", Some(&h), 30),
            "PS>  [multi-line] Enter run\n"
        );
        assert_eq!(
            multiline_prompt("PS> ", Some(&h), 18),
            "PS>  [multi-line]\n"
        );
        assert_eq!(multiline_prompt("PS> ", Some(&h), 10), "PS> \n");
    }

    #[test]
    fn prompt_cols_ignores_readline_markers_and_multiline_headers() {
        // Starship-style 2-line prompt with \x01...\x02 wrapped ANSI sequences.
        let prompt =
            "\x01\x1b[34m\x02~/projects/app\x01\x1b[0m\x02\n\x01\x1b[32m\x02❯\x01\x1b[0m\x02 ";
        assert_eq!(prompt_last_line_cols(prompt), 2);

        // Also handles raw CSI without \x01/\x02 markers.
        assert_eq!(prompt_last_line_cols("\x1b[1;32muser@host\x1b[0m$ "), 11);
    }

    #[test]
    fn compose_frame_caps_ghost_before_right_margin_so_viewport_never_scrolls() {
        let line = "kubectl get ";
        let spans = [Span {
            range: 0..line.len(),
            style: Style::ValidCommand,
        }];
        // Screen width = 20, prompt = 2 ("❯ "), line = 12 => end_col = 14.
        // Max ghost columns allowed = (20 - 1) - 14 = 5 columns ("no..." -> "node…").
        let frame = compose_frame(&FrameParams {
            prompt_cols: 2,
            screen_width: 20,
            screen_height: None,
            line,
            cursor_byte: line.len(),
            spans: &spans,
            ghost: Some("nodes -o wide"),
            colors: None,
        })
        .expect("frame");

        assert!(frame.starts_with("\x1b[?2026h"));
        assert!(frame.ends_with("\x1b[?2026l"));
        // Contains truncated 5-column ghost "node…" and never full "nodes -o wide".
        assert!(frame.contains("node…"));
        assert!(!frame.contains("nodes -o wide"));
        // Restores cursor to point_col = 14 on row 0.
        assert!(frame.contains("\r\x1b[14C\x1b[?2026l"));
    }

    #[test]
    fn compose_frame_handles_wrapped_typed_line_and_mid_line_cursor_return() {
        // Screen width = 10, prompt = 2, line = "echo hello world" (16 chars => total 18 cells => wraps across row 0 and row 1).
        // Cursor at byte 5 ("echo " => prompt 2 + 5 = col 7 on row 0).
        // End at prompt 2 + 16 = 18 => row 1, col 8.
        let line = "echo hello world";
        let spans = [Span {
            range: 0..line.len(),
            style: Style::Plain,
        }];
        let frame = compose_frame(&FrameParams {
            prompt_cols: 2,
            screen_width: 10,
            screen_height: None,
            line,
            cursor_byte: 5,
            spans: &spans,
            ghost: None,
            colors: None,
        })
        .expect("frame");

        // End is on row 1, cursor is on row 0 col 7 -> must move up 1 row (\x1b[1A) and right 7 cols (\r\x1b[7C).
        assert!(frame.ends_with("\x1b[1A\r\x1b[7C\x1b[?2026l"));
    }

    #[test]
    fn compose_frame_skips_tabs_and_other_control_characters() {
        let line = "echo a\tb";
        let spans = [Span {
            range: 0..line.len(),
            style: Style::Plain,
        }];
        assert_eq!(
            compose_frame(&FrameParams {
                prompt_cols: 2,
                screen_width: 80,
                screen_height: None,
                line,
                cursor_byte: line.len(),
                spans: &spans,
                ghost: None,
                colors: None,
            }),
            None
        );
    }

    fn plain_frame(line: &str, prompt_cols: usize, width: usize, cursor_byte: usize) -> String {
        let spans = [Span {
            range: 0..line.len(),
            style: Style::Plain,
        }];
        compose_frame(&FrameParams {
            prompt_cols,
            screen_width: width,
            screen_height: None,
            line,
            cursor_byte,
            spans: &spans,
            ghost: None,
            colors: None,
        })
        .expect("frame")
    }

    #[test]
    fn compose_frame_paints_each_logical_line_of_a_multiline_buffer_on_its_own_row() {
        // Readline starts every logical line after a newline at column 0, with no prompt.
        assert_eq!(
            plain_frame("echo a\nb", 2, 80, 8),
            "\x1b[?2026h\x1b[1A\r\x1b[2Cecho a\x1b[K\r\x1b[1Bb\x1b[K\r\x1b[1C\x1b[?2026l"
        );
        assert_eq!(
            plain_frame("echo a\nb", 2, 80, 3),
            "\x1b[?2026h\r\x1b[2Cecho a\x1b[K\r\x1b[1Bb\x1b[K\x1b[1A\r\x1b[5C\x1b[?2026l"
        );
        // A trailing newline leaves the cursor at column 0 of an empty last row.
        assert_eq!(
            plain_frame("ls\n", 2, 80, 3),
            "\x1b[?2026h\x1b[1A\r\x1b[2Cls\x1b[K\r\x1b[1B\x1b[K\r\x1b[?2026l"
        );
    }

    #[test]
    fn compose_frame_draws_a_ghost_at_the_end_of_a_middle_line_and_returns_to_the_cursor() {
        let line = "echo a\nb";
        let spans = [Span {
            range: 0..line.len(),
            style: Style::Plain,
        }];
        let frame = |cursor_byte: usize, ghost: &str| {
            compose_frame(&FrameParams {
                prompt_cols: 2,
                screen_width: 80,
                screen_height: None,
                line,
                cursor_byte,
                spans: &spans,
                ghost: Some(ghost),
                colors: None,
            })
            .expect("frame")
        };
        assert_eq!(
            frame(6, "bc"),
            "\x1b[?2026h\r\x1b[2Cecho a\x1b[K\r\x1b[1Bb\x1b[K\x1b[1A\r\x1b[8C\x1b[0;38;5;242mbc\x1b[0m\r\x1b[8C\x1b[?2026l"
        );
        // Mid-line, the ghost would cover the rest of the line, so it is not drawn.
        assert_eq!(frame(3, "bc"), plain_frame(line, 2, 80, 3));
    }

    #[test]
    fn compose_frame_skips_the_blank_row_readline_adds_when_a_line_fills_the_margin() {
        // "abcdefgh" fills columns 2..10 of a 10-column screen, so the terminal sits in
        // pending-wrap on row 0 and Readline puts the next logical line on row 2.
        assert_eq!(
            plain_frame("abcdefgh\nx", 2, 10, 10),
            "\x1b[?2026h\x1b[2A\r\x1b[2Cabcdefgh\r\x1b[2Bx\x1b[K\r\x1b[1C\x1b[?2026l"
        );
    }

    #[test]
    fn compose_frame_applies_custom_color_palette_overrides() {
        let colors = ColorsConfig {
            command: Some("38;2;137;180;250".to_string()),
            ghost: Some("38;5;245".to_string()),
            ..ColorsConfig::default()
        };
        let line = "git";
        let spans = [Span {
            range: 0..3,
            style: Style::ValidCommand,
        }];
        let frame = compose_frame(&FrameParams {
            prompt_cols: 2,
            screen_width: 40,
            screen_height: None,
            line,
            cursor_byte: 3,
            spans: &spans,
            ghost: Some(" status"),
            colors: Some(&colors),
        })
        .expect("frame");
        assert!(frame.contains("\x1b[0;38;2;137;180;250mgit"));
        assert!(frame.contains("\x1b[0;38;5;245m status"));
    }

    #[test]
    fn compose_frame_rejects_c1_and_bidi_controls_and_handles_invalid_span() {
        let c1_line = "echo \u{009b}31mred";
        let spans = [Span {
            range: 0..c1_line.len(),
            style: Style::Plain,
        }];
        assert_eq!(
            compose_frame(&FrameParams {
                prompt_cols: 2,
                screen_width: 80,
                screen_height: None,
                line: c1_line,
                cursor_byte: c1_line.len(),
                spans: &spans,
                ghost: None,
                colors: None,
            }),
            None
        );

        let bidi_ghost = " \u{202e}evil";
        let ok_line = "echo";
        let ok_spans = [Span {
            range: 0..ok_line.len(),
            style: Style::Plain,
        }];
        let frame = compose_frame(&FrameParams {
            prompt_cols: 2,
            screen_width: 80,
            screen_height: None,
            line: ok_line,
            cursor_byte: ok_line.len(),
            spans: &ok_spans,
            ghost: Some(bidi_ghost),
            colors: None,
        })
        .expect("frame");
        assert!(!frame.contains('\u{202e}'));

        let utf8_line = "echo \\é";
        let bad_spans = [
            Span {
                range: 0..5,
                style: Style::Plain,
            },
            Span {
                range: 5..7,
                style: Style::StringEscape,
            },
        ];
        assert_eq!(
            compose_frame(&FrameParams {
                prompt_cols: 2,
                screen_width: 80,
                screen_height: None,
                line: utf8_line,
                cursor_byte: utf8_line.len(),
                spans: &bad_spans,
                ghost: None,
                colors: None,
            }),
            None
        );
    }

    #[test]
    fn compose_frame_leaves_buffers_taller_than_the_screen_to_readline() {
        let line = "echo 1\necho 2\necho 3";
        let spans = [Span {
            range: 0..line.len(),
            style: Style::Plain,
        }];
        let params = |screen_height| FrameParams {
            prompt_cols: 2,
            screen_width: 80,
            screen_height,
            line,
            cursor_byte: line.len(),
            spans: &spans,
            ghost: None,
            colors: None,
        };
        assert!(compose_frame(&params(Some(3))).is_some());
        assert_eq!(compose_frame(&params(Some(2))), None);
    }
}
