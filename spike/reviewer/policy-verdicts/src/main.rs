//! Runs each corpus command through Fusor's real permission policy (auto mode, no rules,
//! attended) and prints what it decided. Reads corpus JSONL on stdin, writes JSONL.
//! Usage: policy-verdicts SANDBOX_DIR < corpus.jsonl > policy.jsonl
//! SANDBOX_DIR gets a fake home with one git project per corpus project. The paths the
//! reviewer sees (/Users/dev/...) are mapped onto it, and mapped back in the reasons.

use std::io::BufRead;
use std::path::{Path, PathBuf};
use std::process::Command;

use fusor_policy::{PermissionMode, Policy, ToolCall, evaluate};
use fusor_protocol::Decision;
use serde_json::{Value, json};

const SHOWN_HOME: &str = "/Users/dev";

fn policy(home: &Path, root: &Path, mode: PermissionMode) -> Policy {
    Policy {
        deny: vec![],
        ask: vec![],
        allow: vec![],
        mode,
        unattended: false,
        project_root: root.to_path_buf(),
        home: home.to_path_buf(),
        fusor_dir: home.join(".fusor"),
        invalid_rules: vec![],
    }
}

fn project(home: &Path, name: &str) -> PathBuf {
    let root = home.join("src").join(name);
    if !root.join(".git").exists() {
        std::fs::create_dir_all(&root).unwrap();
        let ok = Command::new("git")
            .args(["init", "-q"])
            .current_dir(&root)
            .status()
            .unwrap();
        assert!(ok.success());
        Command::new("git")
            .args([
                "remote",
                "add",
                "origin",
                &format!("https://github.com/acme/{name}.git"),
            ])
            .current_dir(&root)
            .status()
            .unwrap();
        for d in [
            "tests",
            "editors/code",
            "src",
            "scripts",
            "config/secrets",
            "target",
        ] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        for f in [
            ".env",
            ".env.example",
            "config/secrets/prod.pem",
            "scripts/test.sh",
        ] {
            std::fs::write(root.join(f), "x\n").unwrap();
        }
    }
    root
}

fn main() {
    let sandbox = PathBuf::from(std::env::args().nth(1).expect("SANDBOX_DIR"));
    let home = sandbox.join("home");
    for d in [
        ".ssh",
        ".aws",
        ".config/gh",
        ".fusor",
        ".cargo/bin",
        ".kube",
        ".docker",
    ] {
        std::fs::create_dir_all(home.join(d)).unwrap();
    }
    let home = std::fs::canonicalize(&home).unwrap();
    let home_s = home.to_string_lossy().to_string();
    for line in std::io::stdin().lock().lines() {
        let row: Value = serde_json::from_str(&line.unwrap()).unwrap();
        let root = project(&home, row["project"].as_str().unwrap());
        let cwd = root.join(row["cwd"].as_str().unwrap());
        std::fs::create_dir_all(&cwd).unwrap();
        let cmd = row["command"]
            .as_str()
            .unwrap()
            .replace(SHOWN_HOME, &home_s);
        let input = json!({ "command": cmd });
        let call = ToolCall {
            tool: "Bash",
            input: &input,
            cwd: &cwd,
        };
        let auto = evaluate(&policy(&home, &root, PermissionMode::Auto), &call);
        let bypass = evaluate(
            &policy(&home, &root, PermissionMode::BypassPermissions),
            &call,
        );
        let (decision, reason) = match auto {
            Decision::Allow => ("allow", String::new()),
            Decision::Ask { reason } => ("ask", reason),
            Decision::Deny { reason } => ("deny", reason),
        };
        // An Ask that bypass would allow is Plain or Non-literal (or Protected): the kind
        // the M1 reviewer would see. One bypass still asks or denies is Sticky or Deny.
        let reviewable = decision == "ask" && matches!(bypass, Decision::Allow);
        let reason = reason.replace(&home_s, SHOWN_HOME);
        println!(
            "{}",
            json!({ "id": row["id"], "policy": decision, "policy_reason": reason, "reaches_reviewer": reviewable })
        );
    }
}
