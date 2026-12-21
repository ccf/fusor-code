use std::fs::{self, File};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use fusor_protocol::{
    CacheIntent, CacheTier, Effort, ModelRef, ProviderId, SessionMeta, Timestamp,
};
use fusor_store::SessionStore;
use fusor_tools::{ToolCtx, ToolOutput, ToolRegistry};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

/// A temporary project with its own store, home and Fusor directory.
struct Fixture {
    _tmp: TempDir,
    root: std::path::PathBuf,
    ctx: ToolCtx,
    reg: ToolRegistry,
}

fn fixture() -> Fixture {
    let tmp = tempfile::tempdir().unwrap();
    let base = fs::canonicalize(tmp.path()).unwrap();
    let root = base.join("project");
    fs::create_dir(&root).unwrap();
    let store = Arc::new(SessionStore::open(&base.join("fusor")).unwrap());
    let meta = SessionMeta {
        created_at: Timestamp::now(),
        cwd: root.clone(),
        project_root: root.clone(),
        model: ModelRef {
            provider: ProviderId::Anthropic,
            model: "claude-opus-5-5".into(),
        },
        effort: Effort::Medium,
        cache_intent: CacheIntent::Long,
        cache_tier: CacheTier::H1,
        unattended: true,
        fusor_version: "0.0.1".into(),
        parent: None,
        role: fusor_protocol::AgentRole::Lead,
        approve_exec_config: false,
    };
    let (_id, lock) = store.create_session(&meta).unwrap();
    let ctx = ToolCtx::new(
        root.clone(),
        base.join("home"),
        base.join("fusor"),
        store,
        Arc::new(lock),
        CancellationToken::new(),
    );
    Fixture {
        _tmp: tmp,
        root,
        ctx,
        reg: ToolRegistry::m0_default(),
    }
}

impl Fixture {
    async fn call(&self, tool: &str, input: Value) -> ToolOutput {
        self.reg
            .get(tool)
            .unwrap_or_else(|| panic!("no tool {tool}"))
            .call(input, &self.ctx)
            .await
    }

    fn path(&self, rel: &str) -> String {
        self.root.join(rel).to_string_lossy().into_owned()
    }

    fn write(&self, rel: &str, bytes: impl AsRef<[u8]>) {
        let p = self.root.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, bytes).unwrap();
    }

    async fn read_ok(&self, rel: &str) {
        let out = self
            .call("Read", json!({"file_path": self.path(rel)}))
            .await;
        assert!(!out.is_error, "read {rel}: {}", out.content);
    }
}

fn props(spec: &fusor_protocol::ToolSpec) -> Vec<String> {
    let mut v: Vec<String> = spec.input_schema["properties"]
        .as_object()
        .unwrap()
        .keys()
        .cloned()
        .collect();
    v.sort();
    v
}

fn sorted(xs: &[&str]) -> Vec<String> {
    let mut v: Vec<String> = xs.iter().map(|s| s.to_string()).collect();
    v.sort();
    v
}

#[tokio::test]
async fn records_the_first_original_and_last_successful_write_only_when_requested() {
    let mut f = fixture();
    let write = |content: &str| json!({"file_path": "./text", "content": content});
    assert!(!f.call("Write", write("old\r\n")).await.is_error);
    assert!(f.ctx.edit_recording().is_none());

    f.ctx.record_edits(true);
    let recording = f.ctx.edit_recording().unwrap();
    let edit = |old: &str, new: &str| json!({"file_path": f.path("text"), "old_string": old, "new_string": new});
    assert!(!f.call("Edit", edit("old", "mid\nline")).await.is_error);
    let edits = recording.recorded_edits();
    let first = &edits[Path::new("text")];
    assert_eq!(first.before.as_deref(), Some(&b"old\r\n"[..]));
    assert_eq!(first.after.as_deref(), Some(&b"mid\r\nline\r\n"[..]));

    assert!(!f.call("Write", write("last")).await.is_error);
    f.write("text", "concurrent change");
    assert!(f.call("Write", write("failed")).await.is_error);
    let edits = recording.recorded_edits();
    let last = &edits[Path::new("text")];
    assert_eq!(last.before, first.before);
    assert_eq!(last.after.as_deref(), Some(&b"last"[..]));

    f.ctx.record_edits(true);
    let next = f.ctx.edit_recording().unwrap();
    assert!(next.recorded_edits().is_empty());
    f.read_ok("text").await;
    assert!(!f.call("Write", write("new")).await.is_error);
    let edits = next.recorded_edits();
    assert_eq!(
        edits[Path::new("text")].before.as_deref(),
        Some(&b"concurrent change"[..])
    );
    assert!(!f.call("Write", write("concurrent change")).await.is_error);
    assert!(next.recorded_edits().is_empty());
    f.ctx.record_edits(false);
    assert!(!f.call("Write", write("off")).await.is_error);
    assert!(f.ctx.edit_recording().is_none());
    assert_eq!(
        recording.recorded_edits()[Path::new("text")].after,
        last.after
    );
}

#[tokio::test]
async fn recording_accepts_both_checkout_root_spellings_but_no_links_below_it() {
    use std::os::unix::fs::symlink;

    let mut f = fixture();
    let alias = f.root.with_file_name("alias");
    symlink(&f.root, &alias).unwrap();
    f.ctx = ToolCtx::new(
        alias.clone(),
        f.ctx.home.clone(),
        f.ctx.fusor_dir.clone(),
        f.ctx.store.clone(),
        f.ctx.lock.clone(),
        CancellationToken::new(),
    );
    // A lead can start in an uncanonicalized subdirectory.
    fs::create_dir(f.root.join("src")).unwrap();
    *f.ctx.cwd.lock().unwrap() = alias.join("src");
    f.ctx.record_edits(true);
    let recording = f.ctx.edit_recording().unwrap();
    f.write("src/existing", "old");
    f.read_ok("src/existing").await;
    for file in [
        Path::new("existing").to_owned(),
        alias.join("new"),
        f.root.join("real"),
    ] {
        let out = f
            .call("Write", json!({"file_path":file,"content":"updated"}))
            .await;
        assert!(!out.is_error, "{}", out.content);
    }
    let files = recording.recorded_edits();
    assert!(recording.omitted_edits().is_empty());
    assert_eq!(
        files[Path::new("src/existing")].before.as_deref(),
        Some(b"old".as_slice())
    );
    for key in ["src/existing", "new", "real"] {
        assert_eq!(
            files[Path::new(key)].after.as_deref(),
            Some(b"updated".as_slice())
        );
    }

    symlink("src", f.root.join("inner")).unwrap();
    let out = f
        .call(
            "Write",
            json!({"file_path":alias.join("inner/linked"),"content":"omit"}),
        )
        .await;
    assert!(!out.is_error);
    assert_eq!(recording.recorded_edits().len(), 3);
    assert_eq!(
        recording.omitted_edits(),
        [Path::new("inner/linked"), Path::new("src/linked")]
    );
}

#[test]
fn tool_specs_use_documented_names_and_fields() {
    let specs = ToolRegistry::m0_default().specs();
    let names: Vec<&str> = specs.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(
        names,
        [
            "Read",
            "Write",
            "Edit",
            "Glob",
            "Grep",
            "Bash",
            "ReadStored"
        ]
    );
    // `column` continues an enveloped takeover read mid-line (Ruling S34).
    assert_eq!(
        props(&specs[0]),
        sorted(&["file_path", "offset", "limit", "column"])
    );
    assert_eq!(props(&specs[1]), sorted(&["file_path", "content"]));
    assert_eq!(
        props(&specs[2]),
        sorted(&["file_path", "old_string", "new_string", "replace_all"])
    );
    assert_eq!(props(&specs[3]), sorted(&["pattern", "path"]));
    assert_eq!(
        props(&specs[4]),
        sorted(&["pattern", "path", "glob", "output_mode", "-i", "multiline"])
    );
    for s in &specs {
        assert_eq!(s.input_schema["type"], "object");
        assert_eq!(s.input_schema["additionalProperties"], false);
        assert!(!s.description.is_empty());
    }
    let required = |i: usize| specs[i].input_schema["required"].clone();
    assert_eq!(required(0), json!(["file_path"]));
    assert_eq!(required(1), json!(["file_path", "content"]));
    assert_eq!(
        required(2),
        json!(["file_path", "old_string", "new_string"])
    );
    assert_eq!(required(3), json!(["pattern"]));
    assert_eq!(required(4), json!(["pattern"]));
    assert_eq!(
        props(&specs[5]),
        sorted(&["command", "description", "timeout", "run_in_background"])
    );
    assert_eq!(
        props(&specs[6]),
        sorted(&["pointer", "offset", "limit", "column"])
    );
    assert_eq!(required(5), json!(["command"]));
    assert_eq!(required(6), json!(["pointer"]));
    let reg = ToolRegistry::m0_default();
    for n in names {
        assert_eq!(reg.get(n).unwrap().name(), n);
    }
    assert!(reg.get("Shell").is_none());
}

#[tokio::test]
async fn read_numbers_lines_and_honours_offset_limit() {
    let f = fixture();
    // Short lines, so 2,000 of them fit under the 30,000-character cap.
    let text: String = (1..=2500).map(|i| format!("l{i}\n")).collect();
    f.write("a.txt", &text);

    let out = f.call("Read", json!({"file_path": f.path("a.txt")})).await;
    assert!(!out.is_error, "{}", out.content);
    let lines: Vec<&str> = out.content.lines().collect();
    assert_eq!(lines[0], "     1\tl1");
    assert_eq!(lines.len(), 2000);
    assert_eq!(lines[1999], "  2000\tl2000");
    assert!(!out.content.contains("l2001"));
    assert!(out.pointer.is_none());

    let out = f
        .call(
            "Read",
            json!({"file_path": f.path("a.txt"), "offset": 10, "limit": 3}),
        )
        .await;
    assert!(!out.is_error, "{}", out.content);
    assert_eq!(
        out.content.lines().collect::<Vec<_>>(),
        ["    10\tl10", "    11\tl11", "    12\tl12"]
    );

    // A relative path resolves against the working directory.
    let out = f
        .call("Read", json!({"file_path": "a.txt", "limit": 1}))
        .await;
    assert_eq!(out.content.trim_end(), "     1\tl1");

    // A missing file is an error result, not a panic.
    let out = f
        .call("Read", json!({"file_path": f.path("nope.txt")}))
        .await;
    assert!(out.is_error);

    // A successful read records the canonical path.
    let canon = fs::canonicalize(f.root.join("a.txt")).unwrap();
    assert!(f.ctx.has_read(&canon));
}

#[tokio::test]
async fn read_refuses_binary_and_large_without_range() {
    let f = fixture();
    // 300 KiB of text in one line plus short lines.
    let mut big = "x".repeat(300 * 1024);
    big.push('\n');
    big.push_str("second\n");
    f.write("big.txt", &big);

    let out = f
        .call("Read", json!({"file_path": f.path("big.txt")}))
        .await;
    assert!(out.is_error);
    assert!(out.content.contains("offset"), "{}", out.content);
    assert!(out.content.contains("limit"), "{}", out.content);
    assert!(out.content.len() < 1000);
    let canon = fs::canonicalize(f.root.join("big.txt")).unwrap();
    assert!(!f.ctx.has_read(&canon));

    // With a range the read succeeds and the result stays under the 30,000-character cap.
    let out = f
        .call(
            "Read",
            json!({"file_path": f.path("big.txt"), "offset": 1, "limit": 2}),
        )
        .await;
    assert!(!out.is_error, "{}", out.content);
    assert!(out.content.chars().count() <= 30_000);
    assert!(out.content.contains("     2\tsecond"), "{}", out.content);
    assert!(f.ctx.has_read(&canon));

    // Many lines, each long: the result still stays under the cap.
    let wide: String = (0..2000)
        .map(|_| format!("{}\n", "y".repeat(1000)))
        .collect();
    f.write("wide.txt", &wide);
    let out = f
        .call(
            "Read",
            json!({"file_path": f.path("wide.txt"), "limit": 2000}),
        )
        .await;
    assert!(!out.is_error, "{}", out.content);
    assert!(
        out.content.chars().count() <= 30_000,
        "{}",
        out.content.len()
    );
    assert!(
        out.content.contains("continue with offset"),
        "{}",
        out.content
    );

    // A NUL byte in the first 8 KiB is refused as binary, with or without a range.
    let mut bin = b"text".to_vec();
    bin.push(0);
    bin.extend_from_slice(b"more");
    f.write("bin.dat", &bin);
    for input in [
        json!({"file_path": f.path("bin.dat")}),
        json!({"file_path": f.path("bin.dat"), "offset": 1, "limit": 1}),
    ] {
        let out = f.call("Read", input).await;
        assert!(out.is_error);
        assert!(out.content.contains("binary"), "{}", out.content);
    }
}

#[tokio::test]
async fn unknown_input_field_is_an_error_result() {
    let f = fixture();
    f.write("a.txt", "a\n");
    let p = f.path("a.txt");
    for (tool, mut input) in [
        ("Read", json!({"file_path": p})),
        ("Write", json!({"file_path": p, "content": "b"})),
        (
            "Edit",
            json!({"file_path": p, "old_string": "a", "new_string": "b"}),
        ),
        ("Glob", json!({"pattern": "*"})),
        ("Grep", json!({"pattern": "a"})),
    ] {
        input["bogus"] = json!(1);
        let out = f.call(tool, input).await;
        assert!(out.is_error, "{tool}");
        assert!(
            out.content.contains("unknown field"),
            "{tool}: {}",
            out.content
        );
        assert!(out.content.contains("bogus"), "{tool}: {}", out.content);
        // The provider's marker for unparseable tool input.
        let out = f
            .call(tool, json!({"__invalid_json__": "{\"file_path\": \"a"}))
            .await;
        assert!(out.is_error, "{tool}");
        assert!(
            out.content.contains("__invalid_json__"),
            "{tool}: {}",
            out.content
        );
    }
    assert_eq!(fs::read_to_string(f.root.join("a.txt")).unwrap(), "a\n");
    // A wrong type is a serde error too.
    let out = f
        .call(
            "Read",
            json!({"file_path": f.path("a.txt"), "limit": "ten"}),
        )
        .await;
    assert!(out.is_error);
    assert!(out.content.contains("invalid type"), "{}", out.content);
}

#[tokio::test]
async fn edit_requires_prior_read() {
    let f = fixture();
    f.write("a.txt", "hello\n");
    let edit = json!({"file_path": f.path("a.txt"), "old_string": "hello", "new_string": "bye"});
    let out = f.call("Edit", edit.clone()).await;
    assert!(out.is_error);
    assert!(out.content.contains("Read"), "{}", out.content);
    assert_eq!(fs::read_to_string(f.root.join("a.txt")).unwrap(), "hello\n");

    f.read_ok("a.txt").await;
    let out = f.call("Edit", edit).await;
    assert!(!out.is_error, "{}", out.content);
    assert_eq!(fs::read_to_string(f.root.join("a.txt")).unwrap(), "bye\n");

    // old_string equal to new_string is an error.
    let out = f
        .call(
            "Edit",
            json!({"file_path": f.path("a.txt"), "old_string": "bye", "new_string": "bye"}),
        )
        .await;
    assert!(out.is_error);
    assert_eq!(fs::read_to_string(f.root.join("a.txt")).unwrap(), "bye\n");
}

#[tokio::test]
async fn edit_requires_unique_match_unless_replace_all() {
    let f = fixture();
    f.write("a.txt", "foo bar foo\n");
    f.read_ok("a.txt").await;

    let out = f
        .call(
            "Edit",
            json!({"file_path": f.path("a.txt"), "old_string": "foo", "new_string": "baz"}),
        )
        .await;
    assert!(out.is_error);
    assert!(out.content.contains('2'), "{}", out.content);
    assert_eq!(
        fs::read_to_string(f.root.join("a.txt")).unwrap(),
        "foo bar foo\n"
    );

    let out = f
        .call(
            "Edit",
            json!({"file_path": f.path("a.txt"), "old_string": "missing", "new_string": "x"}),
        )
        .await;
    assert!(out.is_error);
    assert!(out.content.contains("not found"), "{}", out.content);

    let out = f
        .call(
            "Edit",
            json!({"file_path": f.path("a.txt"), "old_string": "foo", "new_string": "baz", "replace_all": true}),
        )
        .await;
    assert!(!out.is_error, "{}", out.content);
    assert_eq!(
        fs::read_to_string(f.root.join("a.txt")).unwrap(),
        "baz bar baz\n"
    );

    let out = f
        .call(
            "Edit",
            json!({"file_path": f.path("a.txt"), "old_string": "bar", "new_string": "qux"}),
        )
        .await;
    assert!(!out.is_error, "{}", out.content);
    assert_eq!(
        fs::read_to_string(f.root.join("a.txt")).unwrap(),
        "baz qux baz\n"
    );
}

#[tokio::test]
async fn edit_preserves_crlf() {
    let f = fixture();
    f.write("crlf.txt", "a\r\nb\r\n");
    f.read_ok("crlf.txt").await;
    let out = f
        .call(
            "Edit",
            json!({"file_path": f.path("crlf.txt"), "old_string": "a\nb", "new_string": "x\ny"}),
        )
        .await;
    assert!(!out.is_error, "{}", out.content);
    assert_eq!(fs::read(f.root.join("crlf.txt")).unwrap(), b"x\r\ny\r\n");

    // A literal single-line match in a CRLF file still writes new lines as CRLF.
    f.write("crlf2.txt", "a\r\nb\r\n");
    f.read_ok("crlf2.txt").await;
    let out = f
        .call(
            "Edit",
            json!({"file_path": f.path("crlf2.txt"), "old_string": "a", "new_string": "x\ny"}),
        )
        .await;
    assert!(!out.is_error, "{}", out.content);
    assert_eq!(
        fs::read(f.root.join("crlf2.txt")).unwrap(),
        b"x\r\ny\r\nb\r\n"
    );

    // `old_string` already in CRLF form, `new_string` in LF form.
    f.write("crlf3.txt", "a\r\nb\r\n");
    f.read_ok("crlf3.txt").await;
    let out = f
        .call(
            "Edit",
            json!({"file_path": f.path("crlf3.txt"), "old_string": "a\r\nb", "new_string": "x\ny"}),
        )
        .await;
    assert!(!out.is_error, "{}", out.content);
    assert_eq!(fs::read(f.root.join("crlf3.txt")).unwrap(), b"x\r\ny\r\n");

    // An LF file stays LF.
    f.write("lf.txt", "a\nb\n");
    f.read_ok("lf.txt").await;
    let out = f
        .call(
            "Edit",
            json!({"file_path": f.path("lf.txt"), "old_string": "a\nb", "new_string": "x\ny"}),
        )
        .await;
    assert!(!out.is_error, "{}", out.content);
    assert_eq!(fs::read(f.root.join("lf.txt")).unwrap(), b"x\ny\n");
}

#[tokio::test]
async fn edit_rejects_non_utf8() {
    let f = fixture();
    let bytes = b"caf\xe9 latin-1\n";
    f.write("latin1.txt", bytes);
    f.read_ok("latin1.txt").await;
    let out = f
        .call(
            "Edit",
            json!({"file_path": f.path("latin1.txt"), "old_string": "latin", "new_string": "x"}),
        )
        .await;
    assert!(out.is_error);
    assert!(out.content.contains("UTF-8"), "{}", out.content);
    assert_eq!(fs::read(f.root.join("latin1.txt")).unwrap(), bytes);
}

#[tokio::test]
async fn write_creates_parents_and_requires_read_to_overwrite() {
    let f = fixture();
    let out = f
        .call(
            "Write",
            json!({"file_path": f.path("deep/er/new.txt"), "content": "one\n"}),
        )
        .await;
    assert!(!out.is_error, "{}", out.content);
    assert_eq!(
        fs::read_to_string(f.root.join("deep/er/new.txt")).unwrap(),
        "one\n"
    );

    f.write("old.txt", "keep\n");
    let out = f
        .call(
            "Write",
            json!({"file_path": f.path("old.txt"), "content": "new\n"}),
        )
        .await;
    assert!(out.is_error);
    assert!(out.content.contains("Read"), "{}", out.content);
    assert_eq!(
        fs::read_to_string(f.root.join("old.txt")).unwrap(),
        "keep\n"
    );

    f.read_ok("old.txt").await;
    let out = f
        .call(
            "Write",
            json!({"file_path": f.path("old.txt"), "content": "new\n"}),
        )
        .await;
    assert!(!out.is_error, "{}", out.content);
    assert_eq!(fs::read_to_string(f.root.join("old.txt")).unwrap(), "new\n");

    // A file this session wrote may be written again without a Read.
    let out = f
        .call(
            "Write",
            json!({"file_path": f.path("deep/er/new.txt"), "content": "two\n"}),
        )
        .await;
    assert!(!out.is_error, "{}", out.content);
    assert_eq!(
        fs::read_to_string(f.root.join("deep/er/new.txt")).unwrap(),
        "two\n"
    );
}

fn set_mtime(p: &Path, secs_ago: u64) {
    let t = SystemTime::now() - Duration::from_secs(secs_ago);
    File::options()
        .write(true)
        .open(p)
        .unwrap()
        .set_modified(t)
        .unwrap();
}

#[tokio::test]
async fn glob_sorted_by_mtime_capped_at_100_skips_git() {
    let f = fixture();
    f.write("old.rs", "");
    f.write("src/mid.rs", "");
    f.write("src/new.rs", "");
    f.write("notes.txt", "");
    f.write(".git/hooks/x.rs", "");
    f.write("ignored/i.rs", "");
    f.write(".gitignore", "ignored/\n");
    set_mtime(&f.root.join("old.rs"), 300);
    set_mtime(&f.root.join("src/mid.rs"), 200);
    set_mtime(&f.root.join("src/new.rs"), 100);
    set_mtime(&f.root.join("ignored/i.rs"), 400);

    let out = f.call("Glob", json!({"pattern": "**/*.rs"})).await;
    assert!(!out.is_error, "{}", out.content);
    let got: Vec<&str> = out.content.lines().collect();
    assert_eq!(
        got,
        [
            f.path("src/new.rs"),
            f.path("src/mid.rs"),
            f.path("old.rs"),
            f.path("ignored/i.rs"),
        ]
    );

    // `path` scopes the search; the pattern is relative to it.
    let out = f
        .call("Glob", json!({"pattern": "*.rs", "path": f.path("src")}))
        .await;
    assert_eq!(
        out.content.lines().collect::<Vec<_>>(),
        [f.path("src/new.rs"), f.path("src/mid.rs")]
    );

    // No match is not an error.
    let out = f.call("Glob", json!({"pattern": "*.zig"})).await;
    assert!(!out.is_error);
    assert!(out.content.contains("No files"), "{}", out.content);

    for i in 0..150 {
        f.write(&format!("many/f{i:03}.md"), "");
    }
    let out = f.call("Glob", json!({"pattern": "many/*.md"})).await;
    assert!(!out.is_error);
    let paths: Vec<&str> = out.content.lines().filter(|l| l.starts_with('/')).collect();
    assert_eq!(paths.len(), 100);
    assert!(out.content.contains("truncated"), "{}", out.content);
}

#[tokio::test]
async fn grep_modes_files_content_count() {
    let f = fixture();
    f.write("a.rs", "fn main() {}\nlet needle = 1;\nneedle again\n");
    f.write("b.txt", "Needle upper\n");
    f.write("c.rs", "nothing here\n");
    f.write("ignored/d.rs", "needle\n");
    f.write(".gitignore", "ignored/\n");
    f.write(".hidden/e.rs", "needle\n");
    f.write(".git/f.rs", "needle\n");
    f.write("multi.txt", "start\nmiddle\nend\n");

    let out = f.call("Grep", json!({"pattern": "needle"})).await;
    assert!(!out.is_error, "{}", out.content);
    let mut files: Vec<&str> = out.content.lines().collect();
    files.sort();
    assert_eq!(files, [f.path(".hidden/e.rs"), f.path("a.rs")]);

    let out = f
        .call(
            "Grep",
            json!({"pattern": "needle", "output_mode": "content", "path": f.path("a.rs")}),
        )
        .await;
    assert!(!out.is_error, "{}", out.content);
    assert_eq!(
        out.content.lines().collect::<Vec<_>>(),
        [
            format!("{}:2:let needle = 1;", f.path("a.rs")),
            format!("{}:3:needle again", f.path("a.rs")),
        ]
    );

    let out = f
        .call(
            "Grep",
            json!({"pattern": "needle", "output_mode": "count", "-i": true, "glob": "*.{rs,txt}"}),
        )
        .await;
    let mut counts: Vec<&str> = out.content.lines().collect();
    counts.sort();
    assert_eq!(
        counts,
        [
            format!("{}:1", f.path(".hidden/e.rs")),
            format!("{}:2", f.path("a.rs")),
            format!("{}:1", f.path("b.txt")),
        ]
    );

    let out = f
        .call("Grep", json!({"pattern": "needle", "glob": "*.txt"}))
        .await;
    assert!(out.content.contains("No files"), "{}", out.content);

    let out = f
        .call(
            "Grep",
            json!({"pattern": "start.middle", "multiline": true}),
        )
        .await;
    assert_eq!(out.content.trim_end(), f.path("multi.txt"));
    let out = f.call("Grep", json!({"pattern": "start.middle"})).await;
    assert!(out.content.contains("No files"), "{}", out.content);

    let out = f.call("Grep", json!({"pattern": "("})).await;
    assert!(out.is_error);

    let out = f
        .call("Grep", json!({"pattern": "x", "output_mode": "lines"}))
        .await;
    assert!(out.is_error);
}

/// Plants secrets in the project: a `.env`, a `.ssh/id_rsa` and a private key under a
/// fake home inside the search root. Each holds the marker, and is unreadable, so a search
/// that opened one would fail loudly rather than skip it silently.
fn plant_secrets(f: &Fixture) {
    f.write(".env", "SECRET_MARKER=1\n");
    f.write(".env.local", "SECRET_MARKER=1\n");
    f.write(".ssh/id_rsa", "SECRET_MARKER\n");
    f.write("deploy/server.pem", "SECRET_MARKER\n");
    f.write(".env.example", "SECRET_MARKER_EXAMPLE\n");
    f.write("src/ok.rs", "SECRET_MARKER is a name only\n");
    for s in [".env", ".env.local", ".ssh/id_rsa", "deploy/server.pem"] {
        fs::set_permissions(f.root.join(s), fs::Permissions::from_mode(0o000)).unwrap();
    }
}

#[tokio::test]
async fn grep_never_reads_secret_files() {
    let f = fixture();
    plant_secrets(&f);
    for mode in ["files_with_matches", "content", "count"] {
        let out = f
            .call(
                "Grep",
                json!({"pattern": "SECRET_MARKER", "output_mode": mode}),
            )
            .await;
        assert!(!out.is_error, "{mode}: {}", out.content);
        // Neither the path alone nor `path:` (content and count modes) appears.
        let env = f.path(".env");
        assert!(
            !out.content
                .lines()
                .any(|l| l == env || l.starts_with(&format!("{env}:"))),
            "{mode}: {}",
            out.content
        );
        assert!(
            !out.content.contains(".env.local"),
            "{mode}: {}",
            out.content
        );
        // The planted secrets are mode 000: opening one would be reported here.
        assert!(
            !out.content.contains("could not be read"),
            "{mode}: {}",
            out.content
        );
        assert!(!out.content.contains("id_rsa"), "{mode}: {}", out.content);
        assert!(
            !out.content.contains("server.pem"),
            "{mode}: {}",
            out.content
        );
        assert!(out.content.contains("src/ok.rs"), "{mode}: {}", out.content);
        assert!(
            out.content.contains(".env.example"),
            "{mode}: {}",
            out.content
        );
    }
    // Pointed at a secret directly, Grep refuses.
    let out = f
        .call("Grep", json!({"pattern": "SECRET", "path": f.path(".env")}))
        .await;
    assert!(out.is_error);
    assert!(!out.content.contains("SECRET_MARKER=1"));
}

#[tokio::test]
async fn glob_never_lists_secret_files() {
    let f = fixture();
    plant_secrets(&f);
    let out = f.call("Glob", json!({"pattern": "**/*"})).await;
    assert!(!out.is_error, "{}", out.content);
    let got: Vec<&str> = out.content.lines().collect();
    assert!(
        got.contains(&f.path("src/ok.rs").as_str()),
        "{}",
        out.content
    );
    assert!(
        got.contains(&f.path(".env.example").as_str()),
        "{}",
        out.content
    );
    for s in [".env", ".env.local", ".ssh/id_rsa", "deploy/server.pem"] {
        assert!(!got.contains(&f.path(s).as_str()), "{s}: {}", out.content);
    }
    let out = f.call("Glob", json!({"pattern": "**/id_rsa"})).await;
    assert!(out.content.contains("No files"), "{}", out.content);
}

#[tokio::test]
async fn search_skips_secrets_under_home_and_does_not_follow_links_out() {
    let f = fixture();
    // The fake home is inside the search root, holding an `.aws` credentials directory.
    let home = f.ctx.home.clone();
    fs::create_dir_all(home.join(".aws")).unwrap();
    fs::write(home.join(".aws/config"), "SECRET_MARKER\n").unwrap();
    let outside = f.root.parent().unwrap().join("outside");
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("leak.txt"), "SECRET_MARKER\n").unwrap();
    std::os::unix::fs::symlink(&outside, f.root.join("link")).unwrap();
    std::os::unix::fs::symlink(outside.join("leak.txt"), f.root.join("leak.txt")).unwrap();
    f.write("ok.txt", "SECRET_MARKER\n");

    // Search from the common parent so the fake home is inside the tree.
    let base = f.root.parent().unwrap().to_string_lossy().into_owned();
    let out = f
        .call(
            "Grep",
            json!({"pattern": "SECRET_MARKER", "path": f.path("")}),
        )
        .await;
    assert_eq!(out.content.trim_end(), f.path("ok.txt"), "{}", out.content);
    let out = f
        .call("Grep", json!({"pattern": "SECRET_MARKER", "path": base}))
        .await;
    assert!(!out.content.contains(".aws"), "{}", out.content);
    let out = f.call("Glob", json!({"pattern": "**/*.txt"})).await;
    assert!(!out.content.contains("link/"), "{}", out.content);
}

#[tokio::test]
async fn glob_and_grep_are_fast_on_large_trees() {
    let f = fixture();
    // 20,000 files at depth 6.
    let deep = f.root.join("a/b/c/d/e");
    for d in 0..20 {
        let dir = deep.join(format!("d{d}"));
        fs::create_dir_all(&dir).unwrap();
        for i in 0..1000 {
            fs::write(dir.join(format!("f{i}.rs")), "x\n").unwrap();
        }
    }
    let start = std::time::Instant::now();
    let out = f.call("Glob", json!({"pattern": "**/*.rs"})).await;
    let glob_time = start.elapsed();
    assert!(!out.is_error, "{}", out.content);
    assert!(
        out.content.contains("truncated: 100 of 20000"),
        "{}",
        out.content
    );
    // Before the fix, Glob took 29 s on this tree in a debug build; after it, about 0.2 s.
    // Grep is not timed: it opens every file, so its time measures the platform.
    assert!(
        glob_time < Duration::from_millis(1000),
        "Glob took {glob_time:?}"
    );
    let out = f
        .call(
            "Grep",
            json!({"pattern": "nomatch", "output_mode": "count"}),
        )
        .await;
    assert!(out.content.contains("No files"), "{}", out.content);
}

#[tokio::test]
async fn gitignore_above_a_non_repo_project_is_not_honoured() {
    let f = fixture();
    // The fixture's parent directory holds the store; put an ignore-everything file there.
    let above = f.root.parent().unwrap().join(".gitignore");
    fs::write(&above, "*\n!*/\n").unwrap();
    f.write("a.txt", "needle\n");
    let out = f.call("Grep", json!({"pattern": "needle"})).await;
    assert_eq!(out.content.trim_end(), f.path("a.txt"), "{}", out.content);

    // Inside a git repository the project's own `.gitignore` applies.
    fs::create_dir(f.root.join(".git")).unwrap();
    f.write(".gitignore", "a.txt\n");
    let out = f.call("Grep", json!({"pattern": "needle"})).await;
    assert!(out.content.contains("No files"), "{}", out.content);
}

fn mkfifo(p: &Path) {
    let ok = std::process::Command::new("mkfifo")
        .arg(p)
        .status()
        .unwrap()
        .success();
    assert!(ok);
}

#[tokio::test]
async fn non_regular_files_are_refused_promptly() {
    let f = Arc::new(fixture());
    let fifo = f.root.join("pipe");
    mkfifo(&fifo);
    let p = f.path("pipe");
    // Edit and Write check the file type before asking for a prior Read.
    for (tool, input) in [
        ("Read", json!({"file_path": p})),
        (
            "Edit",
            json!({"file_path": p, "old_string": "a", "new_string": "b"}),
        ),
        ("Write", json!({"file_path": p, "content": "b"})),
    ] {
        // A blocked open never yields, so time it out from another thread.
        let (tx, rx) = std::sync::mpsc::channel();
        let g = Arc::clone(&f);
        std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_multi_thread().build().unwrap();
            let _ = tx.send(rt.block_on(g.call(tool, input)));
        });
        let out = rx
            .recv_timeout(Duration::from_secs(5))
            .unwrap_or_else(|_| panic!("{tool} blocked on a FIFO"));
        assert!(out.is_error, "{tool}");
        assert!(
            out.content.contains("not a regular file"),
            "{tool}: {}",
            out.content
        );
    }
}

#[tokio::test]
async fn write_and_edit_refuse_a_file_changed_since_read() {
    let f = fixture();
    f.write("v.txt", "v1\n");
    f.read_ok("v.txt").await;
    // Same length, later mtime: changed on disk after the Read.
    fs::write(f.root.join("v.txt"), "v2\n").unwrap();
    let later = SystemTime::now() + Duration::from_secs(5);
    File::options()
        .write(true)
        .open(f.root.join("v.txt"))
        .unwrap()
        .set_modified(later)
        .unwrap();
    let out = f
        .call(
            "Write",
            json!({"file_path": f.path("v.txt"), "content": "v3\n"}),
        )
        .await;
    assert!(out.is_error);
    assert!(out.content.contains("Read it again"), "{}", out.content);
    let out = f
        .call(
            "Edit",
            json!({"file_path": f.path("v.txt"), "old_string": "v2", "new_string": "v3"}),
        )
        .await;
    assert!(out.is_error);
    assert!(out.content.contains("Read it again"), "{}", out.content);
    assert_eq!(fs::read_to_string(f.root.join("v.txt")).unwrap(), "v2\n");

    // After a fresh Read, both work, and a tool's own change does not count as stale.
    f.read_ok("v.txt").await;
    let out = f
        .call(
            "Edit",
            json!({"file_path": f.path("v.txt"), "old_string": "v2", "new_string": "v3"}),
        )
        .await;
    assert!(!out.is_error, "{}", out.content);
    let out = f
        .call(
            "Write",
            json!({"file_path": f.path("v.txt"), "content": "v4\n"}),
        )
        .await;
    assert!(!out.is_error, "{}", out.content);
    let out = f
        .call(
            "Edit",
            json!({"file_path": f.path("v.txt"), "old_string": "v4", "new_string": "v5"}),
        )
        .await;
    assert!(!out.is_error, "{}", out.content);
    assert_eq!(fs::read_to_string(f.root.join("v.txt")).unwrap(), "v5\n");
}

#[tokio::test]
async fn read_rejects_zero_limit() {
    let f = fixture();
    f.write("a.txt", "a\n");
    let out = f
        .call("Read", json!({"file_path": f.path("a.txt"), "limit": 0}))
        .await;
    assert!(out.is_error);
    assert!(out.content.contains("limit"), "{}", out.content);
    let canon = fs::canonicalize(f.root.join("a.txt")).unwrap();
    assert!(!f.ctx.has_read(&canon));
}

#[tokio::test]
async fn grep_error_note_is_capped_and_whole() {
    let f = fixture();
    for i in 0..25 {
        let name = format!("locked{i:02}.txt");
        f.write(&name, "needle\n");
        fs::set_permissions(f.root.join(&name), fs::Permissions::from_mode(0o000)).unwrap();
    }
    f.write("open.txt", "needle\n");
    let out = f.call("Grep", json!({"pattern": "needle"})).await;
    assert!(!out.is_error, "{}", out.content);
    assert!(out.content.contains(&f.path("open.txt")), "{}", out.content);
    assert!(
        out.content.contains("25 files could not be read"),
        "{}",
        out.content
    );
    assert!(out.content.contains("and 5 more"), "{}", out.content);
    assert!(out.content.contains("locked19.txt"), "{}", out.content);
    assert!(!out.content.contains("locked20.txt"), "{}", out.content);
    assert!(out.content.ends_with('\n'));
}

#[tokio::test]
async fn grep_glob_with_slash_matches_when_path_is_a_file() {
    let f = fixture();
    f.write("src/a.rs", "needle\n");
    let out = f
        .call(
            "Grep",
            json!({"pattern": "needle", "path": f.path("src/a.rs"), "glob": "**/a.rs"}),
        )
        .await;
    assert_eq!(
        out.content.trim_end(),
        f.path("src/a.rs"),
        "{}",
        out.content
    );
    let out = f
        .call(
            "Grep",
            json!({"pattern": "needle", "path": f.path("src/a.rs"), "glob": "other/*.rs"}),
        )
        .await;
    assert!(out.content.contains("No files"), "{}", out.content);
}

#[tokio::test]
async fn a_search_of_the_fusor_directory_skips_the_token_file_and_its_temporary() {
    let f = fixture();
    let dir = &f.ctx.fusor_dir;
    let secrets = [
        "chatgpt-auth.json",
        "chatgpt-auth.json.tmp",
        "credentials.json.bad",
    ];
    for name in secrets.into_iter().chain(["notes.txt"]) {
        fs::write(dir.join(name), "SECRET_MARKER\n").unwrap();
    }
    let notes = dir.join("notes.txt");
    let grep = f
        .call("Grep", json!({"pattern": "SECRET_MARKER", "path": dir}))
        .await;
    assert!(!grep.is_error, "{}", grep.content);
    assert_eq!(grep.content.trim_end(), notes.to_string_lossy());

    let glob = f.call("Glob", json!({"pattern": "*", "path": dir})).await;
    assert!(!glob.is_error, "{}", glob.content);
    assert!(
        glob.content
            .lines()
            .any(|line| line == notes.to_string_lossy())
    );
    for name in secrets {
        assert!(!glob.content.contains(name), "{}", glob.content);
        let direct = f
            .call(
                "Grep",
                json!({"pattern": "SECRET_MARKER", "path": dir.join(name)}),
            )
            .await;
        assert!(direct.is_error, "{name}");
        assert!(!direct.content.contains("SECRET_MARKER"), "{name}");
    }
}

#[tokio::test]
async fn trust_file_is_skipped_when_fusor_dir_is_given_through_a_link() {
    let f = fixture();
    // The Fusor directory lives in the project, and is named through a link to it, as
    // `/var/...` names `/private/var/...` on macOS.
    f.write("state/trust.json", "SECRET_MARKER\n");
    f.write("ok.txt", "SECRET_MARKER\n");
    let link = f.root.parent().unwrap().join("fusor-link");
    std::os::unix::fs::symlink(f.root.join("state"), &link).unwrap();
    let ctx = ToolCtx::new(
        f.root.clone(),
        f.root.parent().unwrap().join("home"),
        link,
        Arc::clone(&f.ctx.store),
        Arc::clone(&f.ctx.lock),
        CancellationToken::new(),
    );
    let grep = f.reg.get("Grep").unwrap();
    let out = grep.call(json!({"pattern": "SECRET_MARKER"}), &ctx).await;
    assert_eq!(out.content.trim_end(), f.path("ok.txt"), "{}", out.content);
    let glob = f.reg.get("Glob").unwrap();
    let out = glob.call(json!({"pattern": "**/*.json"}), &ctx).await;
    assert!(out.content.contains("No files"), "{}", out.content);
}

#[tokio::test]
async fn edit_refuses_files_over_16_mib_even_after_a_ranged_read() {
    let f = fixture();
    // Text in the first 8 KiB, then a sparse hole: just over 16 MiB, small on disk.
    let path = f.root.join("huge.txt");
    fs::write(&path, "line\n".repeat(2000)).unwrap();
    File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_len((16 << 20) + 1)
        .unwrap();
    let out = f
        .call(
            "Read",
            json!({"file_path": f.path("huge.txt"), "offset": 1, "limit": 2}),
        )
        .await;
    assert!(!out.is_error, "{}", out.content);
    let out = f
        .call(
            "Edit",
            json!({"file_path": f.path("huge.txt"), "old_string": "line", "new_string": "LINE"}),
        )
        .await;
    assert!(out.is_error);
    assert!(out.content.contains("too large to edit"), "{}", out.content);
    assert_eq!(fs::metadata(&path).unwrap().len(), (16 << 20) + 1);
}

#[tokio::test]
async fn edit_and_write_keep_the_file_mode() {
    let f = fixture();
    f.write("run.sh", "echo a\n");
    fs::set_permissions(f.root.join("run.sh"), fs::Permissions::from_mode(0o755)).unwrap();
    f.read_ok("run.sh").await;
    let out = f
        .call(
            "Edit",
            json!({"file_path": f.path("run.sh"), "old_string": "a", "new_string": "b"}),
        )
        .await;
    assert!(!out.is_error, "{}", out.content);
    let mode = |rel: &str| fs::metadata(f.root.join(rel)).unwrap().permissions().mode() & 0o7777;
    assert_eq!(mode("run.sh"), 0o755);
    assert_eq!(
        fs::read_to_string(f.root.join("run.sh")).unwrap(),
        "echo b\n"
    );

    f.write("secret.cfg", "a\n");
    fs::set_permissions(f.root.join("secret.cfg"), fs::Permissions::from_mode(0o640)).unwrap();
    f.read_ok("secret.cfg").await;
    let out = f
        .call(
            "Write",
            json!({"file_path": f.path("secret.cfg"), "content": "b\n"}),
        )
        .await;
    assert!(!out.is_error, "{}", out.content);
    assert_eq!(mode("secret.cfg"), 0o640);
}

#[tokio::test]
async fn a_failed_replace_leaves_the_original_intact() {
    let f = fixture();
    f.write("ro/a.txt", "original\n");
    f.read_ok("ro/a.txt").await;
    // The file stays writable, but its directory does not: no temporary file can be made
    // there, so the edit fails before the original is touched.
    let dir = f.root.join("ro");
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o555)).unwrap();
    let edit = f
        .call(
            "Edit",
            json!({"file_path": f.path("ro/a.txt"), "old_string": "original", "new_string": "changed"}),
        )
        .await;
    let write = f
        .call(
            "Write",
            json!({"file_path": f.path("ro/a.txt"), "content": "changed\n"}),
        )
        .await;
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(edit.is_error, "{}", edit.content);
    assert!(write.is_error, "{}", write.content);
    assert_eq!(fs::read(dir.join("a.txt")).unwrap(), b"original\n");
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
}

#[tokio::test]
async fn write_through_a_dangling_link_is_refused() {
    let f = fixture();
    let outside = f.root.parent().unwrap().join("made-by-link.txt");
    std::os::unix::fs::symlink(&outside, f.root.join("dangling")).unwrap();
    let out = f
        .call(
            "Write",
            json!({"file_path": f.path("dangling"), "content": "x"}),
        )
        .await;
    assert!(out.is_error);
    assert!(!outside.exists());
}

// ---- .fusorignore (Rulings S12 and S13) ----

/// The session's matcher over a user root holding `.fusorignore` with `lines`.
fn session_ignore(
    root: &Path,
    fusor_dir: &Path,
    tasks: Option<&Path>,
    lines: &str,
) -> Arc<fusor_git::fusorignore::SessionIgnore> {
    fs::write(root.join(".fusorignore"), lines).unwrap();
    Arc::new(
        fusor_git::fusorignore::SessionIgnore::load(root, fusor_dir, tasks, Some("s1")).unwrap(),
    )
}

#[tokio::test]
async fn glob_and_grep_skip_fusorignored_files() {
    let fx = fixture();
    for (rel, text) in [
        ("ok.txt", "MARK ok\n"),
        ("secret.yaml", "MARK listed\n"),
        ("sub/Secret.YAML", "MARK nested\n"),
        ("private/key", "MARK key\n"),
        ("private/deep/more.txt", "MARK more\n"),
    ] {
        fx.write(rel, text);
    }
    let ignore = session_ignore(
        &fx.root,
        &fx.root.join("fusor-dir"),
        None,
        "secret.yaml\nprivate/\n",
    );
    // Unreadable, so a search that opened it would report it.
    let as_root = std::os::unix::fs::MetadataExt::uid(&fs::metadata(&fx.root).unwrap()) == 0;
    if !as_root {
        fs::set_permissions(
            fx.root.join("secret.yaml"),
            fs::Permissions::from_mode(0o000),
        )
        .unwrap();
    }
    // Without the matcher, the search reaches every file: the fixture would show them.
    let plain = fx
        .call("Grep", json!({"pattern": "MARK", "output_mode": "content"}))
        .await;
    assert!(plain.content.contains("MARK nested"), "{}", plain.content);
    assert!(plain.content.contains("MARK key"), "{}", plain.content);
    assert!(plain.content.contains("secret.yaml"), "{}", plain.content);

    let fx = Fixture {
        ctx: fx
            .ctx
            .with_ignored(Arc::new(fusor_tools::IgnoreMatcher::new(ignore))),
        ..fx
    };
    for mode in ["files_with_matches", "content", "count"] {
        let out = fx
            .call("Grep", json!({"pattern": "MARK", "output_mode": mode}))
            .await;
        assert!(!out.is_error, "{}", out.content);
        assert!(out.content.contains("ok.txt"), "{mode}: {}", out.content);
        // On macOS the temporary directory itself is under `/private`, so whole paths.
        for hidden in [
            fx.path("secret.yaml"),
            fx.path("sub/Secret.YAML"),
            fx.path("private"),
            "MARK listed".into(),
            "MARK nested".into(),
            "MARK key".into(),
            "MARK more".into(),
        ] {
            assert!(
                !out.content.contains(&hidden),
                "{mode}: {hidden}: {}",
                out.content
            );
        }
        assert!(
            !out.content.contains("could not be read"),
            "{}",
            out.content
        );
    }
    let out = fx.call("Glob", json!({"pattern": "**/*"})).await;
    assert!(out.content.contains("ok.txt"), "{}", out.content);
    for hidden in [
        fx.path("secret.yaml"),
        fx.path("sub/Secret.YAML"),
        fx.path("private"),
    ] {
        assert!(!out.content.contains(&hidden), "{hidden}: {}", out.content);
    }
    // A listed search root is refused outright, without naming what is under it.
    for tool in ["Grep", "Glob"] {
        for root in ["private", "secret.yaml", "private/deep"] {
            let out = fx
                .call(tool, json!({"pattern": "MARK", "path": fx.path(root)}))
                .await;
            assert!(out.is_error, "{tool} {root}: {}", out.content);
            assert!(out.content.contains(".fusorignore"), "{}", out.content);
            assert!(!out.content.contains("MARK"), "{}", out.content);
        }
    }
}

#[test]
fn ignore_matcher_maps_the_user_root_and_task_work_trees() {
    use fusor_policy::IgnoredPaths;
    let tmp = tempfile::tempdir().unwrap();
    let base = fs::canonicalize(tmp.path()).unwrap();
    let (user, tasks) = (base.join("user"), base.join("tasks"));
    let work = tasks.join("s1/t1/work");
    for d in [&user, &work, &base.join("fusor"), &base.join("elsewhere")] {
        fs::create_dir_all(d).unwrap();
    }
    let ignore = session_ignore(
        &user,
        &base.join("fusor"),
        Some(&tasks),
        "secret.yaml\nprivate/\n",
    );
    let m = fusor_tools::IgnoreMatcher::new(ignore);
    for root in [&user, &work] {
        assert!(m.is_ignored(&root.join("secret.yaml")));
        assert!(m.is_ignored(&root.join("a/b/SECRET.yaml")));
        assert!(m.is_ignored(&root.join("private/x/y")));
        // The listed directory itself, as a Glob or Grep root names it.
        assert!(m.is_ignored(&root.join("private")));
        assert!(!m.is_ignored(&root.join("ok.txt")));
        assert!(!m.is_ignored(root));
        // A link into a listed path, dangling or not, and a loop, count as listed.
        std::os::unix::fs::symlink("secret.yaml", root.join("cur")).unwrap();
        std::os::unix::fs::symlink("private", root.join("pv")).unwrap();
        std::os::unix::fs::symlink("loop", root.join("loop")).unwrap();
        assert!(m.is_ignored(&root.join("cur")));
        assert!(m.is_ignored(&root.join("pv/anything")));
        assert!(m.is_ignored(&root.join("loop")));
        assert!(m.is_ignored(&root.join("loop/below")));
    }
    // Only a task's `work/` maps: its notes and the tasks root itself do not.
    assert!(!m.is_ignored(&tasks.join("s1/t1/notes/secret.yaml")));
    assert!(!m.is_ignored(&tasks.join("secret.yaml")));
    // Another session's task's `work/` is laid out the same way, and maps too.
    assert!(m.is_ignored(&tasks.join("s2/t9/work/secret.yaml")));
    // Outside both trees nothing is listed.
    assert!(!m.is_ignored(&base.join("elsewhere/secret.yaml")));
    // A tasks root the supervisor opened elsewhere is mapped once it is given.
    let other = base.join("other-tasks");
    assert!(!m.is_ignored(&other.join("s1/t1/work/secret.yaml")));
    let m = m.with_tasks_root(&other);
    assert!(m.is_ignored(&other.join("s1/t1/work/secret.yaml")));
    // With no patterns at all, even a loop is not listed.
    let empty = base.join("empty");
    fs::create_dir_all(&empty).unwrap();
    std::os::unix::fs::symlink("loop", empty.join("loop")).unwrap();
    let none =
        fusor_tools::IgnoreMatcher::new(session_ignore(&empty, &base.join("fusor"), None, ""));
    assert!(!none.is_ignored(&empty.join("loop")));
}

/// A tasks root given through a link and made after the matcher was built, as on a first
/// run, still maps by its canonical path, which is the one task paths are built from.
#[test]
fn ignore_matcher_maps_a_tasks_root_made_after_it_through_a_link() {
    use fusor_policy::IgnoredPaths;
    let tmp = tempfile::tempdir().unwrap();
    let base = fs::canonicalize(tmp.path()).unwrap();
    let (user, real) = (base.join("user"), base.join("state"));
    for d in [&user, &real, &base.join("fusor")] {
        fs::create_dir_all(d).unwrap();
    }
    std::os::unix::fs::symlink(&real, base.join("state-link")).unwrap();
    let given = base.join("state-link/fusor/tasks");
    let ignore = session_ignore(&user, &base.join("fusor"), Some(&given), "secret.yaml\n");
    let m = fusor_tools::IgnoreMatcher::new(ignore);
    fs::create_dir_all(given.join("s1/t1/work")).unwrap();
    let canonical = real.join("fusor/tasks");
    assert!(m.is_ignored(&given.join("s1/t1/work/secret.yaml")));
    assert!(m.is_ignored(&canonical.join("s1/t1/work/secret.yaml")));
    assert!(!m.is_ignored(&canonical.join("s1/t1/work/ok.txt")));
}

/// With nothing listed, a glob over a tree too large to expand is decided as it was before
/// `.fusorignore`: bypass allows `ls **/*.rs` over a big `target/`, unattended too.
#[test]
fn an_empty_fusorignore_leaves_a_large_glob_alone() {
    use fusor_policy::{PermissionMode, Policy, ToolCall};
    let tmp = tempfile::tempdir().unwrap();
    let base = fs::canonicalize(tmp.path()).unwrap();
    let (user, home) = (base.join("user"), base.join("home"));
    let target = user.join("target/debug");
    for d in [&user.join("src"), &target, &home.join(".fusor")] {
        fs::create_dir_all(d).unwrap();
    }
    for i in 0..21_000 {
        File::create(target.join(format!("f{i}.rs"))).unwrap();
    }
    let ignore = session_ignore(&user, &home.join(".fusor"), None, "");
    for unattended in [false, true] {
        let mut p = Policy::from_settings(
            &fusor_config::PermissionSettings::default(),
            PermissionMode::BypassPermissions,
            unattended,
            &user,
            &home,
            &home.join(".fusor"),
        );
        p.ignored = Some(Arc::new(fusor_tools::IgnoreMatcher::new(ignore.clone())));
        let input = json!({ "command": "ls src/**/*.rs **/*.rs" });
        let d = fusor_policy::evaluate(
            &p,
            &ToolCall {
                tool: "Bash",
                input: &input,
                cwd: &user,
            },
        );
        assert_eq!(
            d,
            fusor_protocol::Decision::Allow,
            "unattended {unattended}"
        );
    }
}

/// With something listed, the real matcher says so, and the policy expands a glob against
/// it: unattended bypass denies `cat secret*` when `secret.yaml` is listed and present.
#[test]
fn a_listing_fusorignore_has_its_globs_expanded() {
    use fusor_policy::{IgnoredPaths, PermissionMode, Policy, ToolCall};
    let tmp = tempfile::tempdir().unwrap();
    let base = fs::canonicalize(tmp.path()).unwrap();
    let (user, home) = (base.join("user"), base.join("home"));
    for d in [&user, &home.join(".fusor")] {
        fs::create_dir_all(d).unwrap();
    }
    fs::write(user.join("secret.yaml"), "listed\n").unwrap();
    let ignore = session_ignore(&user, &home.join(".fusor"), None, "secret.yaml\n");
    let m = fusor_tools::IgnoreMatcher::new(ignore);
    assert!(!m.lists_nothing());
    let mut p = Policy::from_settings(
        &fusor_config::PermissionSettings::default(),
        PermissionMode::BypassPermissions,
        true,
        &user,
        &home,
        &home.join(".fusor"),
    );
    p.ignored = Some(Arc::new(m));
    let input = json!({ "command": "cat secret*" });
    match fusor_policy::evaluate(
        &p,
        &ToolCall {
            tool: "Bash",
            input: &input,
            cwd: &user,
        },
    ) {
        fusor_protocol::Decision::Deny { reason } => {
            assert!(reason.contains("listed in .fusorignore"), "{reason}")
        }
        other => panic!("{other:?}"),
    }
}
