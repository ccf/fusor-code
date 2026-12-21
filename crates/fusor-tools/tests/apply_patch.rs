//! apply_patch: OpenAI's file-edit tool, with V4A diffs.

mod common;

use std::fs;
use std::path::Path;

use fusor_protocol::{ModelRef, ProviderId};
use fusor_tools::ToolRegistry;
use serde_json::json;

fn luna() -> ModelRef {
    ModelRef {
        provider: ProviderId::OpenAi,
        model: "gpt-6-luna".into(),
    }
}

fn fixture() -> common::Fixture {
    let mut f = common::fixture();
    f.reg = ToolRegistry::sidekick_for(&luna());
    f
}

#[tokio::test]
async fn records_patch_operations_including_binary_deletion_and_reversal() {
    let mut f = fixture();
    f.ctx.record_edits(true);
    let recording = f.ctx.edit_recording().unwrap();
    fs::write(f.root.join("existing"), b"old\n").unwrap();
    fs::write(f.root.join("deleted"), [0xff, 0]).unwrap();
    for (op, path, diff) in [
        ("create_file", "src/new", "+new\n"),
        ("update_file", "existing", "@@\n-old\n+updated\n"),
        ("delete_file", "deleted", ""),
    ] {
        let out = f
            .call("apply_patch", json!({"type":op, "path":path, "diff":diff}))
            .await;
        assert!(!out.is_error, "{}", out.content);
    }
    let edits = recording.recorded_edits();
    assert_eq!(edits.len(), 3);
    let created = &edits[Path::new("src/new")];
    assert_eq!(created.before, None);
    assert_eq!(created.after.as_deref(), Some(&b"new\n"[..]));
    let updated = &edits[Path::new("existing")];
    assert_eq!(updated.before.as_deref(), Some(&b"old\n"[..]));
    assert_eq!(updated.after.as_deref(), Some(&b"updated\n"[..]));
    let deleted = &edits[Path::new("deleted")];
    assert_eq!(deleted.before.as_deref(), Some(&[0xff, 0][..]));
    assert_eq!(deleted.after, None);
    let out = f
        .call(
            "apply_patch",
            json!({"type":"delete_file", "path":"src/new"}),
        )
        .await;
    assert!(!out.is_error);
    assert_eq!(recording.recorded_edits().len(), 2);
    assert!(recording.omitted_edits().is_empty());
}

#[tokio::test]
async fn missing_originals_never_become_creations_or_later_edits() {
    let mut f = fixture();
    f.ctx.record_edits(true);
    fs::File::create(f.root.join("large"))
        .unwrap()
        .set_len(fusor_git::Caps::default().per_file + 1)
        .unwrap();
    fs::write(f.root.join("target"), "old\n").unwrap();
    std::os::unix::fs::symlink("target", f.root.join("link")).unwrap();
    for input in [
        json!({"type":"delete_file", "path":"large"}),
        json!({"type":"create_file", "path":"large", "diff":"+new\n"}),
        json!({"type":"update_file", "path":"link", "diff":"@@\n-old\n+mid\n"}),
        json!({"type":"update_file", "path":"target", "diff":"@@\n-mid\n+new\n"}),
    ] {
        let out = f.call("apply_patch", input).await;
        assert!(!out.is_error, "{}", out.content);
    }
    let recording = f.ctx.edit_recording().unwrap();
    assert!(recording.recorded_edits().is_empty());
    assert_eq!(
        recording.omitted_edits(),
        ["large", "link", "target"].map(Path::new)
    );
}

#[tokio::test]
async fn v4a_update_applies_hunks_with_context() {
    let f = fixture();
    let p = f.root.join("fib.py");
    fs::write(
        &p,
        "def fib(n):\n    if n <= 1:\n        return n\n    return fib(n-1) + fib(n-2)\n\n\
         def main():\n    print(fib(10))\n",
    )
    .unwrap();
    let diff = "@@\n-def fib(n):\n+def fibonacci(n):\n     if n <= 1:\n         return n\n\
                -    return fib(n-1) + fib(n-2)\n+    return fibonacci(n-1) + fibonacci(n-2)\n\
                @@ def main():\n-    print(fib(10))\n+    print(fibonacci(10))\n";
    let out = f
        .call(
            "apply_patch",
            json!({"type": "update_file", "path": "fib.py", "diff": diff}),
        )
        .await;
    assert!(!out.is_error, "{}", out.content);
    assert_eq!(
        fs::read_to_string(&p).unwrap(),
        "def fibonacci(n):\n    if n <= 1:\n        return n\n    return fibonacci(n-1) + \
         fibonacci(n-2)\n\ndef main():\n    print(fibonacci(10))\n"
    );
}

#[tokio::test]
async fn v4a_create_and_delete() {
    let f = fixture();
    let out = f
        .call(
            "apply_patch",
            json!({"type": "create_file", "path": "src/new.txt", "diff": "+hello\n+world\n"}),
        )
        .await;
    assert!(!out.is_error, "{}", out.content);
    let p = f.root.join("src/new.txt");
    assert_eq!(fs::read_to_string(&p).unwrap(), "hello\nworld\n");

    let out = f
        .call(
            "apply_patch",
            json!({"type": "delete_file", "path": "src/new.txt"}),
        )
        .await;
    assert!(!out.is_error, "{}", out.content);
    assert!(!p.exists());

    // A create diff whose lines do not all add is refused.
    let out = f
        .call(
            "apply_patch",
            json!({"type": "create_file", "path": "bad.txt", "diff": "+ok\n-no\n"}),
        )
        .await;
    assert!(out.is_error);
    assert!(!f.root.join("bad.txt").exists());
}

#[tokio::test]
async fn v4a_mismatched_context_fails_without_writing() {
    let f = fixture();
    let p = f.root.join("a.txt");
    let before = "one\ntwo\nthree\nfour\n";
    fs::write(&p, before).unwrap();
    // The first hunk matches; the second does not, so neither is written.
    let diff = "@@\n one\n-two\n+TWO\n@@\n three\n-five\n+FIVE\n";
    let out = f
        .call(
            "apply_patch",
            json!({"type": "update_file", "path": "a.txt", "diff": diff}),
        )
        .await;
    assert!(out.is_error);
    assert!(out.content.contains("hunk 2"), "{}", out.content);
    assert_eq!(fs::read_to_string(&p).unwrap(), before);
}

#[test]
fn sidekick_for_offers_apply_patch_to_openai_models() {
    let names =
        |r: &ToolRegistry| -> Vec<String> { r.specs().into_iter().map(|s| s.name).collect() };
    let gpt = names(&ToolRegistry::sidekick_for(&luna()));
    let routed = names(&ToolRegistry::sidekick_for(&ModelRef {
        provider: ProviderId::OpenRouter,
        model: "openai/gpt-6-luna".into(),
    }));
    let claude = names(&ToolRegistry::sidekick_for(&ModelRef {
        provider: ProviderId::Anthropic,
        model: "claude-haiku-5-5".into(),
    }));
    let other = names(&ToolRegistry::sidekick_for(&ModelRef {
        provider: ProviderId::OpenRouter,
        model: "anthropic/claude-haiku-5-5".into(),
    }));
    for n in [&gpt, &routed] {
        assert!(n.contains(&"apply_patch".to_string()), "{n:?}");
        assert!(!n.contains(&"Edit".to_string()) && !n.contains(&"Write".to_string()));
    }
    assert_eq!(claude, names(&ToolRegistry::sidekick_default()));
    assert_eq!(other, claude);
}
