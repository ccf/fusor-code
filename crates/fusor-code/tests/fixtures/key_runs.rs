//! Byte captures of three API-key launches. Expand the fixture for
//! this run's generated values. Never parse and re-encode a captured body.
use crate::common::{Env, OPENAI_TEST_KEY};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::process::Output;

pub fn command(env: &Env, format: &str) -> assert_cmd::Command {
    fs::set_permissions(env.home.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let mut cmd = env.fusor();
    cmd.env("OPENAI_API_KEY", OPENAI_TEST_KEY)
        .env("FUSOR_TEST_TODAY", "2026-11-12")
        .args(["--trust", "--output-format", format]);
    cmd
}

pub fn check(env: &Env, out: &Output, format: &str) {
    let mut captured = String::new();
    let mut append = |name: &str, bytes: &[u8]| {
        captured.push_str(&format!("--- {name} ---\n"));
        captured.push_str(std::str::from_utf8(bytes).unwrap());
        captured.push('\n');
    };
    append("stdout", &out.stdout);
    append("stderr", &out.stderr);
    for req in env.requests() {
        append("anthropic", &req.body);
    }
    for req in env.openai_requests() {
        append("openai", &req.body);
    }
    if format == "json" {
        let lead = env.lead_dir();
        append("lead log", &fs::read(lead.join("log.jsonl")).unwrap());
        append(
            "sidekick log",
            &fs::read(env.child_dirs()[0].join("log.jsonl")).unwrap(),
        );
        append("journal", &fs::read(lead.join("journal.jsonl")).unwrap());
    }
    captured.push_str("--- end ---\n");
    let fixture = match format {
        "text" => include_str!("key-text.txt").to_owned(),
        "stream-json" => include_str!("key-stream-json.txt").to_owned(),
        "json" => delegated(env),
        _ => unreachable!(),
    }
    .replace("<<REPO>>", env.repo_path().to_str().unwrap());
    let lead = env.lead_dir();
    let fixture = fixture
        .replace("<<VERSION>>", env!("CARGO_PKG_VERSION"))
        .replace("<<LEAD>>", lead.file_name().unwrap().to_str().unwrap())
        .replace("<<OS>>", std::env::consts::OS);
    if format == "json" {
        // policy_hashes is ordered by path, including the generated directory names.
        // Order only the expected entries. Keep every byte of the actual journal.
        let (_, hashes) = fixture.split_once(r#""policy_hashes":{"#).unwrap();
        let hashes = hashes.split_once('}').unwrap().0;
        let mut expected: Vec<_> = hashes.split(',').collect();
        expected.sort_unstable();
        check_bytes(&captured, &fixture.replace(hashes, &expected.join(",")));
    } else {
        check_bytes(&captured, &fixture);
    }
}

fn sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn delegated(env: &Env) -> String {
    let fixture = include_str!("key-json.txt");
    // All four requests carry the same prefix. Pin every copy to the first.
    let (_, first) = fixture.split_once("--- anthropic ---\n").unwrap();
    let (prefix, _) = first.split_once(r#""messages":"#).unwrap();
    let managed = if cfg!(target_os = "macos") {
        "/Library/Application Support/ClaudeCode"
    } else {
        "/etc/claude-code"
    };
    let cgroup = fusor_tools::cgroup::session().map_or_else(
        |_| String::new(),
        |cg| format!(r#","cgroup":"{}/fusor-<<LEAD>>-t1""#, cg.dir().display()),
    );
    let repo = env.repo_path();
    let project = repo.metadata().unwrap();
    let git = repo.join(".git").metadata().unwrap();
    let identity = format!(
        r"{}:{}\n{2}:{3}\n{2}:{3}\n",
        project.dev(),
        project.ino(),
        git.dev(),
        git.ino()
    );
    let hash = sha256(repo.join(".git").as_os_str().as_encoded_bytes());
    let settings = sha256(&fs::read(env.fusor_dir().join("settings.json")).unwrap());
    let side = &env.child_dirs()[0];
    fixture
        .replace("<<PREFIX>>", prefix)
        .replace("<<IDENTITY>>", &identity)
        .replace("<<MANAGED>>", managed)
        .replace("<<CGROUP>>", &cgroup)
        .replace("<<REPO_HASH>>", &hash[..16])
        .replace("<<SETTINGS_HASH>>", &settings)
        .replace("<<SIDE>>", side.file_name().unwrap().to_str().unwrap())
        .replace(
            "<<TASKS>>",
            env.tasks_dir().canonicalize().unwrap().to_str().unwrap(),
        )
        .replace(
            "<<HOME_REAL>>",
            env.home.path().canonicalize().unwrap().to_str().unwrap(),
        )
        .replace("<<HOME>>", env.home.path().to_str().unwrap())
}

fn check_bytes(mut actual: &str, mut expected: &str) {
    // Only these typed fields vary independently of the files on disk. A
    // repeated date or nonce must agree across logs, requests and envelopes.
    let mut named = BTreeMap::new();
    while let Some((literal, rest)) = expected.split_once("<<") {
        actual = actual.strip_prefix(literal).unwrap_or_else(|| {
            let at = actual
                .bytes()
                .zip(literal.bytes())
                .take_while(|(a, b)| a == b)
                .count();
            panic!(
                "different bytes at {at}: expected {:?}, got {:?}",
                literal[literal.floor_char_boundary(at)..]
                    .chars()
                    .take(80)
                    .collect::<String>(),
                actual[actual.floor_char_boundary(at)..]
                    .chars()
                    .take(80)
                    .collect::<String>()
            )
        });
        let (field, tail) = rest.split_once(">>").unwrap();
        let value = match field {
            "TIME" => {
                let time = actual.split_once('"').unwrap().0;
                time.parse::<fusor_protocol::Timestamp>().unwrap();
                time
            }
            "N" => {
                let n = actual.split_once(|c: char| !c.is_ascii_digit()).unwrap().0;
                n.parse::<u64>().unwrap();
                n
            }
            "DATE" | "SIDE_DATE" => {
                let date = &actual[..10];
                fusor_protocol::timestamp::parse_date(date).unwrap();
                date
            }
            "BASE" | "NOTES" | "FINDINGS" => {
                let n = if field == "BASE" { 40 } else { 32 };
                let hex = &actual[..n];
                assert!(hex.bytes().all(|b| b.is_ascii_hexdigit()));
                hex
            }
            _ => panic!("unknown fixture field {field}"),
        };
        if !matches!(field, "TIME" | "N") {
            assert_eq!(*named.entry(field).or_insert(value), value);
        }
        actual = &actual[value.len()..];
        expected = tail;
    }
    assert_eq!(actual, expected);
}
