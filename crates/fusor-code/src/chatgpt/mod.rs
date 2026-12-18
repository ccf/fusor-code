//! ChatGPT sign-in for the OpenAI provider.

// A request or a token must not be able to panic or print. The guard test below pins this.
#![cfg_attr(
    not(test),
    deny(
        clippy::indexing_slicing,
        clippy::arithmetic_side_effects,
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::print_stdout,
        clippy::print_stderr
    )
)]

pub(crate) mod store;

pub(crate) mod bridge;
pub(crate) mod command;
pub(crate) mod flow;
pub(crate) mod host;
pub(crate) mod idtoken;
pub(crate) mod issuer;
pub(crate) mod listener;
pub(crate) mod random;
pub(crate) mod refresh;
pub(crate) mod source;
pub(crate) mod token;

#[cfg(test)]
mod fake;

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::fs;

    use super::{issuer::Issuer, store};

    const LINTS: &str = "#![cfg_attr(not(test),deny(clippy::indexing_slicing,\
        clippy::arithmetic_side_effects,clippy::unwrap_used,clippy::expect_used,\
        clippy::print_stdout,clippy::print_stderr))]";

    // Production code precedes the final tests module. Include new files automatically.
    // The walk is flat, so the only directory allowed is the one holding test data.
    fn code_parts() -> BTreeMap<String, String> {
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/src/chatgpt");
        let mut parts = BTreeMap::new();
        for entry in fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let name = entry.file_name().into_string().unwrap();
            if !entry.file_type().unwrap().is_file() {
                assert_eq!(name, "testdata", "src/chatgpt has a subdirectory");
                continue;
            }
            if name == "fake.rs" || !name.ends_with(".rs") {
                continue;
            }
            let source = fs::read_to_string(entry.path())
                .unwrap()
                .replace("\r\n", "\n");
            let code = source
                .rsplit_once("#[cfg(test)]\nmod tests")
                .map_or(source.as_str(), |(code, _)| code);
            parts.insert(name, code.replace(r#"env!("CARGO_PKG_VERSION")"#, ""));
        }
        parts
    }

    fn forbid(file: &str, code: &str, patterns: &[&str]) {
        for pattern in patterns {
            assert!(!code.contains(pattern), "{file} contains {pattern}");
        }
    }

    #[test]
    fn a_release_build_has_no_issuer_override() {
        let parts = code_parts();
        for (file, code) in &parts {
            forbid(
                file,
                code,
                &[
                    "env::",
                    "env!(",
                    "option_env!",
                    "debug_assertions",
                    "feature =",
                    "Issuer::fake",
                ],
            );
            assert_eq!(
                code.matches("#[cfg(test)]").count(),
                usize::from(file == "mod.rs"),
                "{file}"
            );
            if file != "listener.rs" {
                forbid(file, code, &["http://"]);
            }
        }
        assert!(parts["mod.rs"].contains("#[cfg(test)]\nmod fake;"));

        let issuer = &parts["issuer.rs"];
        forbid(
            "issuer.rs",
            issuer,
            &[
                "for Issuer",
                "fs::",
                "File",
                "read_to_string",
                "include_str!",
                "include_bytes!",
                "settings",
                "Settings",
                // No second way to make or change one: a setter, a swap or an alias.
                "mut self",
                ".scheme = ",
                ".host = ",
                ".port = ",
                ".text = ",
                "mem::",
                "= Issuer",
            ],
        );
        let lines: Vec<_> = issuer.lines().map(str::trim).collect();
        let definition = lines
            .iter()
            .position(|line| *line == "pub(crate) struct Issuer {")
            .unwrap();
        // No attribute, so no derive: what precedes the definition and its comments
        // is the end of another item.
        let before = lines[..definition]
            .iter()
            .rfind(|line| !line.is_empty() && !line.starts_with("//"))
            .unwrap();
        assert!(before.ends_with([';', '}']), "before Issuer: {before}");
        let openai = lines
            .iter()
            .position(|line| *line == "pub(crate) fn openai() -> Self {")
            .unwrap();
        let next_fn = lines
            .iter()
            .enumerate()
            .skip(openai + 1)
            .find(|(_, line)| line.contains("fn "))
            .map_or(lines.len(), |(i, _)| i);

        // Count literals, including ones inside Option or Result constructors.
        let mut literals = Vec::new();
        for (i, line) in lines.iter().enumerate() {
            for spelling in ["Self {", "Issuer {"] {
                for (offset, _) in line.match_indices(spelling) {
                    let prefix = line[..offset].trim_end();
                    if !["->", "-> &", "struct", "impl"]
                        .iter()
                        .any(|s| prefix.ends_with(s))
                    {
                        literals.push(i);
                    }
                }
            }
        }
        assert_eq!(
            literals.len(),
            1,
            "Issuer literals on lines {literals:?} (zero-based)"
        );
        assert!(literals[0] > openai && literals[0] < next_fn);
        let actual = Issuer::openai();
        assert_eq!(actual.as_str(), "https://auth.openai.com");
        assert_eq!(actual.as_str(), store::ISSUER);
    }

    #[test]
    fn only_a_refusal_that_still_holds_ends_a_sign_in() {
        let parts = code_parts();
        // Every way to name the state: a glob import or an alias would hide one.
        for (file, code) in &parts {
            forbid(
                file,
                code,
                &["State::*", "State::{", "State as", "= State;"],
            );
            let uses = usize::from(file == "store.rs") * 3;
            assert_eq!(code.matches("State::Ended").count(), uses, "{file}");
        }
        let store = &parts["store.rs"];
        // Reading and writing the record, and the one place that sets the state.
        assert_eq!(store.matches("\"ended\" => State::Ended,").count(), 1);
        assert_eq!(store.matches("State::Ended => \"ended\",").count(), 1);
        let (_, body) = store.split_once("fn end_if_holds(").unwrap();
        let (body, _) = body.split_once("fn ").unwrap_or((body, ""));
        assert_eq!(body.matches("record.state = State::Ended;").count(), 1);
    }

    #[test]
    fn the_sign_in_code_never_prints_and_has_no_deliberate_panic() {
        let parts = code_parts();
        let compact: String = parts["mod.rs"].split_whitespace().collect();
        assert!(compact.contains(LINTS), "the lint attribute is missing");
        for (file, code) in parts {
            // The lints cover what a text search cannot: indexing and arithmetic.
            let code = code
                .replace("clippy::print_stdout", "")
                .replace("clippy::print_stderr", "");
            forbid(
                &file,
                &code,
                &[
                    "allow(",
                    "stderr",
                    "stdout",
                    "unwrap(",
                    ".unwrap_err()",
                    ".expect_err(",
                    "expect(",
                    "println!",
                    "eprintln!",
                    "print!",
                    "eprint!",
                    "dbg!",
                    "tracing::",
                    "log::",
                    "panic!",
                    "unreachable!",
                    "todo!",
                    "unimplemented!",
                    "assert!",
                    "assert_eq!",
                    "assert_ne!",
                    "assert_matches!",
                    "Command::new",
                    "process::",
                ],
            );
        }
    }
}
