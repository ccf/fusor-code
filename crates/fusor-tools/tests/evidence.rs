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
