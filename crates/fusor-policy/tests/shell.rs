//! Shell splitting, the read-only set and the Denied class.

use std::path::Path;

use fusor_policy::{SimpleCommand, denied_class, is_read_only, is_secret_path, split_commands};

fn split(cmd: &str) -> Vec<SimpleCommand> {
    split_commands(cmd).unwrap_or_else(|e| panic!("{cmd:?} should parse: {e}"))
}

fn argvs(cmd: &str) -> Vec<Vec<String>> {
    split(cmd).into_iter().map(|c| c.argv).collect()
}

fn one(cmd: &str) -> SimpleCommand {
    let mut cmds = split(cmd);
    assert_eq!(cmds.len(), 1, "{cmd:?}");
    cmds.remove(0)
}

#[test]
fn splits_on_every_separator() {
    assert_eq!(
        argvs("a 1 && b 2 || c; d | e |& f & g\nh"),
        [
            vec!["a", "1"],
            vec!["b", "2"],
            vec!["c"],
            vec!["d"],
            vec!["e"],
            vec!["f"],
            vec!["g"],
            vec!["h"]
        ]
    );
}

#[test]
fn descends_into_subshells_substitutions_and_bodies() {
    let got = argvs(
        "echo $(rm -rf x) `id`; (rm a); { b; }; if c; then d; fi; for i in 1; do e; done; \
         while f; do g; done; case x in y) h;; esac; fn() { k; }; ! m; echo \"$(n)\"",
    );
    let names: Vec<&str> = got
        .iter()
        .filter_map(|a| a.first())
        .map(String::as_str)
        .collect();
    for want in [
        "echo", "rm", "id", "b", "c", "d", "e", "f", "g", "h", "k", "m", "n",
    ] {
        assert!(names.contains(&want), "{want} missing from {names:?}");
    }
}

#[test]
fn words_are_unquoted() {
    assert_eq!(
        one(r#"echo "a b" 'c d' e\ f g"h"'i'"#).argv,
        ["echo", "a b", "c d", "e f", "ghi"]
    );
    assert_eq!(one(r#"echo "a\"b\$c""#).argv, ["echo", "a\"b$c"]);
}

#[test]
fn assignments_and_redirects_are_recorded() {
    let c = one("A=1 B='x y' make -j > out 2>&1 < in");
    assert_eq!(c.argv, ["make", "-j"]);
    assert_eq!(
        c.assignments,
        [("A".into(), "1".into()), ("B".into(), "x y".into())]
    );
    let targets: Vec<(&str, &str)> = c
        .redirects
        .iter()
        .map(|r| (r.op.as_str(), r.target.as_str()))
        .collect();
    assert_eq!(targets, [(">", "out"), (">&", "1"), ("<", "in")]);
    // A redirect on a compound statement applies to every command inside it.
    for c in split("{ a; b; } > out") {
        assert_eq!(c.redirects.len(), 1, "{:?}", c.argv);
    }
    // Bare and declared assignments become commands too.
    let cmds = split("PATH=/tmp; export X=1");
    assert_eq!(cmds[0].argv, Vec::<String>::new());
    assert_eq!(cmds[0].assignments, [("PATH".into(), "/tmp".into())]);
    assert_eq!(cmds[1].argv[0], "export");
    assert_eq!(cmds[1].assignments, [("X".into(), "1".into())]);
}

#[test]
fn heredoc_bodies_are_data_but_substitutions_in_them_run() {
    let c = split("cat <<'EOF'\n$(rm x)\nEOF");
    assert_eq!(c.len(), 1, "a quoted heredoc body is data");
    assert_eq!(c[0].redirects[0].op, "<<");
    let names: Vec<String> = split("cat <<EOF\nhi $(rm x)\nEOF")
        .into_iter()
        .map(|c| c.argv[0].clone())
        .collect();
    assert!(names.contains(&"rm".to_string()), "{names:?}");
}

#[test]
fn nested_shells_and_eval_are_split() {
    let names: Vec<String> = split("bash -c 'git push origin' && eval \"rm x\"")
        .into_iter()
        .map(|c| c.argv[0].clone())
        .collect();
    for want in ["bash", "git", "eval", "rm"] {
        assert!(
            names.contains(&want.to_string()),
            "{want} missing from {names:?}"
        );
    }
}

#[test]
fn dangling_operator_is_unparseable() {
    for cmd in [
        "npm test &&",
        "npm test ||",
        "ls |",
        "a; ;",
        "diff <(ls) b",
        "ls >(cat)",
        "echo 'unterminated",
        "if true; then",
    ] {
        assert!(
            split_commands(cmd).is_err(),
            "{cmd:?} should be unparseable"
        );
    }
}

/// The policy's own walk marks a refused construct and reads on (Task 12b); every other
/// caller still gets the whole line refused, with the construct's reason, wherever it
/// stands on the line.
#[test]
fn a_refused_construct_still_refuses_the_whole_split() {
    for (construct, why) in [
        ("diff <(true) ok.txt", "process substitution"),
        ("echo ${x:-`a`}", "parameter expansion"),
        ("cat <<A <<B\nx\nA\ny\nB", "does not parse"),
        ("tr\\\nap x", "backslash-newline"),
        ("echo a\u{b}b", "control character"),
        ("echo \\ #x", "escaped blank"),
        ("echo '$(id)' $((1+2))", "quoted text"),
        (
            "find . -exec find . -exec find . -exec find . -exec find . -exec find . -exec ls {} + {} + {} + {} + {} + {} +",
            "nested too deeply",
        ),
    ] {
        let mut lines = vec![
            construct.to_owned(),
            format!("cat a; {construct}"),
            format!("echo $({construct}\n) && ls"),
        ];
        if !construct.contains('\'') {
            lines.push(format!("bash -c '{construct}'"));
        }
        for line in lines {
            let e = split_commands(&line).unwrap_err();
            assert!(e.reason.contains(why), "{line:?}: {e}");
        }
    }
}

#[test]
fn code_text_in_quotes_with_arithmetic_is_unparseable() {
    // The literal text becomes code once arithmetic evaluates `$x`.
    assert!(split_commands("x='a[$(rm -rf ~)]'; echo $((x))").is_err());
    assert!(split_commands("x='$(id)'; echo ${x@P}").is_err());
    // Either on its own is fine.
    assert!(split_commands("echo '$(id)'").is_ok());
    assert!(split_commands("echo $((1+2))").is_ok());
}

#[test]
fn read_only_set() {
    for cmd in [
        "git status",
        "git diff HEAD~1",
        "git log --oneline -5",
        "git branch",
        "git branch -a -v",
        "git branch --list 'feat*'",
        "git remote -v",
        "ls -la",
        "rg foo src",
        "grep -n foo a.txt",
        "find . -name '*.rs'",
        "fd -e rs",
        "cat a 2>/dev/null",
        "cat a 2>&1",
        "wc -l < a",
        "env",
        "jq . a.json",
        "LC_ALL=C sort a",
        "echo hi > /dev/null",
        "[ -f a ]",
    ] {
        let cmds = split(cmd);
        assert!(cmds.iter().all(is_read_only), "{cmd:?} should be read-only");
    }
    for cmd in [
        "rg --pre x foo",
        "cat a > b",
        "cat a >> b",
        "echo hi &> b",
        "git push",
        "git branch new",
        "git branch -D x",
        "git remote add o u",
        "git -C /tmp/other status",
        "git -c core.pager=x log",
        "git diff --output=f",
        "git diff --ext-diff",
        "git grep -O foo",
        "env FOO=1 ls",
        "env ls",
        "find . -delete",
        "find . -exec rm {} ;",
        "fd -x rm",
        "fd -HX rm",
        "sort -o out a",
        "sort --compress-program=sh a",
        "uniq a b",
        "tree -o out",
        "printf -v x %s y",
        "test -v x",
        "date -s now",
        "PATH=/tmp ls",
        "GIT_DIR=/x git status",
        "make",
        "cd /",
        "$X a",
        "rg --hostname-bin x foo",
        "cat $F",
        "cat *",
        "cat ~/$D/x",
        "ls {a,b}",
        "cat \"$HOME\"",
        "cat a.txt > b",
        "cat <<< x",
        "grep -rn foo .",
        "grep -R foo .",
        "grep --recursive foo .",
        "grep -d recurse foo .",
        "rg -uu foo",
        "rg -. foo",
        "rg --hidden foo",
        "diff -r a b",
        "diff --recursive a b",
    ] {
        let cmds = split(cmd);
        assert!(
            !cmds.iter().all(is_read_only),
            "{cmd:?} should not be read-only"
        );
    }
}

#[test]
fn denied_class_members() {
    for (cmd, class) in [
        ("git push", "git push"),
        ("git push --force origin main", "git push"),
        ("git -C x push", "git push"),
        ("/usr/bin/git push", "git push"),
        (
            "git -c alias.p=push p",
            "git config that writes a key outside the safe list, opens an editor, or cannot be read",
        ),
        ("git reset --hard HEAD~1", "force operation"),
        ("git clean -fdx", "force operation"),
        ("git clean --force", "force operation"),
        ("git checkout -f main", "force operation"),
        ("git branch -D x", "force operation"),
        ("git branch --delete --force x", "force operation"),
        ("npm publish", "deploy tool"),
        ("pnpm publish --access public", "deploy tool"),
        ("yarn publish", "deploy tool"),
        ("cargo publish", "deploy tool"),
        ("twine upload dist/*", "deploy tool"),
        ("docker push img", "deploy tool"),
        ("kubectl -n prod apply -f x.yaml", "deploy tool"),
        ("kubectl delete pod x", "deploy tool"),
        ("kubectl replace -f x", "deploy tool"),
        ("helm install x y", "deploy tool"),
        ("helm upgrade x y", "deploy tool"),
        ("helm uninstall x", "deploy tool"),
        ("terraform apply", "deploy tool"),
        ("terraform -chdir=x destroy", "deploy tool"),
        ("gh release create v1", "deploy tool"),
        ("fly deploy", "deploy tool"),
        ("flyctl deploy", "deploy tool"),
        ("vercel --prod", "deploy tool"),
        ("vercel deploy", "deploy tool"),
        ("netlify deploy --prod", "deploy tool"),
        ("wrangler deploy", "deploy tool"),
        ("wrangler publish", "deploy tool"),
        ("npx wrangler deploy", "deploy tool"),
        ("sudo git push", "git push"),
        ("timeout 5 git push", "git push"),
        ("xargs -n1 git push", "git push"),
        ("env -i A=1 git push", "git push"),
        ("git send-pack origin", "git push"),
        ("git subtree push --prefix x o main", "git push"),
        ("git lfs push origin", "git push"),
        ("git-push origin", "git push"),
    ] {
        assert_eq!(denied_class(&one(cmd)), Some(class), "{cmd:?}");
    }
    for cmd in [
        "git status",
        "git commit -m 'push it'",
        "git log --grep=push",
        "git reset HEAD~1",
        "git clean -n",
        "git checkout main",
        "git branch -d x",
        "npm test",
        "cargo build",
        "docker build .",
        "kubectl get pods",
        "helm list",
        "terraform plan",
        "gh release list",
        "vercel dev",
        "wrangler dev",
        "git -C",
        "git -c",
    ] {
        assert_eq!(denied_class(&one(cmd)), None, "{cmd:?}");
    }
}

#[test]
fn secret_path_set() {
    let home = Path::new("/home/u");
    let fusor = Path::new("/home/u/.fusor");
    for p in [
        "/home/u/.ssh/id_rsa",
        "/home/u/.ssh",
        "/home/u/.aws/credentials",
        "/home/u/.gnupg/x",
        "/home/u/.config/gcloud/creds.json",
        "/home/u/.kube/config",
        "/home/u/.docker/config.json",
        "/home/u/.netrc",
        "/home/u/.claude/.credentials.json",
        "/home/u/.codex/auth.json",
        "/home/u/.fusor/trust.json",
        "/work/repo/.env",
        "/work/repo/app/.env.local",
        "/work/repo/.env/x",
        "/home/u/.SSH/id_rsa",
        "/work/repo/.ENV",
    ] {
        assert!(is_secret_path(Path::new(p), home, fusor), "{p}");
    }
    for p in [
        "/home/u/.claude/settings.json",
        "/home/u/.codex/config.toml",
        "/home/u/.kube/cache/x",
        "/work/repo/.env.example",
        "/work/repo/.env.sample",
        "/work/repo/.env.template",
        "/work/repo/.envrc",
        "/work/repo/env",
        "/other/.ssh/id_rsa",
    ] {
        assert!(!is_secret_path(Path::new(p), home, fusor), "{p}");
    }
    // FUSOR_HOME moves the trust file.
    assert!(is_secret_path(
        Path::new("/tmp/fh/trust.json"),
        home,
        Path::new("/tmp/fh")
    ));
    assert!(!is_secret_path(
        Path::new("/home/u/.fusor/trust.json"),
        home,
        Path::new("/tmp/fh")
    ));
}

#[test]
fn arithmetic_on_variables_is_unparseable() {
    for cmd in [
        "echo $((x))",
        "echo $(($x + 1))",
        "((x++))",
        "for ((i=0;i<3;i++)); do ls; done",
        "[[ $a -eq 1 ]]",
        "[[ a -lt b ]]",
        "[[ -v a[i] ]]",
        "echo ${a[$i]}",
        "a[i]=2",
        "echo ${x:y}",
        "echo ${a[@]}",
        "echo ${a[1]}",
        "echo ${x:1:2}",
        "echo ${x:-def}",
        "echo ${#x}",
        "echo ${@:y}",
        "cat ${x[@]:y}",
        "echo ${!y}",
        "echo ${y@P}",
        "[[ -v $y ]]",
    ] {
        assert!(
            split_commands(cmd).is_err(),
            "{cmd:?} should be unparseable"
        );
    }
    for cmd in [
        "echo $((1+2))",
        "echo $(( 3 * (2+1) ))",
        "((1+2))",
        "echo ${HOME} $HOME $1 $@",
        "[[ -f a && $x == y ]]",
        "[[ 1 -eq 1 ]]",
    ] {
        assert!(split_commands(cmd).is_ok(), "{cmd:?} should parse");
    }
}

#[test]
fn find_exec_and_fd_exec_commands_are_split() {
    let names: Vec<String> = split(r"find . -name x -exec rm {} \; -o -execdir git push +")
        .into_iter()
        .map(|c| c.argv[0].clone())
        .collect();
    assert_eq!(names, ["find", "rm", "git"]);
    let c = split("fd -e rs -x git push");
    assert_eq!(c[1].argv, ["git", "push"]);
}

// Review round 4.

#[test]
fn r4_backslash_newline_inside_a_word_joins_it() {
    // Round 5: a backslash-newline not preceded by a blank is unparseable, wherever it is.
    for cmd in [
        "tr\\\nap 'touch PWNED' EXIT",
        "cat .e\\\nnv",
        "echo \"a\\\nb\"",
        "echo 'a\\\nb'",
        "bash -c 'git pu\\\nsh'",
        "echo \\)#x; tr\\\nap 'touch PWNED' EXIT",
        "$(true)#x; git pu\\\nsh origin main",
    ] {
        assert!(
            split_commands(cmd).is_err(),
            "{cmd:?} should be unparseable"
        );
    }
    // Between words it is a normal line continuation, and a comment ends at the newline.
    assert_eq!(
        one("cargo build \\\n  --release").argv,
        ["cargo", "build", "--release"]
    );
    assert_eq!(
        one("cargo build\t\\\n--release").argv,
        ["cargo", "build", "--release"]
    );
    assert_eq!(
        argvs("echo a # c \\\necho b"),
        [["echo", "a"], ["echo", "b"]]
    );
    // An escaped backslash before a newline is not a continuation.
    assert_eq!(
        argvs("echo a\\\\\necho b"),
        [["echo", "a\\"], ["echo", "b"]]
    );
}

#[test]
fn r4_ansi_c_strings_are_decoded() {
    let c = one(r"cat $'\x2eenv'");
    assert_eq!(c.argv, ["cat", ".env"]);
    assert!(!c.non_literal);
    assert_eq!(one("cat $'.env'").argv, ["cat", ".env"]);
    assert_eq!(
        one(r#"echo $'a\tb\n\\\'\"\101\u00e9\cA'"#).argv,
        ["echo", "a\tb\n\\'\"A\u{e9}\u{1}"]
    );
    assert_eq!(one(r"cat x$'\056'env").argv, ["cat", "x.env"]);
    assert!(split_commands(r"cat $'\q'").is_err());
    assert!(split_commands(r"cat $'\xZZ'").is_err());
}

// Review round 5.

#[test]
fn r5_touching_word_parts_are_unparseable() {
    for cmd in [
        r"cat '.'\env",
        r#"cat ".e"\nv"#,
        r"cat ~/'.ss'\h/id_rsa",
        r"'tr'\ap 'touch PWNED2' EXIT",
        r"cat $'.'\env",
        r"git 'pu'\sh origin main",
    ] {
        assert!(
            split_commands(cmd).is_err(),
            "{cmd:?} should be unparseable"
        );
    }
    // Ordinary concatenations still parse as one word; tree-sitter splits a backslash
    // escape after a quote too, so that is unparseable.
    assert_eq!(one(r#"cat a"b"'c'"#).argv, ["cat", "abc"]);
    assert_eq!(one(r"cat a\ b\d").argv, ["cat", "a bd"]);
    assert!(split_commands(r#"cat a"b"'c'\d"#).is_err());
}

#[test]
fn r5_trap_actions_and_coproc_bodies_are_split() {
    let got = argvs("trap 'git push origin main' EXIT");
    assert!(
        got.contains(&vec![
            "git".into(),
            "push".into(),
            "origin".into(),
            "main".into()
        ]),
        "{got:?}"
    );
    // A simple `coproc` keeps its words (the policy strips it as a wrapper); a compound
    // body, which tree-sitter splits into words, is unparseable.
    assert_eq!(
        one("coproc git push origin main").argv,
        ["coproc", "git", "push", "origin", "main"]
    );
    for cmd in ["coproc { git push; }", "coproc X { git push; }"] {
        assert!(split_commands(cmd).is_err(), "{cmd:?}");
    }
}

// Task 10b.

#[test]
fn r6_words_after_a_redirect_target_are_arguments() {
    assert_eq!(
        one("git >/dev/null push origin main").argv,
        ["git", "push", "origin", "main"]
    );
    assert_eq!(
        one("cat 2>/dev/null ~/.ssh/id_rsa").argv,
        ["cat", "~/.ssh/id_rsa"]
    );
    assert_eq!(
        one("cp 2>/dev/null ~/.ssh/id_rsa /tmp/k").argv,
        ["cp", "~/.ssh/id_rsa", "/tmp/k"]
    );
    assert_eq!(
        one("cat <<EOF ~/.ssh/id_rsa\nhello\nEOF").argv,
        ["cat", "~/.ssh/id_rsa"]
    );
    // The redirect keeps its first destination only.
    let c = one("cat a >x b c");
    assert_eq!(c.argv, ["cat", "a", "b", "c"]);
    assert_eq!(c.redirects.len(), 1);
    assert_eq!(c.redirects[0].target, "x");
    // A redirect inside a heredoc line applies to the command.
    let c = one("cat <<EOF >out\nbody\nEOF");
    assert!(
        c.redirects.iter().any(|r| r.op == ">" && r.target == "out"),
        "{c:?}"
    );
    // Extra words after a compound command's redirect are a syntax error in Bash.
    for cmd in [
        "{ ls; } >a b",
        "f() { ls; } > a b",
        r"cat >/dev/null '.'\env",
    ] {
        assert!(split_commands(cmd).is_err(), "{cmd:?}");
    }
}

#[test]
fn r6_for_values_are_checked_one_by_one() {
    for cmd in [
        r#"for f in '.'\env; do cat "$f"; done"#,
        r#"for f in ~/'.ss'\h/id_rsa; do cat "$f"; done"#,
    ] {
        assert!(split_commands(cmd).is_err(), "{cmd:?}");
    }
    let loop_var = split("for f in src .env; do cat \"$f\"; done")
        .into_iter()
        .find(|c| c.argv.is_empty())
        .unwrap();
    assert_eq!(
        loop_var.assignments,
        [
            ("f".to_owned(), "src".to_owned()),
            ("f".to_owned(), ".env".to_owned())
        ]
    );
}

#[test]
fn r6_control_characters_and_escaped_comments_are_unparseable() {
    for cmd in [
        "ls \\\r\nrm -rf ~/x",
        "ls\rrm x",
        "ls\u{b}rm x",
        "ls\u{1}",
        "ls\u{7f}",
        "bash -c $'ls\\r'",
        // A nested script that does not parse (here: process substitution) fails the
        // whole reading for every caller that is not the deny-rule path (PR #50, G2).
        "bash -c 'cd /w/tasks/t2/work; ./run <(true)'",
        "bash -c 'git push; cat <(true)'",
        "sh -c 'x; ('",
        "sh -c $'git push\\n('",
        "echo \\ #; git push origin main",
        "echo \\\t#; touch /tmp/PWN",
    ] {
        assert!(
            split_commands(cmd).is_err(),
            "{cmd:?} should be unparseable"
        );
    }
    // An escaped backslash before the blank leaves a real comment, and tree-sitter reads
    // an escaped blank after one as Bash does.
    assert_eq!(argvs("echo \\\\ # x"), [vec!["echo", "\\"]]);
    assert_eq!(argvs("echo \\\\\\ # x"), [vec!["echo", "\\ #", "x"]]);
    assert_eq!(argvs("echo a\t# x"), [vec!["echo", "a"]]);
}

/// Scripts past the cap on possible commands that are not all parsed and judged fail the
/// whole reading for every caller but the deny-rule path (PR #50, G2).
#[test]
fn unjudged_tail_scripts_fail_the_reading() {
    let pad = "x ".repeat(100);
    for cmd in [
        format!("env --weird {pad}sh -c 'git push; ('"),
        format!(
            "env --weird {pad}{}",
            (0..12)
                .map(|i| format!("sh -c 'echo {i}' "))
                .collect::<String>()
        ),
    ] {
        assert!(
            split_commands(&cmd).is_err(),
            "{cmd:?} should be unparseable"
        );
    }
    assert!(split_commands(&format!("env --weird {pad}sh -c 'git push'")).is_ok());
}

/// More scripts than MAX_SCRIPTS leave the command unjudged, which fails the public
/// reading as an unparsed script does (PR #50, Greptile round 4).
#[test]
fn too_many_nested_scripts_fail_the_reading() {
    let evals: String = (0..20).map(|i| format!("eval a{i} ")).collect();
    assert!(split_commands(&format!("env --weird {evals}")).is_err());
    assert!(split_commands("env --weird eval a0 eval a1").is_ok());
}

// PR #53, Greptile round 3: every child shell in a line has an id of its own, however
// many scripts the line holds; only `eval` and `trap` run in the shell of the command.
#[test]
fn child_shell_ids_are_unique_across_scripts() {
    let cmds = split(
        "eval '(cd a1)'; eval '(cd a2)'; eval 'ls b1 | wc -l'; eval 'ls b2 | wc -c'; \
         trap '(cd c1)' EXIT; sh -c '(cd d1)'; bash -c 'cd d2'; (cd e1); echo $(cd e2); \
         cd e3 & find . -exec cd f1 \\; ; eval 'cd g1'; mapfile -C 'cd g2' -c 1 x; \
         compgen -C 'cd h1' x",
    );
    let shell_of = |argv: &[&str]| -> Vec<u32> {
        cmds.iter()
            .find(|c| c.argv == argv)
            .unwrap_or_else(|| panic!("no {argv:?} in {cmds:?}"))
            .shell
            .clone()
    };
    let children = [
        shell_of(&["cd", "a1"]),
        shell_of(&["cd", "a2"]),
        shell_of(&["ls", "b1"]),
        shell_of(&["wc", "-l"]),
        shell_of(&["ls", "b2"]),
        shell_of(&["wc", "-c"]),
        shell_of(&["cd", "c1"]),
        shell_of(&["cd", "d1"]),
        shell_of(&["cd", "d2"]),
        shell_of(&["cd", "e1"]),
        shell_of(&["cd", "e2"]),
        shell_of(&["cd", "e3"]),
        shell_of(&["cd", "f1"]),
        shell_of(&["cd", "h1"]),
    ];
    for (i, a) in children.iter().enumerate() {
        assert!(!a.is_empty(), "{i}: {a:?}");
        for b in &children[i + 1..] {
            assert_ne!(a, b, "{children:?}");
        }
    }
    // `eval` and a `mapfile -C` callback run in the shell of the command.
    assert!(shell_of(&["cd", "g1"]).is_empty());
    assert!(shell_of(&["cd", "g2"]).is_empty());
}

// PR #53 re-review of c86362e: a subscript evaluated as code fails the strict reading
// with a reason of its own.
#[test]
fn subscript_code_fails_the_reading_with_its_reason() {
    for cmd in [
        "unset \"a[$i]\"",
        "declare \"a[$i]=x\"",
        "read \"a[$i]\"",
        "printf -v \"a[$i]\" %s x",
    ] {
        let e = split_commands(cmd).unwrap_err();
        assert!(
            e.reason.contains("which Bash evaluates as code"),
            "{cmd}: {}",
            e.reason
        );
    }
}

// PR #55, Greptile: a command inside a nested script, a group or a function body is never
// the whole element of an outer and-or list, since the element's status is the script's
// or group's last command's.
#[test]
fn nested_and_grouped_commands_are_not_whole_list_elements() {
    let whole_in = |cmd: &str, argv: &[&str]| -> Vec<bool> {
        let cmds = split(cmd);
        let c = cmds
            .iter()
            .find(|c| c.argv == argv)
            .unwrap_or_else(|| panic!("no {argv:?} in {cmds:?}"));
        c.lists.iter().map(|p| p.whole).collect()
    };
    for (cmd, argv) in [
        (
            "eval 'cd missing; true' && cd .. && ls",
            &["cd", "missing"][..],
        ),
        ("eval 'cd missing' && cd .. && ls", &["cd", "missing"][..]),
        ("sh -c 'cd missing' && cd .. && ls", &["cd", "missing"][..]),
        (
            "{ cd missing; true; } && cd .. && ls",
            &["cd", "missing"][..],
        ),
        ("{ cd missing; } && cd .. && ls", &["cd", "missing"][..]),
        ("(cd missing) && cd .. && ls", &["cd", "missing"][..]),
        (
            r"find . -exec cd missing \; && cd .. && ls",
            &["cd", "missing"][..],
        ),
    ] {
        let whole = whole_in(cmd, argv);
        assert!(
            !whole.is_empty() && whole.iter().all(|w| !w),
            "{cmd}: {whole:?}"
        );
    }
    // Written directly as the element, a cd is whole; inside its own script's list it is
    // whole there and only there.
    assert_eq!(whole_in("cd a && cd .. && ls", &["cd", ".."]), [true]);
    assert_eq!(
        whole_in("eval 'cd a && ls' && cd .. && ls", &["cd", "a"]),
        [false, true]
    );
}

// PR #55, Greptile: a long and-or list is read in one pass, without recursing once per
// operator (at 5ce7470, 2,000 `&&`s overflowed an 8 MB stack).
#[test]
fn long_and_or_lists_are_read_quickly() {
    let cmd = vec!["true"; 20_000].join(" && ");
    let start = std::time::Instant::now();
    let cmds = split_commands(&cmd).unwrap();
    let took = start.elapsed();
    assert_eq!(cmds.len(), 20_000);
    assert!(cmds.iter().all(|c| c.lists.len() == 1 && c.lists[0].whole));
    assert!(took < std::time::Duration::from_secs(5), "{took:?}");
}

/// Ruling S33: tmux's shell commands are split as `sh -c` text is, every command of a
/// tmux command sequence is read, and a tmux command whose commands are not read fails
/// the reading.
#[test]
fn tmux_shell_commands_are_split_as_nested() {
    let s = |v: &[&str]| v.iter().map(|w| w.to_string()).collect::<Vec<_>>();
    let got = argvs(r"tmux new -d 'make test' \; run-shell -b 'cd x && ls'");
    for want in [s(&["make", "test"]), s(&["cd", "x"]), s(&["ls"])] {
        assert!(got.contains(&want), "{want:?} not in {got:?}");
    }
    // Several words: an argv (tmux 3) and a string for a shell (older tmux).
    let got = argvs("tmux new-window 'a b' c");
    assert!(got.contains(&s(&["a b", "c"])), "{got:?}");
    assert!(got.contains(&s(&["a", "b", "c"])), "{got:?}");
    // A command tmux hands a shell runs in the session's directory, not the caller's.
    assert!(
        split("tmux new -d ls")
            .iter()
            .any(|c| c.argv == ["ls"] && c.elsewhere)
    );
    assert!(!split("tmux -c ls").iter().any(|c| c.elsewhere));
    assert!(!split("sh -c ls").iter().any(|c| c.elsewhere));
    for cmd in [
        "tmux if-shell true ls",
        "tmux display-message '#(ls)'",
        "tmux run-shell -C ls",
        "tmux new -e A=1 ls",
        "tmux $X ls",
        "tmux nonesuch",
        "tmux -C",
    ] {
        assert!(split_commands(cmd).is_err(), "{cmd:?} should be unjudged");
    }
    assert!(split_commands("tmux ls").is_ok());
    assert!(split_commands("tmux attach -t s").is_ok());
}

/// Ruling S33: keystrokes typed into a terminal are in the Denied class.
#[test]
fn keystrokes_are_in_the_denied_class() {
    for cmd in [
        "tmux send-keys ls Enter",
        "tmux send ls",
        "tmux pasteb",
        r"tmux ls \; send-keys ls",
        "screen -X stuff ls",
        "screen -S s -p 0 -X stuff ls",
        "nohup screen -X paste .",
    ] {
        let cmds = split(cmd);
        assert!(
            cmds.iter().any(|c| denied_class(c).is_some()),
            "{cmd:?} should be in the Denied class"
        );
    }
    for cmd in ["tmux ls", "tmux attach", "screen -ls", "screen -X quit"] {
        assert_eq!(denied_class(&one(cmd)), None, "{cmd:?}");
    }
}
