//! apply_patch: OpenAI's file-edit tool, with V4A diffs.

mod common;

use std::fs;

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
