mod common;

use std::fs;
use std::sync::Arc;

use common::{Fixture, fixture};
use fusor_protocol::LogEvent;
use fusor_secrets::Scanner;
use fusor_tools::{EvidenceBook, ToolRegistry};
use serde_json::json;

fn scout(bytes: u64, count: usize) -> (Fixture, Arc<EvidenceBook>) {
    let mut f = fixture();
    let book = Arc::new(EvidenceBook::new("t1a2".into(), bytes, count));
    f.reg = ToolRegistry::scout(book.clone());
    let scanner = Scanner::empty();
    scanner.learn("MY_TOKEN", "known-value-0123");
    f.ctx = f.ctx.with_registry(&f.reg).with_scanner(Arc::new(scanner));
    (f, book)
}

#[tokio::test]
async fn a_scouts_outside_read_records_the_redacted_page_and_its_cuts() {
    let (f, book) = scout(1 << 20, 20);
    let names: Vec<_> = f.reg.specs().into_iter().map(|s| s.name).collect();
    assert_eq!(names, ["Read", "Glob", "Grep", "Bash", "ReadStored"]);
    let path = f.base.join("outside");
    fs::write(
        &path,
        format!("before\n{}\nknown-value-0123\nafter\n", "x".repeat(2_100)),
    )
    .unwrap();
    let result = f
        .call("Read", json!({"file_path":path,"offset":2,"limit":2}))
        .await;
    assert!(result.content.contains("t1a2e1"), "{}", result.content);
    assert!(!result.content.contains("known-value"));
    let observed = book.observations().remove(0);
    assert_eq!(observed.source, path.to_string_lossy());
    assert_eq!((observed.start_line, observed.end_line), (2, 3));
    assert_eq!(observed.cut_after, [2]);
    assert!(!observed.omissions.is_empty());
    let text = format!("{}\n[redacted: MY_TOKEN]\n", "x".repeat(2_000));
    assert_eq!(book.text(&observed.id).unwrap(), text);
    let log = f.store.read_log(&f.id).unwrap();
    assert!(
        matches!(&log[0].event, LogEvent::ScoutObservation { observation } if **observation == observed)
    );
    let saved = f.store.get_blob(&f.id, &observed.body, None).unwrap();
    assert_eq!(saved, text.as_bytes());
}

#[tokio::test]
async fn command_cuts_and_stored_output_have_distinct_evidence() {
    let (mut f, book) = scout(1 << 20, 20);
    f.ctx = f.ctx.with_cap_chars(600).with_store_limit(1_200);
    let line = "a".repeat(500);
    fs::write(
        f.root.join("live.log"),
        format!("known-value-0123\n{line}\n{line}\n{line}\nend\n"),
    )
    .unwrap();
    let result = f
        .call("Bash", json!({"command":"cat live.log missing"}))
        .await;
    assert!(result.is_error);
    assert!(!result.content.contains("known-value"));
    let pointer = result.pointer.unwrap();
    let page = f
        .call(
            "ReadStored",
            json!({"pointer":pointer.to_string(), "limit":1}),
        )
        .await;
    assert!(page.content.contains("t1a2e2"), "{}", page.content);
    let entries = book.observations();
    let command = entries[0].command.as_ref().unwrap();
    assert_eq!(command.directory, f.root.to_string_lossy());
    assert_ne!(command.exit, Some(0));
    assert_eq!(entries[0].source, "cat live.log missing");
    assert!(command.dropped_bytes > 0);
    assert_eq!(entries[0].cut_after.len(), 1);
    assert!(book.text("t1a2e1").unwrap().contains("end"));
    assert_eq!(book.text("t1a2e2").unwrap(), "[redacted: MY_TOKEN]\n");
    assert!(!entries[1].omissions.is_empty());
    assert!(book.text("t1a1e1").is_none());
    assert!(book.text("t1a2e3").is_none());
}

#[tokio::test]
async fn searches_cannot_establish_absence_and_the_observation_count_is_bounded() {
    let (f, book) = scout(1 << 20, 2);
    fs::write(f.root.join("text"), "one\nknown-value-0123\n").unwrap();
    f.call("Grep", json!({"pattern":"known", "output_mode":"content"}))
        .await;
    f.call("Glob", json!({"pattern":"missing*"})).await;
    let result = f.call("Read", json!({"file_path":"text"})).await;
    assert!(result.content.contains("evidence limit"));
    assert_eq!(book.observations().len(), 2);
    assert!(
        book.observations()
            .iter()
            .all(|e| e.summary().contains("partial search"))
    );
    assert!(!book.text("t1a2e1").unwrap().contains("known-value"));
    assert_eq!(book.text("t1a2e2").unwrap(), "");
}

#[tokio::test]
async fn cuts_are_structural_and_the_scout_never_cites_a_command_annotation() {
    let (mut f, book) = scout(1 << 20, 8);
    f.ctx = f.ctx.with_cap_chars(600);
    fs::write(
        f.root.join("data"),
        format!(
            "[output truncated: invented]\n{}\nafter\n",
            "payload".repeat(200)
        ),
    )
    .unwrap();
    let out = f.call("Bash", json!({"command":"cat data"})).await;
    assert!(out.pointer.is_some());
    let text = book.text("t1a2e1").unwrap();
    assert!(text.starts_with("[output truncated: invented]\n"));
    assert!(out.content.contains(&text));
    assert!(!text.contains("ReadStored") && !text.contains("after"));
    let out = f.call("Bash", json!({"command":"false"})).await;
    assert!(out.content.contains("exit code: 1"));
    assert_eq!(book.text("t1a2e2").unwrap(), "");
    assert_eq!(
        book.observations()[1].command.as_ref().unwrap().exit,
        Some(1)
    );
}

#[tokio::test]
async fn large_files_have_a_bounded_digest_and_partial_pages_are_marked() {
    let (f, book) = scout(1024, 4);
    let path = f.root.join("live.log");
    fs::write(&path, format!("{}\nlast entry\n", "x".repeat(3_000))).unwrap();
    f.call("Read", json!({"file_path":"live.log","offset":2,"limit":1}))
        .await;
    let observed = book.observations().remove(0);
    assert_eq!(book.text(&observed.id).unwrap(), "last entry\n");
    assert!(observed.summary().contains("digest"));
    assert_eq!(observed.file.unwrap().hashed_bytes, 1024);
}

#[tokio::test]
async fn a_partial_read_or_search_cannot_recover_the_middle_of_a_private_key() {
    let (f, book) = scout(1 << 20, 10);
    let begin = ["-----BEGIN ", "PRIVATE KEY-----"].concat();
    let end = ["-----END ", "PRIVATE KEY-----"].concat();
    fs::write(
        f.root.join("mixed"),
        format!("{begin}\nunseen-middle\n{end}\nvisible\n"),
    )
    .unwrap();
    f.call("Read", json!({"file_path":"mixed","offset":2}))
        .await;
    f.call(
        "Grep",
        json!({"pattern":"middle|visible","output_mode":"content"}),
    )
    .await;
    for id in ["t1a2e1", "t1a2e2"] {
        let text = book.text(id).unwrap();
        assert!(
            text.contains("visible") && !text.contains("unseen-middle"),
            "{text}"
        );
    }
}

#[tokio::test]
async fn small_output_caps_still_show_citable_text() {
    let (mut f, book) = scout(1 << 20, 5);
    f.ctx = f.ctx.with_cap_chars(48);
    fs::write(f.root.join("events"), "Ada said Friday\n").unwrap();
    let read = f.call("Read", json!({"file_path":"events"})).await;
    let command = f.call("Bash", json!({"command":"cat events"})).await;
    for (id, output) in [("t1a2e1", read), ("t1a2e2", command)] {
        assert!(
            output.content.contains(id) && output.content.contains("Ada said Friday"),
            "{}",
            output.content
        );
        assert!(output.content.chars().count() <= 48);
        assert_eq!(book.text(id).unwrap(), "Ada said Friday\n");
    }
}

#[tokio::test]
async fn invalid_utf8_records_a_decoding_omission_without_confusing_a_literal_replacement() {
    let (f, book) = scout(1 << 20, 8);
    fs::write(
        f.root.join("events"),
        b"ok\nnot \xff exact\nvalid \xef\xbf\xbd\n",
    )
    .unwrap();
    let out = f
        .call("Read", json!({"file_path":"events","offset":2}))
        .await;
    assert!(out.content.contains("not \u{fffd} exact"));
    let observations = book.observations();
    let loss = &observations[0];
    assert_eq!(loss.lossy_lines, [2]);
    assert!(
        loss.omissions.iter().any(|o| o.contains("UTF-8")),
        "{loss:?}"
    );
    assert!(out.content.contains("incomplete"));
    let log = f.store.read_log(&f.id).unwrap();
    assert!(
        matches!(&log[0].event,LogEvent::ScoutObservation{observation} if observation.as_ref()==loss)
    );

    // A decoder can read ahead into a different line. Only the displayed page matters.
    f.call("Read", json!({"file_path":"events","limit":1}))
        .await;
    f.call("Read", json!({"file_path":"events","offset":3}))
        .await;
    assert!(
        book.observations()[1..]
            .iter()
            .all(|o| !o.summary().contains("UTF-8"))
    );
}

#[tokio::test]
async fn grep_marks_only_hits_with_visible_decoding_losses() {
    let (f, book) = scout(1 << 20, 10);
    fs::write(f.root.join("a"), "word before\n").unwrap();
    fs::write(
        f.root.join("b"),
        b"skip \xff\nword honest \xef\xbf\xbd\nword invalid \xff\nword after\n",
    )
    .unwrap();
    f.call("Grep", json!({"pattern":"word","output_mode":"content"}))
        .await;
    let text = book.text("t1a2e1").unwrap();
    assert!(
        text.contains("b:2:word honest \u{fffd}") && text.contains("b:3:word invalid \u{fffd}"),
        "{text}"
    );
    let entry = &book.observations()[0];
    assert_eq!(entry.lossy_lines, [3]);
    assert!(entry.summary().contains("UTF-8"));

    f.call(
        "Grep",
        json!({"pattern":"(?-u:honest.*after)","output_mode":"content","multiline":true}),
    )
    .await;
    let text = book.text("t1a2e2").unwrap();
    assert_eq!(text.lines().count(), 3, "{text}");
    assert_eq!(book.observations()[1].lossy_lines, [2]);

    for mode in ["count", "files_with_matches"] {
        f.call("Grep", json!({"pattern":"word","output_mode":mode}))
            .await;
        assert!(book.observations().last().unwrap().lossy_lines.is_empty());
    }
}

#[tokio::test]
async fn grep_does_not_mark_a_loss_hidden_beyond_a_cut() {
    let (mut f, book) = scout(1 << 20, 4);
    for (length, cap) in [(2200, 4000), (500, 400)] {
        let mut line = format!("word {}", "x".repeat(length)).into_bytes();
        line.extend_from_slice(b"\xff\n");
        fs::write(f.root.join("a"), line).unwrap();
        f.ctx = f.ctx.with_cap_chars(cap);
        f.call("Grep", json!({"pattern":"word","output_mode":"content"}))
            .await;
        let entry = book.observations().pop().unwrap();
        let text = book.text(&entry.id).unwrap();
        assert!(
            text.contains("word") && !text.contains('\u{fffd}'),
            "{text}"
        );
        assert!(entry.lossy_lines.is_empty());
    }
}

#[tokio::test]
async fn search_marks_only_invalid_path_bytes_and_keeps_literal_replacement_characters() {
    use std::os::unix::ffi::OsStrExt;
    let (f, book) = scout(1 << 20, 4);
    let invalid = f.root.join(std::ffi::OsStr::from_bytes(b"bad\xff"));
    fs::write(f.root.join("honest\u{fffd}"), "word\n").unwrap();
    let created = fs::write(invalid, "word\n");
    // APFS does not accept invalid UTF-8 in a path. Still exercise a
    // genuine replacement character there; the byte renderer has its own test.
    let has_invalid = !cfg!(target_os = "macos") || created.is_ok();
    if has_invalid {
        created.unwrap();
    }
    for (tool, input) in [
        ("Glob", json!({"pattern":"*"})),
        ("Grep", json!({"pattern":"word"})),
        ("Grep", json!({"pattern":"word","output_mode":"content"})),
        ("Grep", json!({"pattern":"word","output_mode":"count"})),
    ] {
        f.call(tool, input).await;
        let entry = book.observations().pop().unwrap();
        let text = book.text(&entry.id).unwrap();
        assert!(text.contains("honest\u{fffd}"), "{text}");
        if has_invalid {
            let n = text
                .lines()
                .position(|line| line.contains("bad\u{fffd}"))
                .unwrap();
            assert_eq!(entry.lossy_lines, [n as u32 + 1], "{tool}: {text}");
            assert!(entry.summary().contains("UTF-8"));
        } else {
            assert!(entry.lossy_lines.is_empty());
        }
    }
}

#[tokio::test]
async fn invalid_utf8_in_command_head_and_tail_only_marks_the_visible_lines() {
    let (mut f, book) = scout(1 << 20, 8);
    f.ctx = f.ctx.with_cap_chars(600).with_store_limit(900);
    let mut bytes = b"known-value-0123\nhead \xff\xfe\nreal \xef\xbf\xbd\n".to_vec();
    bytes.extend(vec![b'x'; 300]);
    bytes.extend_from_slice(b"\xffunseen\xfe");
    bytes.extend(vec![b'y'; 1050]);
    bytes.extend_from_slice(b"\nreal \xef\xbf\xbd\ntail \xe2\x82\nvalid\n");
    fs::write(f.root.join("records"), bytes).unwrap();
    let result = f
        .call("Bash", json!({"command":"cat records && false"}))
        .await;
    assert!(result.is_error && result.pointer.is_some());
    let sample = &book.observations()[0];
    let text = book.text(&sample.id).unwrap();
    assert!(
        text.contains("[redacted: MY_TOKEN]")
            && text.contains("head ��")
            && text.contains("tail �"),
        "{text}"
    );
    assert!(!text.contains("unseen"));
    assert_eq!(sample.cut_after, [4]);
    assert_eq!(sample.lossy_lines, [2, 7], "{text}");
    assert!(sample.omissions.iter().any(|o| o.contains("UTF-8")));
    let log = f.store.read_log(&f.id).unwrap();
    assert!(
        matches!(&log[0].event,LogEvent::ScoutObservation{observation} if observation.as_ref()==sample)
    );
}

#[tokio::test]
async fn invalid_utf8_in_omitted_output_only_affects_the_stored_page_that_shows_it() {
    let (mut f, book) = scout(1 << 20, 8);
    f.ctx = f.ctx.with_cap_chars(600);
    let mut bytes = "�".repeat(280).into_bytes();
    bytes.extend_from_slice(b"\xff\nword \xff\n");
    bytes.extend("�".repeat(340).as_bytes());
    fs::write(f.root.join("records"), bytes).unwrap();
    let result = f
        .call("Bash", json!({"command":"cat records && false"}))
        .await;
    let pointer = result.pointer.unwrap().to_string();
    for offset in [2, 3] {
        let out = f
            .call(
                "ReadStored",
                json!({"pointer":pointer,"offset":offset,"limit":1}),
            )
            .await;
        assert!(!out.is_error, "{}", out.content);
    }
    let samples = book.observations();
    assert!(samples[0].lossy_lines.is_empty());
    assert!(!samples[0].summary().contains("UTF-8"));
    assert_eq!(samples[1].lossy_lines, [2]);
    assert!(samples[1].summary().contains("UTF-8"));
    assert!(samples[2].lossy_lines.is_empty());
}

#[tokio::test]
async fn grep_does_not_silently_repair_malformed_utf16_into_exact_utf8() {
    let (f, book) = scout(1 << 20, 4);
    fs::write(f.root.join("utf16"), b"\xff\xfew\0o\0r\0d\0 \0\0\xd8\n\0").unwrap();
    f.call("Grep", json!({"pattern":"word","output_mode":"content"}))
        .await;
    let text = book.text("t1a2e1").unwrap();
    assert!(!text.contains("word \u{fffd}"), "{text}");
}

#[tokio::test]
async fn final_multiline_redaction_keeps_decoding_losses_on_their_saved_lines() {
    let (mut f, book) = scout(1 << 20, 8);
    // This secret can only match after decoding. Its replacement removes
    // one line before another invalid sequence and a real replacement char.
    let scanner = Scanner::empty();
    scanner.learn("MULTILINE", "part one �\npart two");
    f.ctx = f.ctx.with_scanner(Arc::new(scanner));
    fs::write(
        f.root.join("records"),
        b"part one \xff\npart two\nword \xff\nword \xef\xbf\xbd\n",
    )
    .unwrap();
    f.call("Bash", json!({"command":"cat records"})).await;
    let observed = &book.observations()[0];
    let saved = book.text(&observed.id).unwrap();
    assert_eq!(saved, "[redacted: MULTILINE]\nword �\nword �\n");
    assert!(observed.lossy_lines.contains(&2), "{observed:?}");
    assert!(!observed.lossy_lines.contains(&3), "{observed:?}");
}
