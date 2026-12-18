//! Foundational Bash command-line scanner, span-preserving parser, and resolver.
//!
//! Provides a single source of truth for segmenting pipelines, skipping environment assignments
//! and wrapper commands (`sudo`, `env`, `nice`, ...), resolving one-hop aliases, locating
//! subcommand slots, and applying span-preserving token replacements.

pub mod parse;
pub mod resolve;
pub mod scan;

pub use parse::{
    ArgKind, ArgToken, CommandLine, CommandSegment, EnvAssignment, WordToken, WrapperToken, parse,
};
pub use resolve::{
    ResolvedCommand, SubcommandSlots, find_subcommand_slots, replace_spans, resolve_alias_target,
    resolve_command,
};
pub use scan::{
    ControlKind, HeredocDelimiter, find_matching_paren, heredoc_delimiter, is_bracket_byte,
    is_chain_keyword, is_env_assignment, is_escaped_at, is_glob, is_number,
    is_plain_subcommand_token, is_shell_keyword, is_url, is_word_break, is_wrapper_command,
    redirect_expects_target, scan_ansi_c_quote, scan_double_quote, scan_operator_or_redirect,
    scan_single_quote, scan_standalone_quoted, scan_variable_ref, scan_word, skip_heredoc_bodies,
    unescape_backslashes, unquote_word, wrapper_bypasses_aliases, wrapper_flag_takes_value,
};

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn parses_env_wrappers_flags_redirects_and_pipelines() {
        let line = "FOO=1 sudo -E -u root kubectl --context=prod get pods > /tmp/out.txt 2>&1 | grep -i nginx # note";
        let parsed = parse(line);
        assert!(!parsed.unclosed_quote);
        assert_eq!(
            parsed.comment_range.as_ref().map(|r| &line[r.clone()]),
            Some("# note")
        );
        assert_eq!(parsed.segments.len(), 2);

        let seg0 = &parsed.segments[0];
        assert_eq!(seg0.env_assignments.len(), 1);
        assert_eq!(&line[seg0.env_assignments[0].name_range.clone()], "FOO");
        assert_eq!(&line[seg0.env_assignments[0].value_range.clone()], "1");
        assert_eq!(seg0.wrappers.len(), 1);
        assert_eq!(seg0.wrappers[0].name, "sudo");
        assert_eq!(seg0.wrappers[0].args.len(), 3); // -E, -u, root
        assert_eq!(
            seg0.command.as_ref().map(|c| c.text.as_str()),
            Some("kubectl")
        );
        assert!(!seg0.bypasses_aliases());

        // Args: --context=prod (FlagWithValue), get (Plain), pods (Plain), > (Redirect), /tmp/out.txt (RedirectTarget), 2>&1 (Redirect)
        let arg_kinds: Vec<(&str, ArgKind)> = seg0
            .args
            .iter()
            .map(|a| (&line[a.range.clone()], a.kind))
            .collect();
        assert_eq!(
            arg_kinds,
            vec![
                ("--context=prod", ArgKind::FlagWithValue),
                ("get", ArgKind::Plain),
                ("pods", ArgKind::Plain),
                (">", ArgKind::Redirect),
                ("/tmp/out.txt", ArgKind::RedirectTarget),
                ("2>&1", ArgKind::Redirect),
            ]
        );

        let seg1 = &parsed.segments[1];
        assert_eq!(seg1.command.as_ref().map(|c| c.text.as_str()), Some("grep"));
        assert_eq!(
            seg1.preceding_operator.as_ref().map(|r| &line[r.clone()]),
            Some("|")
        );
    }

    #[test]
    fn parses_chain_keywords_and_shell_keywords() {
        let line = "if sudo git status; then echo ok && \\ls; fi";
        let parsed = parse(line);
        let cmds: Vec<Option<&str>> = parsed
            .segments
            .iter()
            .map(|s| s.command.as_ref().map(|c| c.text.as_str()))
            .collect();
        assert_eq!(cmds, vec![Some("git"), Some("echo"), Some("ls"), None]);
        assert!(parsed.segments[2].bypasses_aliases());
        assert_eq!(
            parsed.segments[3]
                .keyword
                .as_ref()
                .map(|r| &line[r.clone()]),
            Some("fi")
        );
    }

    #[test]
    fn detects_unclosed_quotes_and_preserves_ansi_c_quotes() {
        assert!(parse("echo 'unclosed").unclosed_quote);
        assert!(parse("echo \"unclosed").unclosed_quote);
        assert!(parse("echo $'unclosed").unclosed_quote);
        assert!(!parse("echo $'hello\\nworld'").unclosed_quote);
        assert!(!parse("echo \"a \\\"b\\\" c\"").unclosed_quote);
    }

    #[test]
    fn resolves_aliases_through_wrappers_and_flags_and_respects_bypass() {
        let aliases = HashMap::from([
            ("k".to_string(), "kubectl".to_string()),
            ("kg".to_string(), "kubectl get".to_string()),
            (
                "kp".to_string(),
                "sudo -E kubectl --context=prod get pods".to_string(),
            ),
        ]);

        let p1 = parse("kg pods");
        let r1 = resolve_command(&p1.segments[0], &aliases).expect("resolved");
        assert_eq!(r1.typed, "kg");
        assert_eq!(r1.resolved, "kubectl");
        assert_eq!(r1.baked_subcommands, vec!["get"]);
        assert!(r1.via_alias);

        let p2 = parse("kp");
        let r2 = resolve_command(&p2.segments[0], &aliases).expect("resolved");
        assert_eq!(r2.resolved, "kubectl");
        assert_eq!(r2.baked_subcommands, vec!["get", "pods"]);

        // Backslash escape or `command` wrapper bypasses aliases.
        let p3 = parse("\\k get pods");
        let r3 = resolve_command(&p3.segments[0], &aliases).expect("resolved");
        assert_eq!(r3.resolved, "k");
        assert!(!r3.via_alias);

        let p4 = parse("command k get pods");
        let r4 = resolve_command(&p4.segments[0], &aliases).expect("resolved");
        assert_eq!(r4.resolved, "k");
        assert!(!r4.via_alias);
    }

    #[test]
    fn finds_subcommand_slots_past_bare_flags_and_with_baked_alias_subcommands() {
        let line = "kubectl -n prod get pods";
        let parsed = parse(line);
        let slots = find_subcommand_slots(
            line,
            &parsed.segments[0],
            &[],
            |w| matches!(w, "get" | "apply"),
            |sub, w| sub == "get" && matches!(w, "pods" | "nodes"),
        );
        assert_eq!(
            slots.primary.as_ref().map(|r| &line[r.clone()]),
            Some("get")
        );
        assert_eq!(
            slots.nested.as_ref().map(|r| &line[r.clone()]),
            Some("pods")
        );

        // With `get` baked into an alias (`alias kg='kubectl get'`), `pods` is the nested slot.
        let line2 = "kg -n prod pods";
        let parsed2 = parse(line2);
        let slots2 = find_subcommand_slots(
            line2,
            &parsed2.segments[0],
            &["get".to_string()],
            |w| matches!(w, "get" | "apply"),
            |sub, w| sub == "get" && matches!(w, "pods" | "nodes"),
        );
        assert_eq!(slots2.primary, None);
        assert_eq!(
            slots2.nested.as_ref().map(|r| &line2[r.clone()]),
            Some("pods")
        );
    }

    #[test]
    fn replace_spans_patches_multiple_tokens_without_disturbing_surrounding_text() {
        let line = "sudo  gti   stauts  -s | grep  foo";
        let parsed = parse(line);
        let seg0 = &parsed.segments[0];
        let cmd_range = seg0.command.as_ref().unwrap().range.clone();
        let sub_range = seg0.args[0].range.clone();
        let fixed = replace_spans(
            line,
            vec![
                (cmd_range, "git".to_string()),
                (sub_range, "status".to_string()),
            ],
        );
        assert_eq!(fixed, "sudo  git   status  -s | grep  foo");
    }

    #[test]
    fn segment_at_cursor_returns_correct_pipeline_stage() {
        let line = "git status | grep modified";
        let parsed = parse(line);
        assert_eq!(
            parsed
                .segment_at(4)
                .and_then(|s| s.command.as_ref())
                .map(|c| c.text.as_str()),
            Some("git")
        );
        assert_eq!(
            parsed
                .segment_at(15)
                .and_then(|s| s.command.as_ref())
                .map(|c| c.text.as_str()),
            Some("grep")
        );
    }

    fn commands(line: &str) -> Vec<String> {
        parse(line)
            .segments
            .iter()
            .filter_map(|s| s.command.as_ref().map(|c| c.text.clone()))
            .collect()
    }

    #[test]
    fn parses_newlines_as_command_separators_and_skips_heredoc_bodies() {
        assert_eq!(commands("k get pods\nk logs web"), vec!["k", "k"]);
        assert_eq!(commands("{ k get pods; }"), vec!["k"]);
        assert_eq!(
            commands("cat <<EOF\nk is a letter\nEOF\necho done"),
            vec!["cat", "echo"]
        );
        assert_eq!(
            commands("cat <<-'END' > out\n\tk body\n\tEND\nls"),
            vec!["cat", "ls"]
        );
        assert_eq!(commands("cat <<<here\nls"), vec!["cat", "ls"]);
        assert_eq!(commands("ls\n# note\npwd"), vec!["ls", "pwd"]);
        assert_eq!(parse("ls\n# note\npwd").comment_range, None);
    }

    #[test]
    fn detects_commands_that_need_another_line() {
        for line in [
            "echo one \\",
            "ls |",
            "ls &&",
            "ls ||",
            "ls |\n",
            "if true; then",
            "if true; then\n  echo hi",
            "for f in *; do",
            "while true\ndo",
            "case $x in",
            "{ echo a",
            "( cd /tmp",
            "f() {",
            "echo $(date",
            "cat <(ls",
            "echo 'open",
            "cat <<EOF",
            "cat <<EOF\nbody",
            "cat <<EOF\nbody\nEOFX",
        ] {
            assert!(
                parse(line).needs_continuation,
                "{line:?} should need another line"
            );
        }

        for line in [
            "",
            "echo one",
            "ls\n",
            "ls | wc -l",
            "echo \\\\",
            "echo one \\\n",
            "echo hi # trailing \\",
            "if true; then echo hi; fi",
            "for f in *; do echo \"$f\"; done",
            "case $x in\n  a) echo a;;\n  (b) echo b;;\nesac",
            "{ echo a; }",
            "(cd /tmp)",
            "f() { echo; }",
            "echo }",
            "echo done fi esac",
            "echo $(date)",
            "cat <<EOF\nbody\nEOF",
            "cat <<-EOF\n\tbody\n\tEOF\necho after",
            "echo a <<< here",
            "(( x << 2 ))",
            "[[ a < b ]]",
        ] {
            assert!(
                !parse(line).needs_continuation,
                "{line:?} should be complete"
            );
        }
    }
}
