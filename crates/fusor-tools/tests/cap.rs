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

/// The marker for output past the store ceiling.
fn dropped_marker(len: u64, r: &BlobRef, dropped: u64) -> String {
    format!(
        "[output truncated: {len} bytes; the first {} bytes at fusor://blob/{}, {dropped} \
         bytes past the storage limit dropped; use ReadStored]",
        r.len, r.sha256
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

#[tokio::test]
async fn output_past_the_store_ceiling_keeps_head_and_tail() {
    const LIMIT: u64 = 64 * 1024;
    let f = fixture();
    let write = |c: &mut Captured, byte: u8, n: usize| {
        let chunk = vec![byte; 8 * 1024];
        let mut left = n;
        while left > 0 {
            let k = left.min(chunk.len());
            c.write(&chunk[..k]).unwrap();
            left -= k;
        }
    };

    // Just past the ceiling: the tail joins the stored end to the dropped bytes.
    let mut c = Captured::new(f.store.clone(), f.ctx.lock.clone()).with_limit(LIMIT);
    write(&mut c, b'a', LIMIT as usize);
    write(&mut c, b'c', 100);
    assert_eq!(c.len(), LIMIT + 100);
    assert_eq!(c.dropped(), 100);
    let out = cap_output(c, true, 1_000, &f.store, &f.ctx.lock);
    let r = out.pointer.clone().expect("a pointer");
    assert_eq!(r.len, LIMIT);
    assert_eq!(
        out.content,
        format!(
            "{}\n{}\n{}{}",
            "a".repeat(400),
            dropped_marker(LIMIT + 100, &r, 100),
            "a".repeat(500),
            "c".repeat(100)
        )
    );
    assert_eq!(
        f.store.get_blob(&f.id, &r, None).unwrap(),
        vec![b'a'; LIMIT as usize]
    );

    // Far past it: the tail is the stream's real end, and memory holds only the rolling tail.
    let mut c = Captured::new(f.store.clone(), f.ctx.lock.clone()).with_limit(LIMIT);
    write(&mut c, b'a', LIMIT as usize);
    write(&mut c, b'b', 3 * 1024 * 1024);
    write(&mut c, b'c', 1_000);
    let total = LIMIT + 3 * 1024 * 1024 + 1_000;
    assert_eq!(c.len(), total);
    assert_eq!(c.dropped(), total - LIMIT);
    let out = cap_output(c, true, 1_000, &f.store, &f.ctx.lock);
    let r = out.pointer.clone().unwrap();
    assert_eq!(
        out.content,
        format!(
            "{}\n{}\n{}",
            "a".repeat(400),
            dropped_marker(total, &r, total - LIMIT),
            "c".repeat(600)
        )
    );
}

#[tokio::test]
async fn endless_output_is_drained_to_the_timeout_and_stored_up_to_the_ceiling() {
    const LIMIT: u64 = 4 * 1024 * 1024;
    let mut f = fixture();
    f.ctx = f.ctx.with_store_limit(LIMIT);
    let start = std::time::Instant::now();
    let out = f
        .call("Bash", json!({"command": "yes", "timeout": 1_000}))
        .await;
    let took = start.elapsed();
    // The timeout, then at most the grace period, plus a margin.
    assert!(
        took < std::time::Duration::from_millis(1_000 + 2_000 + 1_500),
        "{took:?}"
    );
    assert!(took >= std::time::Duration::from_millis(1_000), "{took:?}");
    assert!(
        out.is_error,
        "{}",
        &out.content[..200.min(out.content.len())]
    );
    let r = out.pointer.clone().expect("a pointer");
    assert_eq!(r.len, LIMIT);
    let marker = out
        .content
        .lines()
        .find(|l| l.starts_with("[output truncated:"))
        .expect("a marker");
    let total: u64 = marker
        .strip_prefix("[output truncated: ")
        .and_then(|m| m.split(' ').next())
        .unwrap()
        .parse()
        .unwrap();
    assert!(total > LIMIT, "{marker}");
    assert_eq!(*marker, dropped_marker(total, &r, total - LIMIT));
    assert!(out.content.contains("y\ny\ny\n"), "{out:?}");
    assert!(out.content.contains("timed out after 1000 ms"), "{out:?}");
    assert_eq!(std::fs::read_dir(f.spill_dir()).unwrap().count(), 0);
}

#[tokio::test]
async fn store_limit_under_the_head_shows_stored_bytes_once() {
    let f = fixture();
    let captured = |c: &mut Captured| c.write(b"0123456789abcdefghij").unwrap();

    // A failure: the stored bytes once, the marker, then only the dropped tail.
    let mut c = Captured::new(f.store.clone(), f.ctx.lock.clone()).with_limit(10);
    captured(&mut c);
    let out = cap_output(c, true, 1_000, &f.store, &f.ctx.lock);
    let r = out.pointer.clone().expect("a pointer");
    assert_eq!(r.len, 10);
    assert_eq!(
        out.content,
        format!("0123456789\n{}\nabcdefghij", dropped_marker(20, &r, 10))
    );

    // A success: the stored bytes once, then the marker.
    let mut c = Captured::new(f.store.clone(), f.ctx.lock.clone()).with_limit(10);
    captured(&mut c);
    let out = cap_output(c, false, 1_000, &f.store, &f.ctx.lock);
    let r = out.pointer.clone().unwrap();
    assert_eq!(
        out.content,
        format!("0123456789\n{}", dropped_marker(20, &r, 10))
    );

    // Through Bash with the store-limit hook.
    let mut f = fixture();
    f.ctx = f.ctx.with_store_limit(10);
    let out = f
        .call(
            "Bash",
            json!({"command": "printf 0123456789abcdefghij; exit 1"}),
        )
        .await;
    let r = out.pointer.clone().expect("a pointer");
    assert_eq!(
        out.content,
        format!(
            "0123456789\n{}\nabcdefghij\nexit code: 1",
            dropped_marker(20, &r, 10)
        )
    );
}

#[tokio::test]
async fn large_stored_output_whole_read_points_to_offset_and_limit_not_grep() {
    let mut f = fixture();
    f.ctx = f.ctx.with_cap_chars(100);
    // About 590 KB of output, over the 256 KiB limit for a whole read.
    let out = f.call("Bash", json!({"command": "seq 1 100000"})).await;
    let pointer = out.pointer.clone().expect("a pointer").to_string();

    let out = f.call("ReadStored", json!({"pointer": pointer})).await;
    assert!(out.is_error, "{out:?}");
    assert!(out.content.contains("stored output is"), "{out:?}");
    assert!(out.content.contains("`offset` and `limit`"), "{out:?}");
    // Grep cannot search stored output, so the error must not send the model there.
    assert!(!out.content.contains("Grep"), "{out:?}");
    assert!(!out.content.contains("file is"), "{out:?}");

    // A ranged read of the same blob still works.
    let out = f
        .call(
            "ReadStored",
            json!({"pointer": pointer, "offset": 99999, "limit": 2}),
        )
        .await;
    assert!(!out.is_error, "{out:?}");
    assert_eq!(out.content, " 99999\t99999\n100000\t100000\n");
}
