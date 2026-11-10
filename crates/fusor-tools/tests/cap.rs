mod common;

use std::sync::Arc;

use common::fixture;
use fusor_protocol::BlobRef;
use fusor_tools::{Captured, cap_output};
use serde_json::json;

/// The marker that separates kept output from the pointer to the rest.
fn marker(len: u64, r: &BlobRef) -> String {
    format!(
        "[output truncated: {len} bytes; full output at fusor://blob/{}; use ReadStored]",
        r.sha256
    )
}

/// This process's peak resident set size in bytes.
fn max_rss() -> u64 {
    let mut usage = std::mem::MaybeUninit::<libc::rusage>::zeroed();
    // SAFETY: getrusage fills the struct it is given.
    let usage = unsafe {
        assert_eq!(libc::getrusage(libc::RUSAGE_SELF, usage.as_mut_ptr()), 0);
        usage.assume_init()
    };
    let raw = usage.ru_maxrss as u64;
    // Bytes on macOS, KiB on Linux.
    if cfg!(target_os = "macos") {
        raw
    } else {
        raw * 1024
    }
}

#[tokio::test]
async fn success_over_cap_goes_to_store_with_pointer() {
    let f = fixture();
    // Under the cap: everything inline, nothing stored.
    let out = cap_output(
        Captured::in_memory(b"short".to_vec()),
        false,
        100,
        &f.store,
        &f.ctx.lock,
    );
    assert_eq!(out.content, "short");
    assert_eq!(out.pointer, None);

    let full = "x".repeat(40_000);
    let out = cap_output(
        Captured::in_memory(full.clone().into_bytes()),
        false,
        30_000,
        &f.store,
        &f.ctx.lock,
    );
    assert!(!out.is_error);
    let r = out.pointer.clone().expect("a pointer to the full output");
    assert_eq!(r.len, 40_000);
    assert_eq!(
        out.content,
        format!("{}\n{}", "x".repeat(2_000), marker(40_000, &r))
    );
    assert_eq!(f.store.get_blob(&f.id, &r, None).unwrap(), full.as_bytes());

    // Through Bash, with the context's cap.
    let mut f = fixture();
    f.ctx = f.ctx.with_cap_chars(100);
    let out = f.call("Bash", json!({"command": "seq 1 1000"})).await;
    assert!(!out.is_error, "{out:?}");
    let r = out.pointer.clone().expect("a pointer");
    let seq: String = (1..=1000).map(|n| format!("{n}\n")).collect();
    assert_eq!(r.len, seq.len() as u64);
    // A cap under 2,000 characters keeps the cap.
    assert_eq!(
        out.content,
        format!("{}\n{}", &seq[..100], marker(r.len, &r))
    );
    assert_eq!(f.store.get_blob(&f.id, &r, None).unwrap(), seq.as_bytes());
}

#[tokio::test]
async fn failure_over_cap_is_head_and_tail_inline() {
    let f = fixture();
    let full = format!(
        "{}{}{}",
        "a".repeat(1_000),
        "b".repeat(3_000),
        "c".repeat(1_000)
    );
    let out = cap_output(
        Captured::in_memory(full.clone().into_bytes()),
        true,
        1_000,
        &f.store,
        &f.ctx.lock,
    );
    assert!(out.is_error);
    let r = out.pointer.clone().expect("a pointer");
    assert_eq!(
        out.content,
        format!(
            "{}\n{}\n{}",
            "a".repeat(400),
            marker(5_000, &r),
            "c".repeat(600)
        )
    );
    assert_eq!(f.store.get_blob(&f.id, &r, None).unwrap(), full.as_bytes());

    // Multi-byte characters are counted as characters and never split.
    let full = "é".repeat(2_000);
    let out = cap_output(
        Captured::in_memory(full.into_bytes()),
        true,
        100,
        &f.store,
        &f.ctx.lock,
    );
    let r = out.pointer.clone().unwrap();
    assert_eq!(
        out.content,
        format!(
            "{}\n{}\n{}",
            "é".repeat(40),
            marker(4_000, &r),
            "é".repeat(60)
        )
    );
}

#[tokio::test]
async fn fifty_megabytes_of_output_is_capped_and_stored() {
    const LEN: u64 = 52_428_800;
    let f = fixture();

    // Captured keeps 1 MiB in memory, then spills to a file in the session.
    let mut c = Captured::new(f.store.clone(), f.ctx.lock.clone());
    let chunk = vec![b'z'; 64 * 1024];
    c.write(&chunk[..1024]).unwrap();
    assert!(!c.is_spilled());
    while c.len() < LEN {
        let n = (LEN - c.len()).min(chunk.len() as u64) as usize;
        c.write(&chunk[..n]).unwrap();
    }
    assert!(c.is_spilled());
    assert_eq!(c.len(), LEN);
    let spilled: Vec<_> = std::fs::read_dir(f.spill_dir()).unwrap().collect();
    assert_eq!(spilled.len(), 1);
    assert_eq!(spilled[0].as_ref().unwrap().metadata().unwrap().len(), LEN);
    let out = cap_output(c, false, 30_000, &f.store, &f.ctx.lock);
    assert_eq!(
        out.pointer.as_ref().map(|r| r.len),
        Some(LEN),
        "{}",
        out.content.lines().last().unwrap()
    );
    assert_eq!(std::fs::read_dir(f.spill_dir()).unwrap().count(), 0);

    // A command that prints 50 MB.
    let before = max_rss();
    let out = f
        .call(
            "Bash",
            json!({"command": "head -c 52428800 /dev/zero | tr '\\0' a"}),
        )
        .await;
    let grew = max_rss().saturating_sub(before);
    assert!(
        !out.is_error,
        "{}",
        &out.content[..200.min(out.content.len())]
    );
    let r = out.pointer.clone().expect("a pointer");
    assert_eq!(r.len, LEN);
    assert_eq!(
        out.content,
        format!("{}\n{}", "a".repeat(2_000), marker(LEN, &r))
    );
    assert!(out.content.chars().count() <= f.ctx.cap_chars + marker(LEN, &r).len() + 1);
    assert_eq!(
        f.store.get_blob(&f.id, &r, Some(LEN - 4..LEN)).unwrap(),
        b"aaaa"
    );
    // The output went through a spill file, not memory, and the spill file is gone.
    assert!(grew < 24 * 1024 * 1024, "peak memory grew by {grew} bytes");
    assert_eq!(std::fs::read_dir(f.spill_dir()).unwrap().count(), 0);
}

#[tokio::test]
async fn read_stored_returns_slice_and_rejects_other_sessions() {
    let mut f = fixture();
    f.ctx = f.ctx.with_cap_chars(100);
    let out = f.call("Bash", json!({"command": "seq 1 5000"})).await;
    let r = out.pointer.clone().expect("a pointer");
    let pointer = r.to_string();
    assert!(out.content.contains(&pointer));

    let out = f
        .call(
            "ReadStored",
            json!({"pointer": pointer, "offset": 10, "limit": 3}),
        )
        .await;
    assert!(!out.is_error, "{out:?}");
    assert_eq!(out.content, "    10\t10\n    11\t11\n    12\t12\n");

    // A whole read uses Read's default of 2,000 lines, within the character cap.
    let out = f.call("ReadStored", json!({"pointer": pointer})).await;
    assert!(!out.is_error, "{out:?}");
    assert!(out.content.starts_with("     1\t1\n"), "{out:?}");
    assert!(out.content.chars().count() <= 30_000);

    // A blob in another session is refused, even under its own address.
    let other = Arc::new(f.other_session());
    let theirs = f
        .store
        .put_blob(&other, b"another session's output\n")
        .unwrap();
    let out = f
        .call("ReadStored", json!({"pointer": theirs.to_string()}))
        .await;
    assert!(out.is_error, "{out:?}");
    assert!(!out.content.contains("another session"), "{out:?}");

    // So is a blob in this session that no tool result pointed to, and anything that is
    // not a blob pointer.
    let unpointed = f.store.put_blob(&f.ctx.lock, b"stored directly\n").unwrap();
    for bad in [
        unpointed.to_string(),
        "fusor://blob/../../meta.json".to_string(),
        format!("fusor://blob/{}", "A".repeat(64)),
        "/etc/passwd".to_string(),
        r.sha256.clone(),
    ] {
        let out = f.call("ReadStored", json!({"pointer": bad})).await;
        assert!(out.is_error, "{bad}: {out:?}");
    }
}
