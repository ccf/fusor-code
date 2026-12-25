use super::*;
use serde_json::json;

fn text(rows: &[Row]) -> Vec<&str> {
    rows.iter().map(|r| r.text.as_str()).collect()
}

fn call(tools: &mut ToolRows, command: &str) {
    tools.call(
        "t",
        "Bash",
        json!({"command": command}),
        (None, false),
        false,
        Path::new("."),
    );
}

#[test]
fn a_redacted_replacement_keeps_both_changed_lines() {
    let scanner = Scanner::empty();
    let mut tools = ToolRows::new(Palette::default(), Some(&scanner));
    let key = |c: &str| format!("key=ghp_{}\n", c.repeat(36));
    for name in ["Write", "Edit"] {
        let input = if name == "Write" {
            json!({"file_path":"x", "content": key("b")})
        } else {
            json!({"file_path":"x", "old_string": key("a"), "new_string": key("b")})
        };
        tools.call(
            "t",
            name,
            input,
            (Some(key("a")), true),
            false,
            Path::new("."),
        );
        let rows = tools.result("t", false, "");
        assert_eq!(rows[0].text, format!("✓ {name} x  +1 -1"));
        assert_eq!(
            text(&rows)[1..],
            [
                "  1 -key=[redacted: github_token]",
                "  1 +key=[redacted: github_token]"
            ]
        );
    }
}

#[test]
fn a_multiline_secret_keeps_its_line_numbers_even_across_a_preview_cut() {
    let scanner = Scanner::empty();
    scanner.learn("PIN", "silver\nbirch\norchard");
    let mut tools = ToolRows::new(Palette::default(), Some(&scanner));
    let content = format!("{}silver\nbirch\norchard\nend\n", "safe\n".repeat(11));
    tools.call(
        "t",
        "Write",
        json!({"file_path":"x", "content":content}),
        (None, false),
        false,
        Path::new("."),
    );
    let rows = tools.result("t", false, "");
    assert_eq!(rows[0].text, "✓ Write x  +15 -0");
    assert_eq!(rows[12].text, "  12 +[redacted: PIN]");
    assert_eq!(rows[13].text, "    … 3 more lines (Ctrl+O)");
    assert_eq!(
        text(&tools.toggle())[2..],
        [
            "  13 +[redacted: PIN]",
            "  14 +[redacted: PIN]",
            "  15 +end"
        ]
    );
}

#[test]
fn edit_trims_context_and_counts_all_changes() {
    let mut tools = ToolRows::default();
    tools.call(
        "t",
        "Edit",
        json!({"file_path": "retry.rs", "old_string":"old", "new_string":"new\nmore"}),
        (Some("a\nb\nc\nold\nd\ne\nf\n".into()), true),
        false,
        Path::new("."),
    );
    let rows = tools.result_took("t", false, "", Some(Duration::from_millis(999)));
    assert_eq!(
        text(&rows),
        [
            "✓ Edit retry.rs  +2 -1",
            "  3  c",
            "  4 -old",
            "  4 +new",
            "  5 +more",
            "  6  d",
        ]
    );
}

#[test]
fn previews_keep_twelve_lines_and_count_the_rest() {
    for n in [12, 13, 25] {
        let mut tools = ToolRows::default();
        tools.call(
            "t",
            "Write",
            json!({"file_path":"x", "content": "line\n".repeat(n)}),
            (None, false),
            false,
            Path::new("."),
        );
        let rows = tools.result("t", false, "");
        assert_eq!(rows[0].text, format!("✓ Write x  +{n} -0"));
        assert_eq!(
            rows[1..=12]
                .iter()
                .filter(|r| r.text.contains("+line"))
                .count(),
            12
        );
        if n == 12 {
            assert_eq!(rows.len(), 13);
            assert_eq!(tools.toggle().len(), 1);
        } else {
            assert_eq!(rows.len(), 14);
            assert_eq!(
                rows[13].text,
                format!(
                    "    … {} more line{} (Ctrl+O)",
                    n - 12,
                    if n == 13 { "" } else { "s" }
                )
            );
            assert_eq!(tools.toggle().len(), 2 + n - 12);
        }
    }
}

#[test]
fn middle_diagnostic_and_exit_survive_a_long_failure() {
    let mut tools = ToolRows::default();
    call(&mut tools, "./missing.sh --all");
    let rows = tools.result("t", true, "1\n2\n3\n4\n5\n/bin/bash: line 2: ./missing.sh: No such file or directory\n7\n8\nexit code: 127\n");
    assert_eq!(
        rows[0].text,
        "✗ Bash ./missing.sh --all · failed, exit code 127"
    );
    assert!(text(&rows).contains(&"    line 2: ./missing.sh: No such file or directory"));
    assert_eq!(text(&rows).join("").matches("exit code").count(), 1);
}

#[test]
fn short_times_are_omitted_before_rounding() {
    for (ms, suffix) in [(0, ""), (999, ""), (1000, " · 1.0s"), (1900, " · 1.9s")] {
        let mut tools = ToolRows::default();
        call(&mut tools, "true");
        assert_eq!(
            tools.running('✧', Style::new()).next().unwrap().to_string(),
            "✧ Bash true"
        );
        let rows = tools.result_took("t", false, "", Some(Duration::from_millis(ms)));
        assert_eq!(rows[0].text, format!("✓ Bash true{suffix}"));
    }
}

#[test]
fn control_characters_cannot_reassemble_a_secret_in_a_header_or_output() {
    let scanner = Scanner::empty();
    scanner.learn("PIN", "87654321");
    let mut tools = ToolRows::new(Palette::default(), Some(&scanner));
    call(&mut tools, "echo 8765\x074321");
    let running = tools.running('✧', Style::new()).next().unwrap().to_string();
    assert_eq!(running, "✧ Bash echo [redacted: PIN]");
    let rows = tools.result("t", false, "a\nb\n8765\x074321\nd\ne\n8765\x074321");
    assert_eq!(rows.last().unwrap().text, "    [redacted: PIN]");
    let rest = tools.toggle();
    assert_eq!(rest[1].text, "  the rest of Bash echo [redacted: PIN]:");
    assert_eq!(rest[2].text, "    [redacted: PIN]");
}

#[test]
fn only_a_denied_decision_or_a_refused_ask_is_blocked() {
    use fusor_protocol::{AskClass, Decision};
    let command = "git push --force origin main";
    let reason = format!("`{command}` matches the deny rule Bash(git push:*)");
    let output = format!("permission denied: {reason}");
    let denied = Decision::Deny { reason };
    let ask = Decision::Ask {
        class: AskClass::Person,
        reason: "needs approval".into(),
    };
    for (decision, why, mark, state, detail) in [
        (
            &denied,
            output.as_str(),
            "×",
            "blocked",
            "Your deny rule Bash(git push:*) matches it. It did not run.",
        ),
        (
            &ask,
            "denied by the user: wrong branch; do not retry this command",
            "×",
            "blocked",
            "You declined it: wrong branch",
        ),
        (
            &Decision::Allow,
            "permission denied: cannot write",
            "✗",
            "failed",
            "permission denied: cannot write",
        ),
        (
            &ask,
            "permission denied: cannot write",
            "✗",
            "failed",
            "permission denied: cannot write",
        ),
    ] {
        for logged in [None, Some(Duration::ZERO)] {
            let mut tools = ToolRows::default();
            tools.start(
                "t",
                "Bash",
                json!({"command":command}),
                (None, false),
                decision,
                Path::new("."),
            );
            let rows = tools.result_took("t", true, why, logged);
            assert_eq!(
                text(&rows),
                [
                    format!("{mark} Bash {command} · {state}"),
                    format!("    {detail}")
                ]
            );
        }
    }
}

#[test]
fn nearby_hunks_share_context_and_gaps_do_not_count_as_source_lines() {
    let mut tools = ToolRows::default();
    let input = json!({"type":"update_file", "path":"a", "diff":"@@\n far\n a\n-old\n+new\n shared\n-old\n+new\n b\n far\n far\n c\n-a\n+b\n d\n e\n"});
    tools.call(
        "p",
        "apply_patch",
        input,
        (None, false),
        false,
        Path::new("."),
    );
    let rows = tools.result("p", false, "");
    assert_eq!(
        text(&rows),
        [
            "✓ apply_patch a  +3 -3",
            "   a",
            "  -old",
            "  +new",
            "   shared",
            "  -old",
            "  +new",
            "   b",
            "  ⋮",
            "   c",
            "  -a",
            "  +b",
            "   d"
        ]
    );
    assert_eq!(tools.toggle().len(), 1);
}

#[test]
fn error_state_and_exit_status_survive_resizing() {
    let mut tools = ToolRows::default();
    let command = "echo 日本語の長いコマンド";
    call(&mut tools, command);
    let rows = tools.result("t", true, "exit code: 127");
    let line = rows[0].line.as_ref().unwrap();
    for width in [100, 60, 16, 8, 5, 3, 2, 60, 100] {
        let lines = header_lines(line, width);
        assert!(
            lines
                .iter()
                .all(|l| words::line_width(l) <= usize::from(width))
        );
        let collapsed = |s: &str| s.split_whitespace().collect::<String>();
        assert_eq!(
            collapsed(&lines.iter().map(Line::to_string).collect::<String>()),
            collapsed(&format!("✗ Bash {command} · failed, exit code 127"))
        );
    }
}

#[test]
fn denied_subject_appears_once_and_part_specific_reasons_survive() {
    for (name, input, reason, expected) in [
        (
            "Read",
            json!({"file_path":"/r/a.txt"}),
            "/r/a.txt matches the deny rule Read(./a.txt)",
            "Your deny rule Read(./a.txt) matches it. It did not run.",
        ),
        (
            "Bash",
            json!({"command":"echo hi && git push"}),
            "`git push` matches the deny rule Bash(git push:*)",
            "`git push` matches the deny rule Bash(git push:*)",
        ),
        (
            "Bash",
            json!({"command":"cat a.txt"}),
            "`cat a.txt` names a.txt, which matches the deny rule Read(./a.txt)",
            "This command names a.txt, which matches the deny rule Read(./a.txt)",
        ),
        (
            "Bash",
            json!({"command":"echo hi > a.txt"}),
            "the redirect to a.txt matches the deny rule Edit(./a.txt)",
            "the redirect to a.txt matches the deny rule Edit(./a.txt)",
        ),
        (
            "Bash",
            json!({"command":"git push"}),
            "plan mode runs only read-only commands; `git push` is not one",
            "Plan mode allows only read-only commands.",
        ),
    ] {
        let mut tools = ToolRows::default();
        tools.start(
            "t",
            name,
            input,
            (None, false),
            &Decision::Deny {
                reason: reason.into(),
            },
            Path::new("/r"),
        );
        let rows = tools.result("t", true, &format!("permission denied: {reason}"));
        assert_eq!(rows[1].text, format!("    {expected}"));
    }
}

#[test]
fn a_secret_assembled_across_header_spans_stays_hidden() {
    let scanner = Scanner::empty();
    scanner.learn("PIN", "Bash echo");
    let mut tools = ToolRows::new(Palette::default(), Some(&scanner));
    call(&mut tools, "echo ok");
    let running = tools.running('✧', Style::new()).next().unwrap().to_string();
    assert_eq!(running, "✧ [redacted: PIN] ok");
    let rows = tools.result("t", false, "1\n2\n3\n4\n5\n6\n7");
    assert_eq!(rows[0].text, "✓ [redacted: PIN] ok");
    let rest = tools.toggle();
    assert_eq!(rest[1].text, "  the rest of [redacted: PIN] ok:");
    call(&mut tools, "echo hi");
    assert_eq!(
        tools.result("t", true, "error")[0].text,
        "✗ [redacted: PIN] hi · failed"
    );
    call(&mut tools, "echo ok");
    assert_eq!(
        tools.finish()[0].text,
        "· [redacted: PIN] ok (did not finish)"
    );
}

#[test]
fn exit_code_like_output_is_left_intact() {
    for (content, reason) in [
        ("exit code: 3\nexit code: 7", "    exit code: 3"),
        ("exit code: 260", "    exit code: 260"),
        ("exit code: 0", "    exit code: 0"),
        ("exit code: 123abc", "    exit code: 123abc"),
    ] {
        let mut tools = ToolRows::default();
        call(&mut tools, "run");
        let rows = tools.result("t", true, content);
        assert_eq!(rows[1].text, reason);
    }
}

#[test]
fn replay_shows_only_the_content_a_write_record_can_establish() {
    for (name, input, expected) in [
        (
            "Write",
            json!({"file_path":"x","content":"abc\ndef\n"}),
            vec!["✓ Write x  2 lines written", "  1  abc", "  2  def"],
        ),
        (
            "apply_patch",
            json!({"path":"x","type":"create_file","diff":"+abc\n"}),
            vec!["✓ apply_patch x  1 line written", "  1  abc"],
        ),
        (
            "apply_patch",
            json!({"path":"x","type":"delete_file"}),
            vec!["✓ apply_patch x  deleted"],
        ),
        (
            "Edit",
            json!({"file_path":"x","old_string":"abc","new_string":"def","replace_all":true}),
            vec!["✓ Edit x  +1 -1 per match", "  1 -abc", "  1 +def"],
        ),
    ] {
        let mut tools = ToolRows::default();
        tools.call("t", name, input, (None, false), false, Path::new("."));
        let rows = tools.result_took("t", false, "", Some(Duration::ZERO));
        assert_eq!(text(&rows), expected);
    }
}

#[test]
fn a_call_the_person_stopped_is_not_a_failure() {
    let colours = Palette::default();
    for reason in [
        "interrupted by the user; the call was stopped",
        "interrupted by the user before this call ran",
        "interrupted: the session stopped before this call finished",
    ] {
        for logged in [None, Some(Duration::ZERO)] {
            let mut tools = ToolRows::new(colours, None);
            call(&mut tools, "sleep 9");
            let rows = tools.result_took("t", true, reason, logged);
            assert_eq!(rows[0].text, "× Bash sleep 9 · stopped");
            let mark = &rows[0].line.as_ref().unwrap().spans[0];
            assert_eq!(mark.style, colours.muted());

            let input = json!({"task":"t3", "path":"a.rs"});
            tools.call("t", "ReadDiff", input, (None, false), false, Path::new("."));
            let rows = tools.result_took("t", true, reason, logged);
            assert_eq!(text(&rows), ["× t3  Requesting a diff stopped"]);
        }
    }
    let mut tools = ToolRows::new(colours, None);
    call(&mut tools, "x");
    let rows = tools.result("t", true, "interrupted by the user; the call was stopped!");
    assert_eq!(rows[0].text, "✗ Bash x · failed");
}

#[test]
fn output_cut_at_the_cap_ends_with_a_plain_sentence() {
    let blob = format!("fusor://blob/{}", "a".repeat(64));
    let head: Vec<String> = (1..=8).map(|n| format!("line {n}")).collect();
    let sentence = "    The output was cut here. In full it was 48.2 KB.";
    for marker in [
        format!("[output truncated: 48230 bytes; full output at {blob}; use ReadStored]"),
        format!(
            "[output truncated: 48230 bytes; the first 900 bytes at {blob}, 47330 bytes past the storage limit dropped; use ReadStored]"
        ),
        "[output truncated: 48230 bytes; storing the full output failed: disk full]".into(),
    ] {
        let mut tools = ToolRows::default();
        call(&mut tools, "x");
        let rows = tools.result("t", false, &format!("one\ntwo\n{marker}"));
        assert_eq!(text(&rows)[1..], ["    one", "    two", sentence]);

        for (logged, hint) in [
            (None, "(Ctrl+O)"),
            (Some(Duration::ZERO), "in the session log"),
        ] {
            call(&mut tools, "x");
            let content = format!("{}\n{marker}", head.join("\n"));
            let rows = tools.result_took("t", false, &content, logged);
            assert_eq!(
                text(&rows)[1..],
                [
                    "    line 1",
                    "    line 2",
                    &format!("    … 4 more lines before the cut {hint}"),
                    "    line 7",
                    "    line 8",
                    sentence
                ]
            );
        }

        // The same words elsewhere, or not quite the same words, are output.
        for content in [
            format!("{marker}\nafter"),
            format!("one\n{marker} "),
            format!("one\n x{marker}"),
        ] {
            call(&mut tools, "x");
            let rows = tools.result("t", false, &content);
            assert!(rows.iter().any(|r| r.text.contains("[output truncated")));
        }
    }
    for near in [
        "[output truncated: many bytes; storing the full output failed: x]",
        "[output truncated: 9 bytes; full output at fusor://blob/ab; use ReadStored]",
        "[output truncated: invented]",
    ] {
        let mut tools = ToolRows::default();
        call(&mut tools, "x");
        let rows = tools.result("t", false, &format!("one\n{near}"));
        assert_eq!(text(&rows)[2], format!("    {near}"));
    }
}
