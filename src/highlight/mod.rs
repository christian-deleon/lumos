//! Bash command-line lexer, `LS_COLORS` path classifier, and bracket matcher.

mod brackets;
mod lexer;
mod ls_colors;

use std::ops::Range;

use crate::config::ColorsConfig;

use brackets::{analyze_brackets, find_matching_pair, merge_adjacent, overlay_single_byte};
use lexer::Lexer;
pub use ls_colors::{LsColors, is_slow_fs_path};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Style {
    Plain,
    ValidCommand,
    Builtin,
    Alias,
    Wrapper,
    Keyword,
    Subcommand,
    InvalidSubcommand,
    InvalidCommand,
    Error,
    String,
    StringEscape,
    Flag,
    Operator,
    Redirect,
    Variable,
    Number,
    Glob,
    Url,
    Comment,
    MatchingBracket,
    Path(String),
}

impl Style {
    pub fn sgr(&self) -> Option<&str> {
        match self {
            Self::Plain => None,
            Self::ValidCommand => Some("32"),
            Self::Builtin => Some("92"),
            Self::Alias => Some("1;36"),
            Self::Wrapper => Some("1;32"),
            Self::Keyword => Some("1;35"),
            Self::Subcommand => Some("94"),
            Self::InvalidSubcommand => Some("4;33"),
            Self::InvalidCommand => Some("1;31"),
            Self::Error => Some("1;91"),
            Self::String => Some("33"),
            Self::StringEscape | Self::MatchingBracket => Some("1;93"),
            Self::Flag => Some("36"),
            Self::Operator => Some("35"),
            Self::Redirect => Some("93"),
            Self::Variable => Some("95"),
            Self::Number => Some("96"),
            Self::Glob => Some("1;95"),
            Self::Url => Some("4;94"),
            Self::Comment => Some("38;5;242"),
            Self::Path(code) => Some(code.as_str()),
        }
    }

    /// Resolve the SGR code using user overrides from `colors`, falling back to built-in defaults.
    pub fn sgr_with<'a>(&'a self, colors: Option<&'a ColorsConfig>) -> Option<&'a str> {
        let Some(c) = colors else {
            return self.sgr();
        };
        match self {
            Self::Plain => c.plain.as_deref(),
            Self::ValidCommand => c.command.as_deref(),
            Self::Builtin => c.builtin.as_deref(),
            Self::Alias => c.alias.as_deref(),
            Self::Wrapper => c.wrapper.as_deref(),
            Self::Keyword => c.keyword.as_deref(),
            Self::Subcommand => c.subcommand.as_deref(),
            Self::InvalidSubcommand => c.invalid_subcommand.as_deref(),
            Self::InvalidCommand => c.invalid.as_deref(),
            Self::Error => c.error.as_deref(),
            Self::String => c.string.as_deref(),
            Self::StringEscape => c.escape.as_deref(),
            Self::Flag => c.flag.as_deref(),
            Self::Operator => c.operator.as_deref(),
            Self::Redirect => c.redirect.as_deref(),
            Self::Variable => c.variable.as_deref(),
            Self::Number => c.number.as_deref(),
            Self::Glob => c.glob.as_deref(),
            Self::Url => c.url.as_deref(),
            Self::Comment => c.comment.as_deref(),
            Self::MatchingBracket => c.matching_bracket.as_deref(),
            Self::Path(code) => Some(code.as_str()),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommandKind {
    External,
    Builtin,
    Function,
    Alias,
    Invalid,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Span {
    pub range: Range<usize>,
    pub style: Style,
}

pub trait HighlightEnv {
    fn is_valid_command(&self, word: &str) -> bool;

    fn classify_command(&self, word: &str) -> CommandKind {
        if self.is_valid_command(word) {
            CommandKind::External
        } else {
            CommandKind::Invalid
        }
    }

    fn resolve_alias(&self, _word: &str) -> Option<&str> {
        None
    }

    fn is_subcommand(&self, _resolved_cmd: &str, _word: &str) -> bool {
        false
    }

    fn has_subcommand_vocabulary(&self, _resolved_cmd: &str) -> bool {
        false
    }

    fn is_subcommand_prefix(&self, _resolved_cmd: &str, _prefix: &str) -> bool {
        false
    }

    fn is_nested_subcommand(&self, _resolved_cmd: &str, _sub: &str, _word: &str) -> bool {
        false
    }

    fn has_nested_subcommand_vocabulary(&self, _resolved_cmd: &str, _sub: &str) -> bool {
        false
    }

    fn is_nested_subcommand_prefix(&self, _resolved_cmd: &str, _sub: &str, _prefix: &str) -> bool {
        false
    }

    fn classify_path(&self, word: &str) -> Option<String>;
}

/// Highlight `line` into non-overlapping byte spans covering `0..line.len()`.
pub fn highlight_line(line: &str, cursor_byte: Option<usize>, env: &dyn HighlightEnv) -> Vec<Span> {
    if line.is_empty() {
        return Vec::new();
    }
    let mut lexer = Lexer::new(line, cursor_byte, env);
    lexer.highlight_range(0..line.len(), 0);

    let mut spans = lexer.spans;
    let analysis = analyze_brackets(&lexer.brackets);
    for (idx, ch) in analysis.unmatched {
        if lexer.saw_case && ch == b')' {
            continue;
        }
        spans = overlay_single_byte(spans, idx, &Style::Error);
    }

    if let Some(cursor) = cursor_byte
        && let Some((open_idx, close_idx)) =
            find_matching_pair(&analysis.pairs, &lexer.brackets, cursor)
    {
        spans = overlay_single_byte(spans, open_idx, &Style::MatchingBracket);
        spans = overlay_single_byte(spans, close_idx, &Style::MatchingBracket);
    }

    merge_adjacent(spans)
}

#[cfg(test)]
mod tests {
    use std::collections::{HashMap, HashSet};

    use pretty_assertions::assert_eq;

    use super::*;

    struct MockEnv {
        cmds: HashSet<&'static str>,
        paths: HashSet<&'static str>,
    }

    impl HighlightEnv for MockEnv {
        fn is_valid_command(&self, word: &str) -> bool {
            self.cmds.contains(word)
        }

        fn classify_path(&self, word: &str) -> Option<String> {
            self.paths.contains(word).then(|| "01;34".to_string())
        }
    }

    fn style_at<'a>(spans: &'a [Span], line: &str, needle: &str) -> &'a Style {
        let idx = line.find(needle).expect("needle in line");
        &spans
            .iter()
            .find(|s| s.range.start <= idx && idx < s.range.end)
            .expect("span covering needle")
            .style
    }

    #[test]
    fn highlights_commands_wrappers_pipes_flags_strings_vars_and_paths() {
        let env = MockEnv {
            cmds: HashSet::from(["sudo", "kubectl", "jq"]),
            paths: HashSet::from(["manifests/app.yaml"]),
        };
        let line =
            "FOO=1 sudo -E kubectl apply -f manifests/app.yaml | bogus --raw \"$HOME/x\" # note";
        let spans = highlight_line(line, None, &env);

        assert_eq!(spans.first().map(|s| s.range.start), Some(0));
        assert_eq!(spans.last().map(|s| s.range.end), Some(line.len()));

        assert_eq!(style_at(&spans, line, "FOO=1"), &Style::Variable);
        assert_eq!(style_at(&spans, line, "sudo"), &Style::Wrapper);
        assert_eq!(style_at(&spans, line, "-E"), &Style::Flag);
        assert_eq!(style_at(&spans, line, "kubectl"), &Style::ValidCommand);
        assert_eq!(style_at(&spans, line, "-f"), &Style::Flag);
        assert_eq!(
            style_at(&spans, line, "manifests/app.yaml"),
            &Style::Path("01;34".to_string())
        );
        assert_eq!(style_at(&spans, line, "|"), &Style::Operator);
        assert_eq!(style_at(&spans, line, "bogus"), &Style::InvalidCommand);
        assert_eq!(style_at(&spans, line, "--raw"), &Style::Flag);
        assert_eq!(style_at(&spans, line, "\"$HOME/x\""), &Style::String);
        assert_eq!(style_at(&spans, line, "# note"), &Style::Comment);
    }

    #[test]
    fn highlights_matching_unquoted_brackets_at_or_just_before_cursor() {
        let env = MockEnv {
            cmds: HashSet::from(["echo"]),
            paths: HashSet::new(),
        };
        let line = "echo (foo [bar] '(ignore)')";
        let open_paren = line.find('(').expect("open");
        let close_paren = line.rfind(')').expect("close");

        let spans = highlight_line(line, Some(close_paren + 1), &env);
        let at_open = spans
            .iter()
            .find(|s| s.range == (open_paren..open_paren + 1))
            .map(|s| &s.style);
        let at_close = spans
            .iter()
            .find(|s| s.range == (close_paren..close_paren + 1))
            .map(|s| &s.style);
        assert_eq!(at_open, Some(&Style::MatchingBracket));
        assert_eq!(at_close, Some(&Style::MatchingBracket));
    }

    struct RichMockEnv {
        externals: HashSet<&'static str>,
        builtins: HashSet<&'static str>,
        aliases: HashMap<&'static str, &'static str>,
        paths: HashSet<&'static str>,
    }

    impl HighlightEnv for RichMockEnv {
        fn is_valid_command(&self, word: &str) -> bool {
            self.externals.contains(word)
                || self.builtins.contains(word)
                || self.aliases.contains_key(word)
        }

        fn classify_command(&self, word: &str) -> CommandKind {
            if self.aliases.contains_key(word) {
                CommandKind::Alias
            } else if self.builtins.contains(word) {
                CommandKind::Builtin
            } else if self.externals.contains(word) {
                CommandKind::External
            } else {
                CommandKind::Invalid
            }
        }

        fn resolve_alias(&self, word: &str) -> Option<&str> {
            self.aliases.get(word).copied()
        }

        fn is_subcommand(&self, resolved_cmd: &str, word: &str) -> bool {
            match resolved_cmd {
                "kubectl" => matches!(word, "get" | "apply"),
                "git" => matches!(word, "status" | "stash" | "commit"),
                "flux" => matches!(word, "reconcile" | "get"),
                _ => false,
            }
        }

        fn has_subcommand_vocabulary(&self, resolved_cmd: &str) -> bool {
            matches!(resolved_cmd, "kubectl" | "git" | "flux")
        }

        fn is_subcommand_prefix(&self, resolved_cmd: &str, prefix: &str) -> bool {
            let subs: &[&str] = match resolved_cmd {
                "kubectl" => &["get", "apply"],
                "git" => &["status", "stash", "commit"],
                "flux" => &["reconcile", "get"],
                _ => &[],
            };
            subs.iter().any(|s| s.starts_with(prefix))
        }

        fn is_nested_subcommand(&self, resolved_cmd: &str, sub: &str, word: &str) -> bool {
            (resolved_cmd == "kubectl" && sub == "get" && matches!(word, "pods" | "nodes"))
                || (resolved_cmd == "flux"
                    && sub == "reconcile"
                    && matches!(word, "kustomization" | "source"))
        }

        fn has_nested_subcommand_vocabulary(&self, resolved_cmd: &str, sub: &str) -> bool {
            (resolved_cmd == "kubectl" && sub == "get")
                || (resolved_cmd == "flux" && sub == "reconcile")
        }

        fn is_nested_subcommand_prefix(&self, resolved_cmd: &str, sub: &str, prefix: &str) -> bool {
            let subs: &[&str] = match (resolved_cmd, sub) {
                ("kubectl", "get") => &["pods", "nodes"],
                ("flux", "reconcile") => &["kustomization", "source"],
                _ => &[],
            };
            subs.iter().any(|s| s.starts_with(prefix))
        }

        fn classify_path(&self, word: &str) -> Option<String> {
            self.paths.contains(word).then(|| "01;34".to_string())
        }
    }

    fn assert_contiguous_partition(spans: &[Span], line: &str) {
        if line.is_empty() {
            assert_eq!(spans, []);
            return;
        }
        assert_eq!(spans.first().map(|s| s.range.start), Some(0));
        assert_eq!(spans.last().map(|s| s.range.end), Some(line.len()));
        for pair in spans.windows(2) {
            assert_eq!(pair[0].range.end, pair[1].range.start);
            assert!(!pair[0].range.is_empty());
        }
    }

    fn style_at_offset(spans: &[Span], offset: usize) -> &Style {
        &spans
            .iter()
            .find(|s| s.range.start <= offset && offset < s.range.end)
            .expect("span covering offset")
            .style
    }

    #[test]
    fn distinguishes_command_kinds_and_subcommands_through_aliases_and_flags() {
        let env = RichMockEnv {
            externals: HashSet::from(["sudo", "kubectl", "git", "ls"]),
            builtins: HashSet::from(["echo", "export"]),
            aliases: HashMap::from([
                ("k", "kubectl"),
                ("kg", "kubectl get"),
                ("ls", "ls --color=auto"),
            ]),
            paths: HashSet::new(),
        };

        let line = "if sudo k --context=prod get pods; then echo ok && \\ls; fi";
        let spans = highlight_line(line, None, &env);
        assert_contiguous_partition(&spans, line);

        assert_eq!(style_at(&spans, line, "if"), &Style::Keyword);
        assert_eq!(style_at(&spans, line, "sudo"), &Style::Wrapper);
        assert_eq!(style_at(&spans, line, "k "), &Style::Alias);
        assert_eq!(style_at(&spans, line, "--context"), &Style::Flag);
        assert_eq!(style_at(&spans, line, "=prod"), &Style::Operator);
        assert_eq!(style_at(&spans, line, "get"), &Style::Subcommand);
        assert_eq!(style_at(&spans, line, "pods"), &Style::Subcommand);
        assert_eq!(style_at(&spans, line, "then"), &Style::Keyword);
        assert_eq!(style_at(&spans, line, "echo"), &Style::Builtin);
        assert_eq!(style_at(&spans, line, "\\ls"), &Style::ValidCommand);
        assert_eq!(style_at(&spans, line, "fi"), &Style::Keyword);

        let line2 = "kg pods";
        let spans2 = highlight_line(line2, None, &env);
        assert_contiguous_partition(&spans2, line2);
        assert_eq!(style_at(&spans2, line2, "kg"), &Style::Alias);
        assert_eq!(style_at(&spans2, line2, "pods"), &Style::Subcommand);
    }

    #[test]
    fn splits_compound_assignments_flags_double_quotes_and_substitutions() {
        let env = RichMockEnv {
            externals: HashSet::from(["curl", "git", "cat"]),
            builtins: HashSet::from(["echo"]),
            aliases: HashMap::new(),
            paths: HashSet::from(["/tmp/a", "foo.txt"]),
        };

        let line = r#"DIR=/tmp/a curl --port=8080 --url=https://example.com/v1 "hi $USER\n $(echo 42)" <(cat foo.txt) *.rs 2>/tmp/a"#;
        let spans = highlight_line(line, None, &env);
        assert_contiguous_partition(&spans, line);

        assert_eq!(style_at(&spans, line, "DIR"), &Style::Variable);
        assert_eq!(style_at_offset(&spans, 3), &Style::Operator);
        assert_eq!(
            style_at(&spans, line, "/tmp/a"),
            &Style::Path("01;34".to_string())
        );
        assert_eq!(style_at(&spans, line, "--port"), &Style::Flag);
        assert_eq!(style_at(&spans, line, "8080"), &Style::Number);
        assert_eq!(
            style_at(&spans, line, "https://example.com/v1"),
            &Style::Url
        );
        assert_eq!(style_at(&spans, line, "$USER"), &Style::Variable);
        assert_eq!(style_at(&spans, line, r"\n"), &Style::StringEscape);
        assert_eq!(style_at(&spans, line, "echo"), &Style::Builtin);
        assert_eq!(style_at(&spans, line, "42"), &Style::Number);
        assert_eq!(style_at(&spans, line, "cat"), &Style::ValidCommand);
        assert_eq!(
            style_at(&spans, line, "foo.txt"),
            &Style::Path("01;34".to_string())
        );
        assert_eq!(style_at(&spans, line, "*.rs"), &Style::Glob);
        assert_eq!(style_at(&spans, line, "2>"), &Style::Redirect);
    }

    #[test]
    fn highlights_unclosed_quotes_and_unmatched_brackets_without_false_positives_in_case() {
        let env = RichMockEnv {
            externals: HashSet::new(),
            builtins: HashSet::from(["echo"]),
            aliases: HashMap::new(),
            paths: HashSet::new(),
        };

        let unclosed = "echo \"hello $USER";
        let spans = highlight_line(unclosed, None, &env);
        assert_contiguous_partition(&spans, unclosed);
        assert_eq!(style_at_offset(&spans, 5), &Style::Error);
        assert_eq!(style_at(&spans, unclosed, "$USER"), &Style::Variable);

        let stray = "echo foo )";
        let spans2 = highlight_line(stray, None, &env);
        assert_contiguous_partition(&spans2, stray);
        assert_eq!(style_at_offset(&spans2, stray.len() - 1), &Style::Error);

        let case_line = "case $x in a) echo ok ;; esac";
        let spans3 = highlight_line(case_line, None, &env);
        assert_contiguous_partition(&spans3, case_line);
        let paren_idx = case_line.find(')').expect("case paren");
        assert_ne!(style_at_offset(&spans3, paren_idx), &Style::Error);
    }

    #[test]
    fn backslash_before_multibyte_utf8_preserves_char_boundaries() {
        let env = RichMockEnv {
            externals: HashSet::new(),
            builtins: HashSet::from(["echo"]),
            aliases: HashMap::new(),
            paths: HashSet::new(),
        };
        for line in ["echo \\é", "echo $'\\é'", "echo \\—done"] {
            let spans = highlight_line(line, Some(line.len()), &env);
            assert_contiguous_partition(&spans, line);
            for span in &spans {
                assert!(
                    line.is_char_boundary(span.range.start)
                        && line.is_char_boundary(span.range.end),
                    "span {:?} split UTF-8 char in {line:?}",
                    span.range
                );
            }
        }
    }

    #[test]
    fn highlights_invalid_subcommands_without_false_positives_on_prefixes_flags_or_paths() {
        let env = RichMockEnv {
            externals: HashSet::from(["git", "kubectl", "flux", "cat"]),
            builtins: HashSet::from(["echo"]),
            aliases: HashMap::from([("k", "kubectl"), ("kg", "kubectl get")]),
            paths: HashSet::from(["README.md"]),
        };

        // Unrecognized primary subcommand is highlighted.
        let bad = "git stauts";
        let spans = highlight_line(bad, Some(bad.len()), &env);
        assert_contiguous_partition(&spans, bad);
        assert_eq!(style_at(&spans, bad, "stauts"), &Style::InvalidSubcommand);

        // Active-typing prefix stays Plain while cursor is at end of token...
        let typing = "git st";
        let spans = highlight_line(typing, Some(typing.len()), &env);
        assert_eq!(style_at(&spans, typing, "st"), &Style::Plain);

        // ...but once cursor moves past the incomplete token, it becomes InvalidSubcommand.
        let past = "git st ";
        let spans = highlight_line(past, Some(past.len()), &env);
        assert_eq!(style_at(&spans, past, "st"), &Style::InvalidSubcommand);

        // Unrecognized nested subcommand (and through baked alias `kg`).
        let nested_bad = "flux reconcile bogus";
        let spans = highlight_line(nested_bad, Some(nested_bad.len()), &env);
        assert_eq!(
            style_at(&spans, nested_bad, "reconcile"),
            &Style::Subcommand
        );
        assert_eq!(
            style_at(&spans, nested_bad, "bogus"),
            &Style::InvalidSubcommand
        );

        let alias_nested_bad = "kg pdos";
        let spans = highlight_line(alias_nested_bad, Some(alias_nested_bad.len()), &env);
        assert_eq!(style_at(&spans, alias_nested_bad, "kg"), &Style::Alias);
        assert_eq!(
            style_at(&spans, alias_nested_bad, "pdos"),
            &Style::InvalidSubcommand
        );

        // Bare flag value (`-n prod`) is NOT flagged, and following `get` still matches.
        let flag_val = "kubectl -n prod get pods";
        let spans = highlight_line(flag_val, Some(flag_val.len()), &env);
        assert_eq!(style_at(&spans, flag_val, "prod"), &Style::Plain);
        assert_eq!(style_at(&spans, flag_val, "get"), &Style::Subcommand);
        assert_eq!(style_at(&spans, flag_val, "pods"), &Style::Subcommand);

        // Existing path, redirect target, and commands without a vocabulary are never flagged.
        let path_line = "git README.md";
        let spans = highlight_line(path_line, Some(path_line.len()), &env);
        assert_eq!(
            style_at(&spans, path_line, "README.md"),
            &Style::Path("01;34".to_string())
        );

        let redir_line = "git > out";
        let spans = highlight_line(redir_line, Some(redir_line.len()), &env);
        assert_eq!(style_at(&spans, redir_line, "out"), &Style::Plain);

        let no_vocab = "cat nonexistent_arg";
        let spans = highlight_line(no_vocab, Some(no_vocab.len()), &env);
        assert_eq!(style_at(&spans, no_vocab, "nonexistent_arg"), &Style::Plain);
    }

    #[test]
    fn pasted_multiline_buffers_terminate_and_treat_newline_as_command_separator() {
        let env = RichMockEnv {
            externals: HashSet::from(["ls", "cat"]),
            builtins: HashSet::from(["echo", "cd"]),
            aliases: HashMap::new(),
            paths: HashSet::new(),
        };

        for line in [
            "echo one \\\n  two \\\n  three\n",
            "cd /tmp\nls -la\n",
            "for f in *; do\n  echo \"$f\"\ndone",
            "echo $(\nls\n)",
            "cat <(\nls\n)",
        ] {
            let spans = highlight_line(line, Some(line.len()), &env);
            assert_contiguous_partition(&spans, line);
        }

        let line = "cd /tmp\nls -la\n";
        let spans = highlight_line(line, Some(line.len()), &env);
        assert_eq!(style_at(&spans, line, "ls"), &Style::ValidCommand);

        let line = "for f in *; do\n  echo \"$f\"\ndone";
        let spans = highlight_line(line, Some(line.len()), &env);
        assert_eq!(style_at(&spans, line, "echo"), &Style::Builtin);
        assert_eq!(style_at(&spans, line, "done"), &Style::Keyword);

        let line = "ls\n# note\ncat x";
        let spans = highlight_line(line, Some(line.len()), &env);
        assert_contiguous_partition(&spans, line);
        assert_eq!(style_at(&spans, line, "# note"), &Style::Comment);
        assert_eq!(style_at(&spans, line, "cat"), &Style::ValidCommand);

        let line = "cat <<EOF\nbogus body\nEOF\nls";
        let spans = highlight_line(line, Some(line.len()), &env);
        assert_contiguous_partition(&spans, line);
        assert_eq!(style_at(&spans, line, "bogus"), &Style::String);
        assert_eq!(
            style_at_offset(&spans, line.len() - 1),
            &Style::ValidCommand
        );
    }
}
