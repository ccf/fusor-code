//! `fusor stats`: per-model usage and cost from the session log, cold resumes and
//! unexpected cache misses.

mod common;

use std::fs;
use std::path::PathBuf;
use std::str::FromStr;
use std::sync::Arc;

use common::{Env, end_turn, events, tool_call, usage};
use fusor_protocol::{
    BlobRef, CacheIntent, CacheTier, ContentBlock, Effort, LogEvent, Message, ModelRef, ProviderId,
    RequestMeta, Role, SessionMeta, StopReason, Timestamp, Usage,
};
use fusor_store::{LogRecord, SCHEMA_VERSION, SessionStore};
use rust_decimal::Decimal;
use serde_json::{Value, json};
use time::SignedDuration as Duration;

fn json_out(out: &[u8]) -> Value {
    serde_json::from_slice(out).unwrap_or_else(|e| panic!("{e}: {}", String::from_utf8_lossy(out)))
}

fn decimal(v: &Value) -> Decimal {
    Decimal::from_str(v.as_str().unwrap_or_else(|| panic!("{v}"))).unwrap()
}

#[test]
fn stats_totals_match_the_session_log() {
    let env = Env::new();
    env.respond_then(
        tool_call(
            "toolu_1",
            "Glob",
            json!({"pattern": "*"}),
            usage(120, 2000, 0, 40),
        ),
        end_turn("done", usage(30, 100, 2000, 25)),
    );
    let run = env
        .fusor()
        .args(["-p", "list files", "--no-delegate", "--trust"])
        .output()
        .unwrap();
    assert_eq!(run.status.code(), Some(0), "{run:?}");

    let log = env.log();
    let turns = events(&log, "model_turn");
    assert_eq!(turns.len(), 2);
    let logged: Decimal = turns.iter().map(|t| decimal(&t["cost_usd"])).sum();
    let sum = |field: &str| -> u64 {
        turns
            .iter()
            .map(|t| {
                let u = &t["usage"];
                match field {
                    "cache_write_5m" => u["cache_writes"]["5m"].as_u64().unwrap_or(0),
                    "cache_write_1h" => u["cache_writes"]["1h"].as_u64().unwrap_or(0),
                    _ => u[field].as_u64().unwrap(),
                }
            })
            .sum()
    };

    let out = env
        .fusor()
        .args(["stats", "last", "--json"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let v = json_out(&out.stdout);
    let id = env.sessions()[0]
        .file_name()
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned();
    assert_eq!(v["session_id"], id);
    assert_eq!(decimal(&v["total"]["cost_usd"]), logged);
    let model = &v["models"]["anthropic:claude-opus-5-5"];
    assert_eq!(decimal(&model["cost_usd"]), logged);
    for field in [
        "input",
        "cache_write_5m",
        "cache_write_1h",
        "cache_read",
        "output",
    ] {
        assert_eq!(model[field].as_u64().unwrap(), sum(field), "{field}");
        assert_eq!(v["total"][field].as_u64().unwrap(), sum(field), "{field}");
    }
    assert_eq!(v["wasted_spend_usd"], Value::Null);
    assert_eq!(v["lead_only_range_usd"], Value::Null);

    // By id as well, and as text.
    let by_id = env.fusor().args(["stats", &id, "--json"]).output().unwrap();
    assert_eq!(json_out(&by_id.stdout), v);
    let text = env.fusor().args(["stats", "last"]).output().unwrap();
    assert_eq!(text.status.code(), Some(0));
    let text = String::from_utf8_lossy(&text.stdout);
    assert!(text.contains("claude-opus-5-5"), "{text}");
    assert!(text.contains(&logged.to_string()), "{text}");
}

#[test]
fn stats_flag_unexpected_cache_miss() {
    let env = Env::new();
    let id = write_log(&env, |t0| {
        let same = prefix("a");
        vec![
            // Turn 1 writes the cache.
            turn(
                t0,
                1_000,
                same.clone(),
                Usage {
                    input: 10,
                    output: 20,
                    ..Usage::with_write(CacheTier::H1, 5000)
                },
            ),
            // Turn 2 starts 90 s after turn 1 ended, same prefix, under the 1 h TTL: the
            // cache should have hit.
            turn(
                t0 + Duration::seconds(91),
                1_000,
                same.clone(),
                Usage {
                    input: 5010,
                    output: 20,
                    ..Usage::default()
                },
            ),
            // Turn 3 starts 2 h after turn 2 ended: the cache expired.
            turn(
                t0 + Duration::seconds(91 + 7_201),
                1_000,
                same.clone(),
                Usage {
                    input: 5040,
                    output: 20,
                    ..Usage::default()
                },
            ),
            // Turn 4 hits.
            turn(
                t0 + Duration::seconds(91 + 7_201 + 10),
                1_000,
                same,
                Usage {
                    input: 5,
                    cache_read: 5040,
                    output: 20,
                    ..Usage::default()
                },
            ),
            // Turn 5 has a new prefix: a cold resume, whatever the gap.
            turn(
                t0 + Duration::seconds(91 + 7_201 + 20),
                1_000,
                prefix("b"),
                Usage {
                    input: 5100,
                    output: 20,
                    ..Usage::default()
                },
            ),
        ]
    });

    let out = env.fusor().args(["stats", &id, "--json"]).output().unwrap();
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let v = json_out(&out.stdout);
    assert_eq!(
        v["unexpected_misses"],
        json!([{"turn": 2, "gap_secs": 90, "ttl": "1h"}]),
        "{v:#}"
    );
    assert_eq!(v["cold_resumes"]["count"], 2, "{v:#}");
    assert_eq!(
        v["cold_resumes"]["turns"],
        json!([
            {"turn": 3, "gap_secs": 7200, "ttl": "1h", "prefix_changed": false},
            {"turn": 5, "gap_secs": 9, "ttl": "1h", "prefix_changed": true}
        ]),
        "{v:#}"
    );

    let text = env.fusor().args(["stats", &id]).output().unwrap();
    let text = String::from_utf8_lossy(&text.stdout);
    assert!(text.contains("unexpected cache miss"), "{text}");
    assert!(text.contains("7200"), "{text}");
}

fn stats_text_of(env: &Env, id: &str) -> String {
    let out = env.fusor().args(["stats", id]).output().unwrap();
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    String::from_utf8(out.stdout).unwrap()
}

#[test]
fn critic_attempts_are_separate_on_a_shared_model_even_across_a_payer_change() {
    use fusor_protocol::critic::{Depth, Limits, Outcome, Request, RoundKey, Work};
    use fusor_protocol::{Access, Billing};

    let env = Env::new();
    let astra = ModelRef {
        provider: ProviderId::OpenAi,
        model: "gpt-6.3-astra".into(),
    };
    let key = astra.to_string();
    let id = write_log_on(&env, astra.clone(), |ts| {
        let mut log = vec![turn_on(
            &astra.model,
            CacheTier::H12,
            ts,
            1,
            prefix("a"),
            Usage {
                input: 1000,
                ..Usage::default()
            },
        )];
        for (attempt, paid, input) in [(1, true, 10), (2, true, 30), (1, false, 25), (2, false, 5)]
        {
            let request = log.len() as u64 + 1;
            log.push((
                ts,
                LogEvent::CriticRequested {
                    request: Box::new(Request {
                        key: RoundKey {
                            lead_session: "lead".into(),
                            work: Work::Request {
                                seq: if paid { 1 } else { 9 },
                                block: 0,
                            },
                            round: 1,
                        },
                        attempt,
                        depth: Depth::Diff,
                        revision: None,
                        limits: Limits::default(),
                        context_percent: 75,
                        window: 128_000,
                        effort: Effort::High,
                        model: astra.clone(),
                        route: "openai".into(),
                        access: if paid { Access::Metered } else { Access::Plan },
                        omissions: String::new(),
                        partial: false,
                        instructions: prefix("b"),
                        message: prefix("c"),
                        content_sha256: "c".repeat(64),
                        evidence_sha256: "d".repeat(64),
                        checks: Default::default(),
                    }),
                },
            ));
            let receipt = LogEvent::CriticFinished {
                request,
                usage: Some(Usage {
                    input,
                    ..Usage::default()
                }),
                cost_usd: paid.then(|| Decimal::new(if attempt == 1 { 1 } else { 3 }, 2)),
                billing: (!paid).then_some(Billing::Plan),
                duration_ms: 10,
                outcome: if attempt == 1 {
                    Outcome::Failure("dropped".into())
                } else {
                    Outcome::Findings(vec![])
                },
                closed: attempt == 2,
            };
            log.push((ts, receipt.clone()));
            log.push((ts, receipt));
        }
        log
    });
    let output = env.fusor().args(["stats", &id, "--json"]).output().unwrap();
    let report = json_out(&output.stdout);
    assert_eq!(report["turns"], 1);
    assert_eq!(report["models"][&key]["input"], 1040);
    assert_eq!(report["total"]["cost_usd"], "0.041");
    assert_eq!(report["providers"]["openai"], report["total"]);
    assert_eq!(report["critic_models"][&key]["cost_usd"], "0.04");
    assert_eq!(report["critic_models"][&key]["input"], 40);
    assert_eq!(report["plan_models"][&key]["input"], 30);
    assert_eq!(report["critic_plan_models"][&key]["turns"], 1);
    assert_eq!(report["critic_plan_models"][&key]["failed_attempts"], 1);
    assert!(report["critic_plan_models"][&key].get("cost_usd").is_none());
    assert_eq!(report["unexpected_misses"], json!([]));
    let text = stats_text_of(&env, &id);
    assert!(
        text.contains("critic openai:gpt-6.3-astra $0.04 metered"),
        "{text}"
    );
    assert!(
        text.contains("critic openai:gpt-6.3-astra on your ChatGPT plan"),
        "{text}"
    );
}

fn assert_cache_writes(text: &str, tiers: &[&str], rows: &[(&str, &[&str])]) {
    let header = text.lines().find(|l| l.starts_with("model")).unwrap();
    let headings = tiers
        .iter()
        .map(|t| format!("write {t}"))
        .collect::<Vec<_>>();
    assert_eq!(
        header.split_whitespace().collect::<Vec<_>>().join(" "),
        format!(
            "model input {} cache read output cost (USD)",
            headings.join(" ")
        ),
        "{text}"
    );
    // Use the column boundaries so a blank in one tier cannot stand for a zero in another.
    let start = header.find("input").unwrap() + "input".len();
    for &(name, expected) in rows {
        let row = text.lines().find(|l| l.starts_with(name)).unwrap();
        let mut left = start;
        let mut cells = Vec::new();
        for heading in &headings {
            let right = header.find(heading).unwrap() + heading.len();
            cells.push(row[left..right].trim_start());
            left = right;
        }
        assert_eq!(cells, expected, "{name}: {text}");
    }
    let mut lines = text.lines().skip_while(|l| !l.starts_with("total"));
    assert!(lines.nth(1).unwrap().starts_with("Prices "), "{text}");
}

/// A lead resumed on OpenAI and then OpenRouter, switching upstreams within OpenRouter.
fn three_provider_log(env: &Env) -> String {
    use CacheTier::{Auto, H1, H12, M5, M30};
    write_log(env, |t| {
        let resume = |provider, model: &str| {
            (
                t,
                LogEvent::SessionResumed {
                    model: ModelRef {
                        provider,
                        model: model.into(),
                    },
                    fusor_version: "0.0.1".into(),
                },
            )
        };
        let writes = |model, tier, tokens| {
            let mut usage = Usage::with_write(tier, tokens);
            usage.cache_read = 1;
            turn_on(model, tier, t, 0, prefix("a"), usage)
        };
        vec![
            writes("claude-opus-5-5", M5, 2),
            writes("claude-opus-5-5", H1, 3),
            resume(ProviderId::OpenAi, "gpt-6-luna"),
            writes("gpt-6-luna", M30, 5),
            writes("gpt-6-luna", H12, 7),
            resume(ProviderId::OpenRouter, "anthropic/claude-opus-5.5"),
            writes("anthropic/claude-opus-5.5", H1, 11),
            writes("~openai/gpt-6-luna", M30, 13),
            // Legacy 1h and current writes belong in the same auto bucket.
            writes("google/gemini-3-pro", H1, 17),
            writes("google/gemini-3-pro", Auto, 19),
        ]
    })
}

#[test]
fn stats_heads_each_write_column_with_the_tier_name() {
    let env = Env::new();
    let text = stats_text_of(&env, &three_provider_log(&env));
    assert_cache_writes(&text, &["5m", "1h", "30m", "12h", "auto"], &[]);
    assert!(!text.contains("unexpected tier"), "{text}");
}

#[test]
fn a_model_outside_a_tiers_family_shows_a_blank_cell() {
    let env = Env::new();
    let text = stats_text_of(&env, &three_provider_log(&env));
    assert_cache_writes(
        &text,
        &["5m", "1h", "30m", "12h", "auto"],
        &[
            ("anthropic:claude-opus-5-5", &["2", "3", "", "", ""]),
            ("openai:gpt-6-luna", &["", "", "5", "7", ""]),
            ("openrouter:anthropic/", &["0", "11", "", "", ""]),
            ("openrouter:~openai/", &["", "", "13", "0", ""]),
            ("openrouter:google/", &["", "", "", "", "36"]),
        ],
    );
}

#[test]
fn a_total_across_three_providers_sums_every_tier() {
    let env = Env::new();
    let id = three_provider_log(&env);
    let text = stats_text_of(&env, &id);
    assert_cache_writes(
        &text,
        &["5m", "1h", "30m", "12h", "auto"],
        &[
            ("  subtotal anthropic", &["2", "3", "", "", ""]),
            ("  subtotal openai", &["", "", "5", "7", ""]),
            ("  subtotal openrouter", &["0", "11", "13", "0", "36"]),
            ("total", &["2", "14", "18", "7", "36"]),
        ],
    );
    assert_eq!(stats_of(&env, &id)["total"]["cost_usd"], "0.008");
}

#[test]
fn a_subtotal_is_blank_for_tiers_none_of_its_models_have() {
    let env = Env::new();
    let luna = ModelRef {
        provider: ProviderId::OpenAi,
        model: "gpt-6-luna".into(),
    };
    let id = write_log_on(&env, luna, |t| {
        let write =
            |model, tier| turn_on(model, tier, t, 0, prefix("a"), Usage::with_write(tier, 5));
        vec![
            write("gpt-6-luna", CacheTier::M30),
            write("gpt-5.5", CacheTier::Auto),
            (
                t,
                LogEvent::SessionResumed {
                    model: ModelRef {
                        provider: ProviderId::OpenRouter,
                        model: "anthropic/claude-opus-5.5".into(),
                    },
                    fusor_version: "0.0.1".into(),
                },
            ),
            write("anthropic/claude-opus-5.5", CacheTier::H1),
            // This upstream supports 30m even though it made no writes.
            priced(t, "openai/gpt-6-luna", "0.002"),
        ]
    });
    assert_cache_writes(
        &stats_text_of(&env, &id),
        &["1h", "30m", "auto"],
        &[
            ("  subtotal openai", &["", "5", "5"]),
            ("  subtotal openrouter", &["5", "0", ""]),
            ("total", &["5", "5", "5"]),
        ],
    );
}

#[test]
fn the_old_json_keys_keep_their_sums_on_models_subtotals_and_total() {
    let env = Env::new();
    let v = stats_of(&env, &three_provider_log(&env));
    let check = |t: &Value, writes: Value, short: u64, long: u64| {
        assert_eq!(t["cache_writes"], writes, "{t}");
        assert_eq!(t["cache_write_5m"], short, "{t}");
        assert_eq!(t["cache_write_1h"], long, "{t}");
    };
    let models = &v["models"];
    let providers = &v["providers"];
    for t in [
        &models["anthropic:claude-opus-5-5"],
        &providers["anthropic"],
    ] {
        check(t, json!({"5m":2,"1h":3}), 2, 3);
    }
    for t in [&models["openai:gpt-6-luna"], &providers["openai"]] {
        check(t, json!({"30m":5,"12h":7}), 5, 7);
    }
    check(
        &models["openrouter:anthropic/claude-opus-5.5"],
        json!({"1h":11}),
        0,
        11,
    );
    check(
        &models["openrouter:~openai/gpt-6-luna"],
        json!({"30m":13}),
        13,
        0,
    );
    check(
        &models["openrouter:google/gemini-3-pro"],
        json!({"auto":36}),
        36,
        0,
    );
    check(
        &providers["openrouter"],
        json!({"1h":11,"30m":13,"auto":36}),
        49,
        11,
    );
    check(
        &v["total"],
        json!({"5m":2,"1h":14,"30m":18,"12h":7,"auto":36}),
        56,
        21,
    );
}

#[test]
fn an_old_openai_session_is_shown_under_30m_and_12h() {
    let env = Env::new();
    let luna = ModelRef {
        provider: ProviderId::OpenAi,
        model: "gpt-6-luna".into(),
    };
    let id = write_log_on(&env, luna, |t| {
        vec![
            priced(t, "gpt-6-luna", "0.010"),
            failed(t + Duration::seconds(1), 0),
            priced(t + Duration::seconds(7201), "gpt-6-luna", "0.003"),
        ]
    });
    // Replay actual old request and usage fields, including a billed failure.
    let mut log = env.log();
    let mut lines = String::new();
    for record in &mut log {
        let e = &mut record["event"];
        for field in ["meta", "request"] {
            if let Some(obj) = e[field].as_object_mut() {
                obj.remove("cache_intent");
                obj.remove("cache_tier");
                obj.insert("cache_ttl".into(), json!("1h"));
            }
        }
        if let Some(u) = e["usage"].as_object_mut() {
            u.remove("cache_writes");
            u.insert("cache_write_5m".into(), json!(10));
            u.insert("cache_write_1h".into(), json!(20));
        }
        lines.push_str(&record.to_string());
        lines.push('\n');
    }
    fs::write(env.lead_dir().join("log.jsonl"), lines).unwrap();
    let text = stats_text_of(&env, &id);
    assert_cache_writes(
        &text,
        &["30m", "12h"],
        &[("openai:gpt-6-luna", &["30", "60"])],
    );
    assert!(!text.contains("unexpected tier"), "{text}");
    let v = stats_of(&env, &id);
    assert_eq!(v["total"]["cache_writes"], json!({"30m":30,"12h":60}));
    assert_eq!(
        v["unexpected_misses"],
        json!([{"turn":2,"gap_secs":7200,"ttl":"12h"}])
    );
    assert_eq!(
        decimal(&v["total"]["cost_usd"]),
        Decimal::from_str("0.01300625").unwrap()
    );
}

#[test]
fn a_tier_with_no_stated_lifetime_gets_no_expected_miss_claim() {
    let env = Env::new();
    let router = ModelRef {
        provider: ProviderId::OpenRouter,
        model: "openai/gpt-6-luna".into(),
    };
    let id = write_log_on(&env, router, |t| {
        let miss = |s, tier, tag| {
            turn_on(
                "google/gemini-3-pro",
                tier,
                t + Duration::seconds(s),
                0,
                prefix(tag),
                Usage::default(),
            )
        };
        vec![
            priced(t, "openai/gpt-6-luna", "0.001"),
            miss(3600, CacheTier::Auto, "a"),
            miss(7200, CacheTier::H1, "b"),
        ]
    });
    let v = stats_of(&env, &id);
    assert_eq!(v["cold_resumes"]["count"], 1);
    assert_eq!(
        v["cold_resumes"]["turns"],
        json!([{"turn":3,"gap_secs":3600,"ttl":null,"prefix_changed":true}])
    );
    assert_eq!(
        v["unexpected_misses"],
        json!([{"turn":2,"gap_secs":3600,"ttl":null}])
    );
    let text = stats_text_of(&env, &id);
    assert_eq!(
        text.matches("provider does not state a lifetime").count(),
        1,
        "{text}"
    );
    assert!(
        text.contains("turn 3: gap 3600 s, TTL not stated, prefix changed"),
        "{text}"
    );
    assert!(!text.contains("inside the"), "{text}");
}

#[test]
fn a_changed_prefix_on_a_single_tier_model_is_a_cold_resume() {
    let env = Env::new();
    let model = ModelRef {
        provider: ProviderId::OpenAi,
        model: "gpt-5.5".into(),
    };
    let id = write_log_on(&env, model, |t| {
        let turn = |at, tag| {
            turn_on(
                "gpt-5.5",
                CacheTier::Auto,
                at,
                0,
                prefix(tag),
                Usage::default(),
            )
        };
        vec![turn(t, "a"), turn(t + Duration::seconds(1), "b")]
    });
    let v = stats_of(&env, &id);
    assert_eq!(
        v["cold_resumes"]["turns"],
        json!([{"turn":2,"gap_secs":1,"ttl":null,"prefix_changed":true}])
    );
    assert_eq!(v["unexpected_misses"], json!([]));
    let text = stats_text_of(&env, &id);
    assert!(
        text.contains("turn 2: gap 1 s, TTL not stated, prefix changed"),
        "{text}"
    );
}

#[test]
fn an_unexpected_tier_in_a_log_is_named_once() {
    let env = Env::new();
    let lead = one_task_fixture(&env, "claude-opus-5-5", &[(1, "0.002")], vec![], |_| vec![]);
    let child = env.child_dirs().pop().unwrap();
    let child_id = child.file_name().unwrap().to_str().unwrap();
    let meta: SessionMeta =
        serde_json::from_slice(&fs::read(child.join("meta.json")).unwrap()).unwrap();
    let usage = Usage::with_write(CacheTier::M30, 100);
    let mut failed = failed(meta.created_at, 0);
    if let LogEvent::ProviderError { usage: u, .. } = &mut failed.1 {
        *u = Some(usage);
    }
    write_records(
        &env,
        child_id,
        &meta,
        vec![
            failed,
            turn_on(
                &meta.model.model,
                CacheTier::H1,
                meta.created_at,
                0,
                prefix("a"),
                usage,
            ),
        ],
    );
    let text = stats_text_of(&env, &lead);
    let warnings: Vec<_> = text
        .lines()
        .filter(|line| line.contains("unexpected tier"))
        .collect();
    assert_eq!(warnings.len(), 1, "{text}");
    assert!(warnings[0].contains(child_id), "{text}");
    assert_cache_writes(
        &text,
        &["30m"],
        &[
            ("anthropic:claude-haiku-5-5", &["200"]),
            ("  subtotal anthropic", &["200"]),
            ("total", &["200"]),
        ],
    );
    let v = stats_of(&env, &lead);
    assert_eq!(v["total"]["cache_writes"], json!({"30m":200}));
    // The completed turn keeps its logged cost. Only the failed attempt is priced
    // at the highest write rate (100 tokens at $0.20 per million).
    assert_eq!(v["total"]["cost_usd"], "0.00102");
}

#[test]
fn a_write_under_a_tier_outside_the_family_is_still_shown() {
    let env = Env::new();
    let id = write_log(&env, |t| {
        vec![
            turn(t, 0, prefix("a"), Usage::with_write(CacheTier::M30, 100)),
            turn_on(
                "claude-haiku-5-5",
                CacheTier::H1,
                t,
                0,
                prefix("a"),
                Usage::with_write(CacheTier::H1, 20),
            ),
        ]
    });
    assert_cache_writes(
        &stats_text_of(&env, &id),
        &["1h", "30m"],
        &[
            ("anthropic:claude-opus-5-5", &["0", "100"]),
            ("anthropic:claude-haiku-5-5", &["20", ""]),
            ("  subtotal anthropic", &["20", "100"]),
            ("total", &["20", "100"]),
        ],
    );
}

#[test]
fn openai_cache_writes_are_shown_and_totalled() {
    let env = Env::new();
    let luna = ModelRef {
        provider: ProviderId::OpenAi,
        model: "gpt-6-luna".into(),
    };
    let id = write_log_on(&env, luna, |t| {
        let mut usage = Usage::with_write(CacheTier::M30, 17);
        usage.cache_writes.add(CacheTier::H12, 42);
        vec![turn_on(
            "gpt-6-luna",
            CacheTier::H12,
            t,
            100,
            prefix("a"),
            usage,
        )]
    });
    let out = env.fusor().args(["stats", &id]).output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert_cache_writes(
        &text,
        &["30m", "12h"],
        &[
            ("openai:gpt-6-luna", &["17", "42"]),
            ("  subtotal openai", &["17", "42"]),
            ("total", &["17", "42"]),
        ],
    );
    let v = stats_of(&env, &id);
    assert_eq!(v["total"]["cache_write_5m"], 17);
    assert_eq!(v["total"]["cache_write_1h"], 42);
}

#[test]
fn a_session_with_no_writes_shows_no_write_columns() {
    let env = Env::new();
    let id = write_log(&env, |t| vec![priced(t, "claude-opus-5-5", "0.003")]);
    let out = env.fusor().args(["stats", &id]).output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        !text.contains("write ") && !text.contains("anthropic: 5m / 1h"),
        "{text}"
    );
    let row = text.lines().find(|l| l.starts_with("anthropic:")).unwrap();
    assert_eq!(
        row.split_whitespace().collect::<Vec<_>>(),
        ["anthropic:claude-opus-5-5", "100", "0", "10", "0.003"]
    );
    let v = stats_of(&env, &id);
    for tally in [
        &v["models"]["anthropic:claude-opus-5-5"],
        &v["providers"]["anthropic"],
        &v["total"],
    ] {
        assert_eq!(tally["cache_writes"], json!({}));
    }
}

#[test]
fn openrouter_write_totals_count_all_upstreams() {
    let env = Env::new();
    let claude = ModelRef {
        provider: ProviderId::OpenRouter,
        model: "anthropic/claude-opus-5.5".into(),
    };
    let id = write_log_on(&env, claude, |t| {
        let turn = |model, tier, count| {
            turn_on(
                model,
                tier,
                t,
                100,
                prefix("a"),
                Usage::with_write(tier, count),
            )
        };
        vec![
            turn("anthropic/claude-opus-5.5", CacheTier::H1, 12),
            turn("openai/gpt-6-luna", CacheTier::H12, 24),
        ]
    });
    let out = env.fusor().args(["stats", &id]).output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert_cache_writes(
        &text,
        &["1h", "12h"],
        &[
            ("openrouter:anthropic/", &["12", ""]),
            ("openrouter:openai/", &["", "24"]),
            ("  subtotal openrouter", &["12", "24"]),
            ("total", &["12", "24"]),
        ],
    );
}

#[test]
fn stats_uses_provider_ttl_for_expected_misses() {
    // Plan 3, Ruling P4: a miss is expected only past the lifetime the request's provider
    // gives its tier. Luna keeps a short-tier prefix 30 minutes and a long-tier one 12
    // hours, where Anthropic's would have lapsed at 5 minutes and 1 hour.
    let env = Env::new();
    let luna = ModelRef {
        provider: ProviderId::OpenAi,
        model: "gpt-6-luna".into(),
    };
    let miss = Usage {
        input: 5000,
        output: 20,
        ..Usage::default()
    };
    let id = write_log_on(&env, luna, |t0| {
        let at = |s: i64| t0 + Duration::seconds(s);
        let short =
            |end, usage| turn_on("gpt-6-luna", CacheTier::M30, end, 1_000, prefix("a"), usage);
        let long =
            |end, usage| turn_on("gpt-6-luna", CacheTier::H12, end, 1_000, prefix("a"), usage);
        vec![
            short(
                at(1),
                Usage {
                    input: 10,
                    output: 20,
                    ..Usage::with_write(CacheTier::M30, 5000)
                },
            ),
            // Turn 2, 10 minutes later: inside the 30 minutes, so the cache should have hit.
            short(at(1 + 601), miss),
            // Turn 3, 40 minutes later: past them, a cold resume.
            short(at(1 + 601 + 2_401), miss),
            // Turn 4, 2 hours later on the long tier: inside its 12 hours.
            long(at(1 + 601 + 2_401 + 7_201), miss),
        ]
    });

    let out = env.fusor().args(["stats", &id, "--json"]).output().unwrap();
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let v = json_out(&out.stdout);
    assert_eq!(
        v["unexpected_misses"],
        json!([
            {"turn": 2, "gap_secs": 600, "ttl": "30m"},
            {"turn": 4, "gap_secs": 7200, "ttl": "12h"}
        ]),
        "{v:#}"
    );
    assert_eq!(
        v["cold_resumes"]["turns"],
        json!([{"turn": 3, "gap_secs": 2400, "ttl": "30m", "prefix_changed": false}]),
        "{v:#}"
    );
    let text = env.fusor().args(["stats", &id]).output().unwrap();
    let text = String::from_utf8_lossy(&text.stdout);
    assert!(text.contains("inside the 30m TTL"), "{text}");
    assert!(text.contains("gap 2400 s, TTL 30m"), "{text}");
}

#[test]
fn stats_survive_a_duration_too_large_to_subtract() {
    let env = Env::new();
    let id = write_log(&env, |t0| {
        let same = prefix("a");
        let u = Usage {
            input: 10,
            output: 20,
            ..Usage::default()
        };
        vec![
            turn(t0, 1_000, same.clone(), u),
            // A start time that cannot be computed: no miss is classified for it.
            turn(t0 + Duration::seconds(30), u64::MAX, same.clone(), u),
            // The next turn still measures its gap from the end of that one.
            turn(t0 + Duration::seconds(60), 1_000, same, u),
        ]
    });
    let out = env.fusor().args(["stats", &id, "--json"]).output().unwrap();
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let v = json_out(&out.stdout);
    assert_eq!(v["turns"], 3);
    assert_eq!(
        v["unexpected_misses"],
        json!([{"turn": 3, "gap_secs": 29, "ttl": "1h"}]),
        "{v:#}"
    );
    assert_eq!(v["cold_resumes"]["count"], 0, "{v:#}");
}

#[test]
fn stats_cost_that_overflows_is_unknown_not_a_panic() {
    let env = Env::new();
    let id = write_log(&env, |t0| {
        let u = Usage {
            input: 10,
            output: 20,
            ..Usage::default()
        };
        let mut a = turn(t0, 1_000, prefix("a"), u);
        let mut b = turn(t0 + Duration::seconds(30), 1_000, prefix("a"), u);
        for (_, e) in [&mut a, &mut b] {
            if let LogEvent::ModelTurn { cost_usd, .. } = e {
                *cost_usd = Decimal::MAX;
            }
        }
        vec![a, b]
    });
    let out = env.fusor().args(["stats", &id, "--json"]).output().unwrap();
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let v = json_out(&out.stdout);
    assert_eq!(v["turns"], 2, "{v:#}");
    assert_eq!(v["total"]["cost_usd"], Value::Null, "{v:#}");
    let text = env.fusor().args(["stats", &id]).output().unwrap();
    assert_eq!(text.status.code(), Some(0), "{text:?}");
}

#[test]
fn stats_of_an_unknown_session_fails() {
    let env = Env::new();
    let out = env.fusor().args(["stats", "last"]).output().unwrap();
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    let out = env.fusor().args(["stats", "not-a-uuid"]).output().unwrap();
    assert_eq!(out.status.code(), Some(2), "{out:?}");
}

fn prefix(tag: &str) -> BlobRef {
    BlobRef {
        sha256: tag.repeat(64),
        len: 100,
    }
}

/// A `ModelTurn` that ended at `ended` after `ms` milliseconds.
fn turn(ended: Timestamp, ms: u64, prefix: BlobRef, usage: Usage) -> (Timestamp, LogEvent) {
    turn_on("claude-opus-5-5", CacheTier::H1, ended, ms, prefix, usage)
}

/// [`turn`] on `model` with the cache tier `tier`.
fn turn_on(
    model: &str,
    tier: CacheTier,
    ended: Timestamp,
    ms: u64,
    prefix: BlobRef,
    usage: Usage,
) -> (Timestamp, LogEvent) {
    let event = LogEvent::ModelTurn {
        draft: None,
        model: model.into(),
        request: RequestMeta {
            effort: Effort::Medium,
            cache_intent: tier.intent(),
            cache_tier: tier,
            max_tokens: Some(64_000),
            prefix,
            message_count: 1,
        },
        message: Message {
            role: Role::Assistant,
            content: vec![ContentBlock::Text {
                text: "ok".into(),
                extra: Default::default(),
            }],
        },
        usage,
        cost_usd: Decimal::new(1, 3),
        stop: StopReason::ToolUse,
        duration_ms: ms,
        billing: None,
        compaction: None,
    };
    (ended, event)
}

/// Creates a session and replaces its log with `turns`, timestamped as given.
fn write_log(env: &Env, turns: impl FnOnce(Timestamp) -> Vec<(Timestamp, LogEvent)>) -> String {
    let opus = ModelRef {
        provider: ProviderId::Anthropic,
        model: "claude-opus-5-5".into(),
    };
    write_log_on(env, opus, turns)
}

/// [`write_log`] for a session on `model`.
fn write_log_on(
    env: &Env,
    model: ModelRef,
    turns: impl FnOnce(Timestamp) -> Vec<(Timestamp, LogEvent)>,
) -> String {
    let store = Arc::new(SessionStore::open(&env.fusor_dir()).unwrap());
    let t0: Timestamp = "2026-11-01T10:00:00Z".parse().unwrap();
    let meta = SessionMeta {
        created_at: t0,
        cwd: PathBuf::from("/tmp"),
        project_root: PathBuf::from("/tmp"),
        cache_tier: fusor_provider::cache::family(model.provider, &model.model)
            .resolve(CacheIntent::Long),
        model,
        effort: Effort::Medium,
        cache_intent: CacheIntent::Long,
        unattended: true,
        fusor_version: "0.0.1".into(),
        parent: None,
        role: fusor_protocol::AgentRole::Lead,
        approve_exec_config: false,
    };
    let (id, lock) = store.create_session(&meta).unwrap();
    drop(lock);
    let mut lines = String::new();
    let mut records = vec![(t0, LogEvent::SessionStarted { meta })];
    records.extend(turns(t0));
    // The old-style compaction fixtures predate links.
    let schema = if records
        .iter()
        .any(|(_, event)| matches!(event, LogEvent::CompactionStarted { model: None, .. }))
    {
        3
    } else {
        SCHEMA_VERSION
    };
    for (seq, (ts, event)) in records.into_iter().enumerate() {
        let record = LogRecord {
            seq: seq as u64,
            ts,
            schema,
            event,
        };
        lines.push_str(&serde_json::to_string(&record).unwrap());
        lines.push('\n');
    }
    let dir = env.fusor_dir().join("sessions").join(id.to_string());
    fs::write(dir.join("log.jsonl"), lines).unwrap();
    id.to_string()
}

// ---- delegated sessions (Task 21) ----

/// The meta of a session on `model`: a lead with no `parent`, else the sidekick attempt.
fn meta_for(model: &str, parent: Option<(&str, u32, u8)>, created_at: Timestamp) -> SessionMeta {
    SessionMeta {
        created_at,
        cwd: PathBuf::from("/tmp"),
        project_root: PathBuf::from("/tmp"),
        model: ModelRef {
            provider: ProviderId::Anthropic,
            model: model.into(),
        },
        effort: Effort::Medium,
        cache_intent: CacheIntent::Long,
        cache_tier: CacheTier::H1,
        unattended: true,
        fusor_version: "0.0.1".into(),
        parent: parent.map(|(s, t, a)| fusor_protocol::ParentRef {
            session: s.into(),
            task: fusor_protocol::task::TaskId(t),
            attempt: a,
        }),
        role: if parent.is_some() {
            fusor_protocol::AgentRole::Sidekick
        } else {
            fusor_protocol::AgentRole::Lead
        },
        approve_exec_config: false,
    }
}

/// A completed model turn on `model` that cost `cost`, ended at `ended`.
fn priced(ended: Timestamp, model: &str, cost: &str) -> (Timestamp, LogEvent) {
    let (ts, mut e) = turn(
        ended,
        1_000,
        prefix("a"),
        Usage {
            input: 100,
            output: 10,
            ..Usage::default()
        },
    );
    if let LogEvent::ModelTurn {
        cost_usd, model: m, ..
    } = &mut e
    {
        *cost_usd = Decimal::from_str(cost).unwrap();
        *m = model.into();
    }
    (ts, e)
}

/// Replaces the session's log with `SessionStarted` and `records`.
fn write_records(env: &Env, id: &str, meta: &SessionMeta, records: Vec<(Timestamp, LogEvent)>) {
    let mut all = vec![(
        meta.created_at,
        LogEvent::SessionStarted { meta: meta.clone() },
    )];
    all.extend(records);
    let mut lines = String::new();
    for (seq, (ts, event)) in all.into_iter().enumerate() {
        let r = LogRecord {
            seq: seq as u64,
            ts,
            schema: SCHEMA_VERSION,
            event,
        };
        lines.push_str(&serde_json::to_string(&r).unwrap());
        lines.push('\n');
    }
    let dir = env.fusor_dir().join("sessions").join(id);
    fs::write(dir.join("log.jsonl"), lines).unwrap();
}

/// Replaces the session's journal with `entries`, timestamped as given.
fn write_journal(env: &Env, id: &str, entries: Vec<(Timestamp, Value)>) {
    let mut lines = String::new();
    for (seq, (ts, entry)) in entries.into_iter().enumerate() {
        let r = json!({"seq": seq, "ts": ts, "schema": SCHEMA_VERSION, "entry": entry});
        lines.push_str(&r.to_string());
        lines.push('\n');
    }
    let dir = env.fusor_dir().join("sessions").join(id);
    fs::write(dir.join("journal.jsonl"), lines).unwrap();
}

const SHA: &str = "0123456789abcdef0123456789abcdef01234567";

fn add_step(n: u32) -> Value {
    json!({"type": "plan", "entry": {"op": "add", "step": format!("s{n}"), "text": format!("step {n}"), "security_sensitive": false}})
}

fn claimed(task: u32, step: u32) -> Value {
    json!({"type": "task_claimed", "task": format!("t{task}"),
        "envelope": {"task_id": format!("t{task}"), "base_sha": SHA, "plan_ref": {"step": format!("s{step}"), "version": 1}},
        "brief": {"kind": "edit", "goal": "g", "files": [], "constraints": [],
            "acceptance": [{"command": "true", "timeout_s": 30}], "may_edit_tests": false,
            "capabilities": {}, "budget": {"usd_cents": 100, "wall_clock_s": 600}}})
}

fn moved(task: u32, from: &str, to: &str, event: &str, attempt: u8) -> Value {
    json!({"type": "task_moved", "task": format!("t{task}"), "from": from, "to": to, "event": event, "attempt": attempt})
}

/// A lead with four plan steps, three delegated: t1 rejected once then merged, t2
/// cancelled, t3 failed into a takeover the lead abandoned. Each attempt is its own child
/// session, priced at the sidekick model.
fn delegated_fixture(env: &Env) -> String {
    let store = Arc::new(SessionStore::open(&env.fusor_dir()).unwrap());
    let t0: Timestamp = "2026-11-01T10:00:00Z".parse().unwrap();
    let at = |s: i64| t0 + Duration::seconds(s);
    let lead_meta = meta_for("claude-opus-5-5", None, t0);
    let (lead, lock) = store.create_session(&lead_meta).unwrap();
    let lead = lead.to_string();
    let child = |task: u32, attempt: u8, cost: &str, ended: i64| {
        let m = meta_for(
            "claude-haiku-5-5",
            Some((&lead, task, attempt)),
            at(ended - 5),
        );
        let (id, l) = store.create_child_session(&lock, &m).unwrap();
        drop(l);
        write_records(
            env,
            &id.to_string(),
            &m,
            vec![priced(at(ended), "claude-haiku-5-5", cost)],
        );
    };
    child(1, 1, "0.002", 20);
    child(1, 2, "0.003", 40);
    child(2, 1, "0.004", 60);
    child(3, 1, "0.005", 80);
    drop(lock);
    // The lead's second turn falls inside t3's takeover, which was abandoned.
    write_records(
        env,
        &lead,
        &lead_meta,
        vec![
            priced(at(10), "claude-opus-5-5", "0.010"),
            priced(at(95), "claude-opus-5-5", "0.020"),
        ],
    );
    write_journal(
        env,
        &lead,
        vec![
            (
                at(0),
                json!({"type": "session_init", "repo": "/tmp/repo", "harness_repo": "/tmp/h.git",
                    "integration_ref": format!("refs/fusor/integration/{lead}"), "base": SHA,
                    "branch": {"branch": "refs/heads/main"}, "attended": false, "land": "in_place",
                    "approve_exec_config": false, "policy_hashes": {}}),
            ),
            (at(1), add_step(1)),
            (at(1), add_step(2)),
            (at(1), add_step(3)),
            (at(1), add_step(4)),
            (at(2), claimed(1, 1)),
            (at(25), moved(1, "review", "queued", "Reject", 1)),
            (
                at(45),
                // `attempt` counts the attempts used: one reject, so the merge is at 1.
                moved(1, "merge_queue", "merged", "MergedGatesPass", 1),
            ),
            (at(50), claimed(2, 2)),
            (at(65), moved(2, "running", "cancelled", "Cancel", 1)),
            (at(70), claimed(3, 3)),
            (at(90), moved(3, "lead_decision", "takeover", "TakeOver", 1)),
            (
                at(100),
                moved(3, "takeover", "abandoned", "TakeoverCyclesExhausted", 1),
            ),
        ],
    );
    lead
}

#[test]
fn stats_sum_sidekick_sessions_and_report_wasted_spend() {
    let env = Env::new();
    let lead = delegated_fixture(&env);
    let out = env
        .fusor()
        .args(["stats", &lead, "--json"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let v = json_out(&out.stdout);
    let d = |s: &str| Decimal::from_str(s).unwrap();
    assert_eq!(v["session_id"], lead, "{v:#}");
    assert_eq!(v["total"]["cost_usd"], "0.044", "{v:#}");
    assert_eq!(
        decimal(&v["models"]["anthropic:claude-opus-5-5"]["cost_usd"]),
        d("0.030")
    );
    assert_eq!(
        decimal(&v["models"]["anthropic:claude-haiku-5-5"]["cost_usd"]),
        d("0.014")
    );
    assert_eq!(decimal(&v["sidekick_usd"]), d("0.014"), "{v:#}");
    // t1's rejected first attempt, t2's cancelled one, t3's abandoned one and the lead's
    // spend during t3's abandoned takeover.
    assert_eq!(decimal(&v["wasted_spend_usd"]), d("0.031"), "{v:#}");
    assert_eq!(v["delegation_share"], 0.75, "{v:#}");
    assert_eq!(v["lead_only_range_usd"], Value::Null);
    assert_eq!(v["turns"], 6, "{v:#}");

    let text = env.fusor().args(["stats", &lead]).output().unwrap();
    let text = String::from_utf8_lossy(&text.stdout);
    assert!(text.contains("claude-haiku-5-5"), "{text}");
    assert!(text.contains("Wasted spend: 0.031"), "{text}");
    assert!(text.contains("Sidekick spend: 0.014"), "{text}");
    assert!(!text.contains("Lead-only range"), "{text}");
}

#[test]
fn stats_count_router_overrides() {
    let env = Env::new();
    let lead = delegated_fixture(&env);
    // Without an override in the journal, the count is zero.
    let v = stats_of(&env, &lead);
    assert_eq!(v["router_overrides"], 0, "{v:#}");
    // Two of the three delegations overrode the router's advice.
    let path = env
        .fusor_dir()
        .join("sessions")
        .join(&lead)
        .join("journal.jsonl");
    let mut journal = fs::read_to_string(&path).unwrap();
    let seq = journal.lines().count();
    for (i, step) in ["s1", "s3"].iter().enumerate() {
        let r = json!({"seq": seq + i, "ts": "2026-11-01T10:02:00Z", "schema": SCHEMA_VERSION,
            "entry": {"type": "router_override", "step": step,
                "advice": "the brief touches src/auth/a.rs", "reason": "a rename"}});
        journal.push_str(&r.to_string());
        journal.push('\n');
    }
    fs::write(&path, journal).unwrap();
    let v = stats_of(&env, &lead);
    assert_eq!(v["router_overrides"], 2, "{v:#}");
    assert_eq!(v["delegation_share"], 0.75, "{v:#}");
    let text = env.fusor().args(["stats", &lead]).output().unwrap();
    let text = String::from_utf8_lossy(&text.stdout);
    assert!(text.contains("Plan steps delegated: 75%"), "{text}");
    assert!(text.contains("Routing overrides: 2"), "{text}");
}

/// A delegated lead on `lead_model` with one plan step and task t1, whose journal is
/// `moves` after its claim and whose log adds `lead` to `SessionStarted`; one child session
/// per `(attempt, cost)` in `children`, each ending at `at(20 * attempt)`.
fn one_task_fixture(
    env: &Env,
    lead_model: &str,
    children: &[(u8, &str)],
    moves: Vec<(i64, Value)>,
    lead: impl FnOnce(&dyn Fn(i64) -> Timestamp) -> Vec<(Timestamp, LogEvent)>,
) -> String {
    let store = Arc::new(SessionStore::open(&env.fusor_dir()).unwrap());
    let t0: Timestamp = "2026-11-01T10:00:00Z".parse().unwrap();
    let at = move |s: i64| t0 + Duration::seconds(s);
    let lead_meta = meta_for(lead_model, None, t0);
    let (id, lock) = store.create_session(&lead_meta).unwrap();
    let id = id.to_string();
    for &(attempt, cost) in children {
        let ended = 20 * i64::from(attempt);
        let m = meta_for("claude-haiku-5-5", Some((&id, 1, attempt)), at(ended - 5));
        let (c, l) = store.create_child_session(&lock, &m).unwrap();
        drop(l);
        write_records(
            env,
            &c.to_string(),
            &m,
            vec![priced(at(ended), "claude-haiku-5-5", cost)],
        );
    }
    drop(lock);
    write_records(env, &id, &lead_meta, lead(&at));
    let mut journal = vec![
        (
            at(0),
            json!({"type": "session_init", "repo": "/tmp/repo", "harness_repo": "/tmp/h.git",
                "integration_ref": format!("refs/fusor/integration/{id}"), "base": SHA,
                "branch": {"branch": "refs/heads/main"}, "attended": false, "land": "in_place",
                "approve_exec_config": false, "policy_hashes": {}}),
        ),
        (at(1), add_step(1)),
        (at(2), claimed(1, 1)),
    ];
    journal.extend(moves.into_iter().map(|(t, e)| (at(t), e)));
    write_journal(env, &id, journal);
    id
}

fn stats_of(env: &Env, id: &str) -> Value {
    let out = env.fusor().args(["stats", id, "--json"]).output().unwrap();
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    json_out(&out.stdout)
}

#[test]
fn stats_last_failed_attempt_before_a_takeover_is_wasted() {
    // PR #57 G4: both attempts fail their gates, the second into Takeover, and the lead's
    // takeover merges: neither sidekick attempt's spend was kept.
    let env = Env::new();
    let id = one_task_fixture(
        &env,
        "claude-opus-5-5",
        &[(1, "0.002"), (2, "0.003")],
        vec![
            (25, moved(1, "gates", "running", "GatesFailed", 1)),
            (45, moved(1, "gates", "takeover", "GatesFailed", 2)),
            (
                60,
                moved(1, "takeover", "takeover_gates", "TakeoverDone", 2),
            ),
            (
                70,
                moved(1, "takeover_gates", "merge_queue", "GatesPassed", 2),
            ),
            (80, moved(1, "merge_queue", "merged", "MergedGatesPass", 2)),
        ],
        |_| vec![],
    );
    let v = stats_of(&env, &id);
    assert_eq!(v["wasted_spend_usd"], "0.005", "{v:#}");
}

#[test]
fn stats_a_restarted_attempt_is_wasted() {
    // Two sessions of t1's first attempt (a crash restarted it), then a merge with no
    // attempt used: only the replaced session's spend was not kept.
    let env = Env::new();
    let id = one_task_fixture(
        &env,
        "claude-opus-5-5",
        &[(1, "0.002"), (1, "0.003")],
        vec![(80, moved(1, "merge_queue", "merged", "MergedGatesPass", 0))],
        |_| vec![],
    );
    let v = stats_of(&env, &id);
    assert_eq!(v["wasted_spend_usd"], "0.002", "{v:#}");
}

#[test]
fn a_failed_attempt_after_a_model_switch_is_priced_at_the_switched_model() {
    let env = Env::new();
    // The lead switched to Sonnet during a takeover. Its first request failed
    // before any completed turn could name the new model.
    let failed = LogEvent::ProviderError {
        class: fusor_protocol::ErrorClass::Dropped,
        attempt: 1,
        model: Some(ModelRef {
            provider: ProviderId::Anthropic,
            model: "claude-sonnet-5-5".into(),
        }),
        usage: Some(Usage {
            input: 1_000,
            ..Usage::default()
        }),
        message: None,
        billing: None,
        compaction: None,
    };
    let id = one_task_fixture(
        &env,
        "claude-opus-5-5",
        &[],
        vec![
            (25, moved(1, "gates", "takeover", "GatesFailed", 1)),
            (90, moved(1, "takeover", "abandoned", "GiveUp", 1)),
        ],
        |at| vec![(at(50), failed)],
    );
    let v = stats_of(&env, &id);
    // 1,000 input tokens at Sonnet's $2 per million.
    assert_eq!(decimal(&v["total"]["cost_usd"]), Decimal::new(2, 3));
    assert_eq!(v["models"]["anthropic:claude-sonnet-5-5"]["input"], 1_000);
    assert_eq!(v["wasted_spend_usd"], v["total"]["cost_usd"]);
}

#[test]
fn stats_billed_failed_requests_in_an_abandoned_takeover_are_wasted() {
    // PR #57 G5: a failed lead request billed during a takeover the lead abandons is wasted
    // spend, priced at the lead's model as the totals price it; at a model with no price the
    // figure is unknown, never smaller.
    let failed = |ts: Timestamp| {
        (
            ts,
            LogEvent::ProviderError {
                class: fusor_protocol::ErrorClass::Overloaded,
                attempt: 1,
                model: None,
                usage: Some(Usage {
                    input: 1_000,
                    ..Usage::default()
                }),
                message: None,
                billing: None,
                compaction: None,
            },
        )
    };
    let moves = || {
        vec![
            (25, moved(1, "gates", "takeover", "GatesFailed", 1)),
            (90, moved(1, "takeover", "abandoned", "GiveUp", 1)),
        ]
    };
    let env = Env::new();
    let id = one_task_fixture(&env, "claude-opus-5-5", &[(1, "0.002")], moves(), |at| {
        vec![failed(at(50))]
    });
    let v = stats_of(&env, &id);
    // The attempt's 0.002 and 1,000 opus input tokens at $4 per million.
    assert_eq!(v["wasted_spend_usd"], "0.006", "{v:#}");

    let env = Env::new();
    let id = one_task_fixture(&env, "claude-unpriced-9", &[(1, "0.002")], moves(), |at| {
        vec![failed(at(50))]
    });
    let v = stats_of(&env, &id);
    assert_eq!(v["wasted_spend_usd"], Value::Null, "{v:#}");
}

#[test]
fn stats_unreadable_attempt_makes_wasted_spend_unknown() {
    // PR #57 G2: a sidekick session whose log cannot be read may be wasted spend (here t2's
    // cancelled attempt), so the wasted figure is unknown, as the total is, never smaller.
    let env = Env::new();
    let lead = delegated_fixture(&env);
    let t2 = env
        .metas()
        .into_iter()
        .find(|(_, m)| m["parent"]["task"] == "t2")
        .map(|(d, _)| d)
        .expect("t2's session");
    fs::write(t2.join("log.jsonl"), "not json\nnot json either\n").unwrap();
    let out = env
        .fusor()
        .args(["stats", &lead, "--json"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let v = json_out(&out.stdout);
    assert_eq!(v["total"]["cost_usd"], Value::Null, "{v:#}");
    assert_eq!(v["wasted_spend_usd"], Value::Null, "{v:#}");
}

#[test]
fn stats_unreadable_possible_child_makes_spend_unknown() {
    // Carried item 4: an unreadable session made before the lead cannot be its child and
    // changes nothing; one made after it may be, so the sum is unknown rather than short.
    let env = Env::new();
    let store = SessionStore::open(&env.fusor_dir()).unwrap();
    let t0: Timestamp = "2026-11-01T09:00:00Z".parse().unwrap();
    let (older, l) = store
        .create_session(&meta_for("claude-opus-5-5", None, t0))
        .unwrap();
    drop(l);
    let lead = delegated_fixture(&env);
    let meta = |id: &str| env.fusor_dir().join("sessions").join(id).join("meta.json");
    fs::write(meta(&older.to_string()), "not json").unwrap();
    let out = env
        .fusor()
        .args(["stats", &lead, "--json"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let v = json_out(&out.stdout);
    assert_eq!(
        decimal(&v["total"]["cost_usd"]),
        Decimal::from_str("0.044").unwrap()
    );
    assert_eq!(v["unreadable_sessions"], json!([]), "{v:#}");

    let (newer, l) = store
        .create_session(&meta_for("claude-opus-5-5", None, t0))
        .unwrap();
    drop(l);
    fs::write(meta(&newer.to_string()), "not json").unwrap();
    let out = env
        .fusor()
        .args(["stats", &lead, "--json"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let v = json_out(&out.stdout);
    assert_eq!(v["total"]["cost_usd"], Value::Null, "{v:#}");
    assert_eq!(v["sidekick_usd"], Value::Null, "{v:#}");
    assert_eq!(
        v["unreadable_sessions"],
        json!([newer.to_string()]),
        "{v:#}"
    );
}

#[test]
fn stats_default_session_is_the_lead() {
    let env = Env::git(&[("a.txt", "broken\n"), ("check.sh", "grep -q fixed a.txt\n")]);
    env.permissions(&["Bash(sh check.sh)"], &[]);
    let u = usage(10, 0, 0, 5);
    let brief = json!({
        "kind": "edit", "goal": "fix a.txt", "files": ["a.txt"], "constraints": [],
        "acceptance": [{"command": "sh check.sh", "timeout_s": 60}], "may_edit_tests": false,
        "capabilities": {}, "budget": {"usd_cents": 100, "wall_clock_s": 600},
    });
    env.script(vec![
        (
            "claude-opus-5-5",
            vec![
                tool_call("p1", "Plan", json!({"action": "add", "text": "fix"}), u).into(),
                tool_call(
                    "d1",
                    "Delegate",
                    json!({"action": "start", "step": "s1", "brief": brief}),
                    u,
                )
                .into(),
                end_turn("waiting", u).into(),
                tool_call(
                    "a1",
                    "TaskReview",
                    json!({"action": "accept", "task": "t1"}),
                    u,
                )
                .into(),
                end_turn("done", u).into(),
            ],
        ),
        (
            "claude-haiku-5-5",
            vec![
                tool_call("r0", "Read", json!({"file_path": "a.txt"}), u).into(),
                tool_call(
                    "w1",
                    "Write",
                    json!({"file_path": "a.txt", "content": "fixed\n"}),
                    u,
                )
                .into(),
                tool_call(
                    "r1",
                    "Report",
                    json!({"claimed_status": "done", "findings": [], "open_questions": [], "notes": "ok"}),
                    u,
                )
                .into(),
            ],
        ),
    ]);
    let run = env
        .fusor()
        .args(["-p", "fix a.txt", "--land", "in-place", "--trust"])
        .output()
        .unwrap();
    assert_eq!(run.status.code(), Some(0), "{run:?}");
    assert!(!env.child_dirs().is_empty(), "the run delegated");
    let lead = env.lead_dir();
    let out = env
        .fusor()
        .args(["stats", "last", "--json"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let v = json_out(&out.stdout);
    assert_eq!(
        v["session_id"],
        lead.file_name().unwrap().to_str().unwrap(),
        "{v:#}"
    );
    assert!(v["sidekick_usd"].is_string(), "{v:#}");
}

/// An Anthropic lead with one OpenAI sidekick session, both using both tiers.
fn mixed_provider_log(env: &Env) -> String {
    let store = Arc::new(SessionStore::open(&env.fusor_dir()).unwrap());
    let t0: Timestamp = "2026-11-01T10:00:00Z".parse().unwrap();
    let at = |s: i64| t0 + Duration::seconds(s);
    let lead_meta = meta_for("claude-opus-5-5", None, t0);
    let (lead, lock) = store.create_session(&lead_meta).unwrap();
    let lead = lead.to_string();
    let mut m = meta_for("gpt-6-luna", Some((&lead, 1, 1)), at(5));
    m.model.provider = ProviderId::OpenAi;
    m.cache_tier = CacheTier::H12;
    let (child, l) = store.create_child_session(&lock, &m).unwrap();
    drop(l);
    let mut luna = Usage::with_write(CacheTier::M30, 23);
    luna.cache_writes.add(CacheTier::H12, 12_000);
    write_records(
        env,
        &child.to_string(),
        &m,
        vec![
            turn_on("gpt-6-luna", CacheTier::M30, at(10), 100, prefix("a"), luna),
            priced(at(12), "gpt-6-luna", "0.002"),
        ],
    );
    drop(lock);
    let mut opus = priced(at(20), "claude-opus-5-5", "0.010");
    if let LogEvent::ModelTurn { usage, .. } = &mut opus.1 {
        usage.cache_writes.add(CacheTier::M5, 1_234_567);
        usage.cache_writes.add(CacheTier::H1, 8_000);
    }
    write_records(env, &lead, &lead_meta, vec![opus]);
    lead
}

#[test]
fn a_four_tier_table_fits_in_120_columns() {
    let env = Env::new();
    let text = stats_text_of(&env, &mixed_provider_log(&env));
    let mut table = text.lines().skip_while(|l| !l.starts_with("model"));
    let header = table.next().unwrap();
    assert!(
        header.contains("write 5m write 1h write 30m write 12h"),
        "{text}"
    );
    assert!(header.len() <= 120, "{} columns: {text}", header.len());
    for row in table.take_while(|l| !l.starts_with("Prices ")) {
        assert_eq!(row.len(), header.len(), "{text}");
    }
}

#[test]
fn a_write_column_expands_to_fit_its_total() {
    let env = Env::new();
    let id = write_log(&env, |t| {
        let usage = Usage::with_write(CacheTier::H1, 500_000_000_000);
        vec![
            turn(t, 0, prefix("a"), usage),
            turn(t, 0, prefix("a"), usage),
        ]
    });
    let text = stats_text_of(&env, &id);
    assert_cache_writes(&text, &["1h"], &[("total", &["1000000000000"])]);
    let header = text.lines().find(|l| l.starts_with("model")).unwrap();
    assert!(header.contains("input      write 1h"), "{text}");
}

#[test]
fn stats_rows_are_per_provider_model() {
    let env = Env::new();
    let lead = mixed_provider_log(&env);
    let v = stats_of(&env, &lead);
    let models: Vec<&str> = v["models"]
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        models,
        ["anthropic:claude-opus-5-5", "openai:gpt-6-luna"],
        "{v:#}"
    );
    assert_eq!(
        decimal(&v["models"]["openai:gpt-6-luna"]["cost_usd"]),
        Decimal::from_str("0.003").unwrap()
    );
    assert_eq!(
        decimal(&v["providers"]["openai"]["cost_usd"]),
        Decimal::from_str("0.003").unwrap(),
        "{v:#}"
    );
    assert_eq!(
        decimal(&v["providers"]["anthropic"]["cost_usd"]),
        Decimal::from_str("0.010").unwrap(),
        "{v:#}"
    );

    let out = env.fusor().args(["stats", &lead]).output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    let row = |name: &str| {
        text.lines()
            .find(|l| l.starts_with(name))
            .unwrap_or_else(|| panic!("no row {name}: {text}"))
    };
    assert!(
        row("anthropic:claude-opus-5-5").ends_with("0.010"),
        "{text}"
    );
    assert!(row("openai:gpt-6-luna").ends_with("0.003"), "{text}");
    assert_cache_writes(
        &text,
        &["5m", "1h", "30m", "12h"],
        &[
            ("anthropic:claude-opus-5-5", &["1234567", "8000", "", ""]),
            ("  subtotal anthropic", &["1234567", "8000", "", ""]),
            ("openai:gpt-6-luna", &["", "", "23", "12000"]),
            ("  subtotal openai", &["", "", "23", "12000"]),
            ("total", &["1234567", "8000", "23", "12000"]),
        ],
    );
    assert!(text.contains("Prices as of 2026-11-11"), "{text}");
}

#[test]
fn stats_count_a_resumed_session_at_the_model_it_resumed_with() {
    // A lead started on Anthropic and resumed on OpenAI: its later turns are OpenAI's.
    let env = Env::new();
    let store = SessionStore::open(&env.fusor_dir()).unwrap();
    let t0: Timestamp = "2026-11-01T10:00:00Z".parse().unwrap();
    let at = |s: i64| t0 + Duration::seconds(s);
    let meta = meta_for("claude-opus-5-5", None, t0);
    let (lead, lock) = store.create_session(&meta).unwrap();
    drop(lock);
    let lead = lead.to_string();
    write_records(
        &env,
        &lead,
        &meta,
        vec![
            priced(at(10), "claude-opus-5-5", "0.010"),
            (
                at(20),
                LogEvent::SessionResumed {
                    model: ModelRef {
                        provider: ProviderId::OpenAi,
                        model: "gpt-6-luna".into(),
                    },
                    fusor_version: "0.0.1".into(),
                },
            ),
            priced(at(30), "gpt-6-luna", "0.002"),
        ],
    );
    let v = stats_of(&env, &lead);
    let models: Vec<&str> = v["models"]
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        models,
        ["anthropic:claude-opus-5-5", "openai:gpt-6-luna"],
        "{v:#}"
    );
}

// ---- compaction (plan 3, Task 7) ----

/// A completed model turn whose request carried `messages` messages and cost `cost`.
fn sized(ended: Timestamp, messages: u32, cost: &str) -> (Timestamp, LogEvent) {
    let (ts, mut e) = priced(ended, "claude-opus-5-5", cost);
    if let LogEvent::ModelTurn { request, .. } = &mut e {
        request.message_count = messages;
    }
    (ts, e)
}

/// A failed attempt billed for `input` tokens.
fn failed(at: Timestamp, input: u64) -> (Timestamp, LogEvent) {
    let e = LogEvent::ProviderError {
        class: fusor_protocol::ErrorClass::Overloaded,
        attempt: 1,
        model: None,
        usage: Some(Usage {
            input,
            ..Usage::default()
        }),
        message: None,
        billing: None,
        compaction: None,
    };
    (at, e)
}

#[test]
fn stats_count_compactions_and_their_cost() {
    let env = Env::new();
    let summary_message = Message {
        role: Role::User,
        content: vec![ContentBlock::Text {
            text: "<fusor_summary>\nS\n</fusor_summary>".into(),
            extra: Default::default(),
        }],
    };
    let id = write_log(&env, |t0| {
        let at = |s: i64| t0 + Duration::seconds(s);
        vec![
            sized(at(10), 1, "0.01"),
            // An accepted summary of three messages: its request carried four.
            (
                at(11),
                LogEvent::CompactionStarted {
                    reason: fusor_protocol::CompactionReason::Threshold,
                    messages: 3,
                    model: None,
                    access: None,
                    background: None,
                },
            ),
            sized(at(20), 4, "0.25"),
            (
                at(21),
                LogEvent::HistoryReplaced {
                    id: None,
                    join_reason: None,
                    waited_ms: None,
                    messages: 3,
                    message: summary_message.clone(),
                },
            ),
            sized(at(30), 1, "0.02"),
            // A rejected summary.
            (
                at(31),
                LogEvent::CompactionStarted {
                    reason: fusor_protocol::CompactionReason::Threshold,
                    messages: 3,
                    model: None,
                    access: None,
                    background: None,
                },
            ),
            sized(at(40), 4, "0.5"),
            // A summary request that failed after it was billed; the summary makes one
            // attempt, so the failed ordinary attempt after it is not the compaction's.
            (
                at(41),
                LogEvent::CompactionStarted {
                    reason: fusor_protocol::CompactionReason::Overflow,
                    messages: 1,
                    model: None,
                    access: None,
                    background: None,
                },
            ),
            failed(at(42), 1_000_000),
            failed(at(43), 1_000),
            sized(at(50), 2, "0.03"),
        ]
    });
    let v = stats_of(&env, &id);
    assert_eq!(v["compactions"], 1);
    assert_eq!(v["compactions_failed"], 2);
    assert!(v.get("compaction_waits").is_none());
    // Both summary turns and the billed summary attempt, priced at the session's model ($4
    // per million input tokens).
    assert_eq!(
        decimal(&v["compaction_usd"]),
        Decimal::from_str("4.75").unwrap()
    );
    // They are part of the total too.
    assert_eq!(
        decimal(&v["total"]["cost_usd"]),
        Decimal::from_str("4.814").unwrap()
    );
    // And of the lead's own `provider:model` row, the only one.
    let models: Vec<&str> = v["models"]
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(models, ["anthropic:claude-opus-5-5"], "{v:#}");
    assert_eq!(
        decimal(&v["models"]["anthropic:claude-opus-5-5"]["cost_usd"]),
        Decimal::from_str("4.814").unwrap()
    );

    let text = env.fusor().args(["stats", &id]).output().unwrap();
    let text = String::from_utf8_lossy(&text.stdout);
    assert!(
        text.contains("Compactions: 1, 2 failed, cost 4.75 USD"),
        "{text}"
    );
}

#[test]
fn an_unbilled_summary_failure_ends_the_compaction() {
    // The summary failed before any usage was reported: a billed failure of the ordinary
    // request after it is not the compaction's.
    let env = Env::new();
    let id = write_log(&env, |t0| {
        let at = |s: i64| t0 + Duration::seconds(s);
        vec![
            sized(at(10), 1, "0.01"),
            (
                at(11),
                LogEvent::CompactionStarted {
                    reason: fusor_protocol::CompactionReason::Threshold,
                    messages: 3,
                    model: None,
                    access: None,
                    background: None,
                },
            ),
            (
                at(12),
                LogEvent::ProviderError {
                    class: fusor_protocol::ErrorClass::Dropped,
                    attempt: 1,
                    model: None,
                    usage: None,
                    message: None,
                    billing: None,
                    compaction: None,
                },
            ),
            failed(at(13), 1_000_000),
            sized(at(20), 4, "0.03"),
        ]
    });
    let v = stats_of(&env, &id);
    assert_eq!(v["compactions"], 0);
    assert_eq!(v["compactions_failed"], 1);
    assert_eq!(decimal(&v["compaction_usd"]), Decimal::ZERO);
    assert_eq!(
        decimal(&v["total"]["cost_usd"]),
        Decimal::from_str("4.04").unwrap()
    );
}

/// The CLI only resumes interactively. Reopen its store with a scripted lead
/// and room for exactly one more ordinary answer.
fn resume_interleaved(
    env: &Env,
    store: Arc<SessionStore>,
    id: &fusor_store::SessionId,
) -> (fusor_agent::Session, Arc<fusor_agent::FakeProvider>) {
    use fusor_agent::{FakeProvider, ScriptedTurn, Session};

    let fake = Arc::new(FakeProvider::new(vec![Ok(ScriptedTurn {
        message: Message {
            role: Role::Assistant,
            content: vec![],
        },
        stop: StopReason::EndTurn,
        usage: Usage::default(),
    })]));
    let (deps, cfg) = resume_inputs(env, store, id, fake.clone());
    (Session::resume(deps, cfg).unwrap(), fake)
}

fn resume_inputs(
    env: &Env,
    store: Arc<SessionStore>,
    id: &fusor_store::SessionId,
    provider: Arc<dyn fusor_provider::Provider>,
) -> (fusor_agent::SessionDeps, fusor_agent::LeadConfig) {
    use fusor_agent::{CreatedSession, DenyAll, LeadConfig, SessionDeps, SpendMeter};
    use fusor_policy::{PermissionMode, Policy, PolicyOverlay};
    use fusor_provider::pricing::{BUILTIN_PRICES, load_price_table};
    use fusor_provider::retry::FakeClock;
    use fusor_tools::{ProcessGroups, ToolRegistry};

    let session = CreatedSession::reopen(&store, id).unwrap();
    let cfg = LeadConfig {
        model: session.meta().model.clone(),
        effort: Effort::Medium,
        max_tokens: LeadConfig::DEFAULT_MAX_TOKENS,
        cache_intent: CacheIntent::Long,
        max_turns: Some(4),
        budget_usd: None,
        retry: Default::default(),
        cap_chars: 30_000,
        final_tool: None,
        role: fusor_protocol::AgentRole::Lead,
        delegation: false,
        compact_at: None,
        compact_background: true,
    };
    let deps = SessionDeps {
        provider,
        tools: ToolRegistry::m0_default(),
        policy: Policy::new(
            PermissionMode::Default,
            true,
            &env.repo_path(),
            env.home.path(),
            &env.fusor_dir(),
        ),
        store,
        prices: load_price_table(BUILTIN_PRICES, None).unwrap(),
        instructions: vec![],
        on_demand: None,
        groups: Arc::new(ProcessGroups::new()),
        clock: Arc::new(FakeClock::new()),
        cwd: env.repo_path(),
        project_root: env.repo_path(),
        session: Some(session),
        approver: Arc::new(DenyAll),
        overlay: Arc::new(PolicyOverlay::new()),
        inbox: None,
        meter: Arc::new(SpendMeter::new(None, None)),
        task: None,
        parent_env: None,
        timeout_cap: None,
        system: None,
        stored: None,
        nonces: None,
        on_demand_fs: None,
        task_mark: None,
        scanner: None,
        live: None,
        compactor: None,
        interrupt: None,
    };
    (deps, cfg)
}

#[test]
fn interleaved_summary_rebuilds_by_id() {
    let env = Env::new();
    let store = Arc::new(SessionStore::open(&env.fusor_dir()).unwrap());
    let now = Timestamp::now();
    let meta = meta_for("claude-opus-5-5", None, now);
    let (id, lock) = store.create_session(&meta).unwrap();
    let append = |event| {
        store
            .append(&lock, &serde_json::from_value(event).unwrap())
            .unwrap()
    };
    let prefix = store
        .put_blob(&lock, br#"{"system":[],"tools":[]}"#)
        .unwrap();
    let other = store
        .put_blob(&lock, br#"{"system":[{"text":"snapshot"}],"tools":[]}"#)
        .unwrap();
    let text = |s: &str| json!([{"type":"text","text":s}]);
    let user = |s: &str| json!({"role":"user","content":text(s)});
    let turn = |n, cost, stop: &str, blocks| {
        let mut event = json!(sized(now, n, cost).1);
        event["stop"] = json!(stop);
        event["request"]["prefix"] = json!(prefix);
        event["message"]["content"] = blocks;
        event
    };
    append(json!({"type":"session_started","meta":meta}));
    append(json!({"type":"history_message","message":user("prefix")}));
    // The unfinished legacy job still counts as a failure. Its pending
    // guess must not steal the next ordinary answer.
    append(json!({"type":"compaction_started","reason":"threshold","messages":0}));
    let seq = append(json!({
        "type":"compaction_started","reason":"threshold","messages":1,
        "model":meta.model,"access":"metered","background":true
    }));
    append(turn(1, "0.01", "pause_turn", text("one")));
    append(json!(failed(now, 1_000).1));
    let call = json!([{"type":"tool_use","id":"e","name":"Edit","input":{}}]);
    append(turn(2, "0.02", "tool_use", call));
    for (_, event) in edit_call(now, "e", "Edit", fusor_protocol::Decision::Allow, false) {
        append(json!(event));
    }
    append(
        json!({"type":"history_message","message":{"role":"user","content":[
            {"type":"tool_result","tool_use_id":"e","content":"ok","is_error":false}
        ]}}),
    );
    let mut summary = turn(2, "0.25", "end_turn", text("brief"));
    summary["request"]["prefix"] = json!(other);
    summary["compaction"] = json!({"id":seq,"messages":1});
    append(summary);
    let replacement = user("<fusor_summary>brief</fusor_summary>");
    append(json!({"type":"history_replaced","id":seq,"messages":1,"message":replacement}));
    append(turn(4, "0.03", "end_turn", text("done")));
    drop(lock);

    let rebuilt = fusor_agent::rebuild_requests(&store, &id).unwrap();
    assert_eq!(rebuilt.len(), 4);
    assert_eq!(rebuilt[1].messages.len(), 2);
    assert!(rebuilt[1].system.is_empty());
    assert_eq!(rebuilt[2].system[0].text, "snapshot");
    assert!(rebuilt[3].system.is_empty());
    assert_eq!(
        json!(rebuilt[2].messages),
        json!([user("prefix"), user(fusor_agent::COMPACT_INSTRUCTION)])
    );
    assert_eq!(json!(rebuilt[3].messages[0]), replacement);
    assert_eq!(rebuilt[3].messages[1], rebuilt[1].messages[1]);
    let v = stats_of(&env, &id.to_string());
    assert_eq!(v["turns"], 4);
    assert_eq!(v["compactions"], 1);
    assert_eq!(v["compactions_failed"], 1);
    assert_eq!(v["compaction_usd"], "0.25");
    assert_eq!(decimal(&v["total"]["cost_usd"]), Decimal::new(314, 3));
    assert_eq!(v["cold_resumes"]["count"], 0);
    assert_eq!(v["unexpected_misses"][1]["turn"], 4);
    assert_eq!(v["compaction_waits"]["installed_without_wait"], 1);

    let (mut resumed, fake) = resume_interleaved(&env, store.clone(), &id);
    assert_eq!(resumed.spend_usd(), decimal(&v["total"]["cost_usd"]));
    let outcome = env
        .rt
        .block_on(resumed.run("again".into(), tokio_util::sync::CancellationToken::new()));
    assert!(
        matches!(outcome, fusor_agent::TurnOutcome::Completed { .. }),
        "{outcome:?}"
    );
    let requests = fake.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].messages[..4], rebuilt[3].messages);
    assert_eq!(requests[0].origins[..4], rebuilt[3].origins);
    assert_eq!(json!(requests[0].messages[4].content), text("done"));
    assert_eq!(json!(requests[0].messages[5]), user("again"));
    fake.assert_tool_pairing();

    // A second ending must fail the CLI too.
    store
        .append(
            resumed.lock(),
            &LogEvent::CompactionClosed {
                id: seq,
                disposition: fusor_protocol::CompactionDisposition::Discarded,
                join_reason: None,
                waited_ms: None,
            },
        )
        .unwrap();
    let out = env
        .fusor()
        .args(["stats", &id.to_string(), "--json"])
        .output()
        .unwrap();
    assert!(!out.status.success());
}

#[test]
fn stats_reads_a_live_threshold_join() {
    use fusor_agent::{HeldProvider, LiveEvent, ScriptedTurn, Session, TurnOutcome};
    use fusor_provider::retry::{Clock, FakeClock};
    use tokio_util::sync::CancellationToken;

    let env = Env::new();
    let id = write_log(&env, |_| vec![]);
    let store = Arc::new(SessionStore::open(&env.fusor_dir()).unwrap());
    let response = |stop, input, block| {
        Ok(ScriptedTurn {
            message: Message {
                role: Role::Assistant,
                content: vec![serde_json::from_value(block).unwrap()],
            },
            stop,
            usage: Usage {
                input,
                output: 10,
                ..Usage::default()
            },
        })
    };
    let call = json!({"type":"tool_use","id":"g","name":"Glob","input":{"pattern":"*"}});
    let text = |s| json!({"type":"text","text":s});
    let held = Arc::new(HeldProvider::indexed(
        vec![
            response(StopReason::ToolUse, 900_000, call),
            response(StopReason::EndTurn, 1_000, text("done")),
        ],
        vec![response(StopReason::EndTurn, 800_000, text("brief"))],
    ));
    let (mut deps, mut cfg) = resume_inputs(&env, store, &id.parse().unwrap(), held.clone());
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let clock = Arc::new(FakeClock::new());
    deps.clock = clock.clone();
    deps.live = Some(tx);
    cfg.compact_at = Some(850_000);
    let mut session = Session::resume(deps, cfg).unwrap();
    env.rt.block_on(async {
        let observe = async {
            held.wait_for(0).await;
            held.release_at(0);
            held.wait_for(1).await;
            tokio::time::timeout(std::time::Duration::from_secs(10), async {
                while !matches!(
                    rx.recv().await.unwrap(),
                    LiveEvent::CompactionStarted { .. }
                ) {}
            })
            .await
            .expect("the lead joined the held summary");
            assert!(stats_of(&env, &id).get("compaction_waits").is_none());
            clock.sleep(std::time::Duration::from_millis(47)).await;
            held.release_at(1);
            // Read the same session again with the next ordinary answer still held.
            held.wait_for(2).await;
            let v = stats_of(&env, &id);
            assert_eq!(
                v["compaction_waits"],
                json!({
                    "completed": 1, "installed_without_wait": 0,
                    "threshold": {"joined": 1, "waited_ms": 47},
                    "overflow": {"joined": 0, "waited_ms": 0},
                    "requested": {"joined": 0, "waited_ms": 0}
                })
            );
            assert_eq!(v["turns"], 2);
            assert_eq!(v["compactions"], 1);
            assert_eq!(decimal(&v["compaction_usd"]), Decimal::new(32002, 4));
            let text = env.fusor().args(["stats", &id]).output().unwrap();
            let text = String::from_utf8_lossy(&text.stdout);
            assert!(text.contains("threshold: 1 joined, 47 ms"), "{text}");
            held.release_at(2);
        };
        let (outcome, ()) =
            tokio::join!(session.run("go".into(), CancellationToken::new()), observe);
        assert_eq!(
            outcome,
            TurnOutcome::Completed {
                text: "done".into()
            }
        );
    });
    let v = stats_of(&env, &id);
    assert_eq!(v["turns"], 3);
    assert_eq!(decimal(&v["total"]["cost_usd"]), session.spend_usd());
}

#[test]
fn a_run_past_the_threshold_compacts_and_stats_show_it() {
    // Opus 5.5's window is 1M tokens, so the lead compacts at 850,000.
    let env = Env::new();
    // The serial path never produces a background wait breakdown.
    env.write_fusor_settings(json!({"autoCompactBackgroundEnabled": false}));
    env.script(vec![(
        "claude-opus-5-5",
        vec![
            tool_call(
                "toolu_1",
                "Glob",
                json!({"pattern": "*"}),
                usage(900_000, 0, 0, 40),
            )
            .into(),
            end_turn(
                "The user asked to list files; Glob ran.",
                usage(900_000, 0, 0, 300),
            )
            .into(),
            end_turn("done", usage(2_000, 0, 0, 25)).into(),
        ],
    )]);
    let run = env
        .fusor()
        .args(["-p", "list files", "--land", "in-place", "--trust"])
        .output()
        .unwrap();
    assert_eq!(run.status.code(), Some(0), "{run:?}");
    assert_eq!(String::from_utf8_lossy(&run.stdout).trim(), "done");

    let log = env.log();
    assert_eq!(events(&log, "compaction_started").len(), 1);
    assert_eq!(events(&log, "history_replaced").len(), 1);
    // The last request starts from the summary.
    let reqs = env.requests_for("claude-opus-5-5");
    assert_eq!(reqs.len(), 3);
    let first = reqs[2]["messages"][0].to_string();
    assert!(first.contains("<fusor_summary>"), "{first}");

    let v = stats_of(&env, "last");
    assert_eq!(v["compactions"], 1);
    assert_eq!(v["compactions_failed"], 0);
    assert!(v.get("compaction_waits").is_none());
    // 900,000 input tokens at $4 and 300 output at $20 per million.
    assert_eq!(
        decimal(&v["compaction_usd"]),
        Decimal::from_str("3.606").unwrap()
    );
    let text = env.fusor().args(["stats", "last"]).output().unwrap();
    let text = String::from_utf8_lossy(&text.stdout);
    assert!(
        text.contains("Compactions: 1, 0 failed, cost 3.606 USD"),
        "{text}"
    );
}

/// A logged call of `name` at `ts` with `decision`, and its result.
fn edit_call(
    ts: Timestamp,
    id: &str,
    name: &str,
    decision: fusor_protocol::Decision,
    is_error: bool,
) -> Vec<(Timestamp, LogEvent)> {
    vec![
        (
            ts,
            LogEvent::ToolCall {
                id: id.into(),
                name: name.into(),
                input: json!({}),
                decision,
            },
        ),
        (
            ts,
            LogEvent::ToolResult {
                id: id.into(),
                content: if is_error { "failed" } else { "ok" }.into(),
                pointer: None,
                pointer_source: None,
                skill_activation: None,
                is_error,
                duration_ms: 1,
            },
        ),
    ]
}

#[test]
fn stats_count_edit_failures_per_model() {
    use fusor_protocol::Decision;
    // A Claude lead with two edits, one failed; a GPT sidekick with four apply_patch calls,
    // one failed and one denied, which the policy refused and so is not counted.
    let env = Env::new();
    let store = Arc::new(SessionStore::open(&env.fusor_dir()).unwrap());
    let t0: Timestamp = "2026-11-01T10:00:00Z".parse().unwrap();
    let at = |s: i64| t0 + Duration::seconds(s);
    let lead_meta = meta_for("claude-opus-5-5", None, t0);
    let (lead, lock) = store.create_session(&lead_meta).unwrap();
    let lead = lead.to_string();
    let mut m = meta_for("gpt-6-luna", Some((&lead, 1, 1)), at(5));
    m.model.provider = ProviderId::OpenAi;
    m.cache_tier = CacheTier::H12;
    let (child, l) = store.create_child_session(&lock, &m).unwrap();
    drop(l);
    let mut records = vec![priced(at(10), "gpt-6-luna", "0.001")];
    records.extend(edit_call(
        at(11),
        "p1",
        "apply_patch",
        Decision::Allow,
        false,
    ));
    records.extend(edit_call(
        at(12),
        "p2",
        "apply_patch",
        Decision::Allow,
        true,
    ));
    records.extend(edit_call(
        at(13),
        "p3",
        "apply_patch",
        Decision::Allow,
        false,
    ));
    let deny = Decision::Deny {
        reason: "no".into(),
    };
    records.extend(edit_call(at(14), "p4", "apply_patch", deny, true));
    records.extend(edit_call(at(15), "r1", "Read", Decision::Allow, true));
    write_records(&env, &child.to_string(), &m, records);
    drop(lock);
    let mut records = vec![priced(at(20), "claude-opus-5-5", "0.010")];
    records.extend(edit_call(at(21), "e1", "Edit", Decision::Allow, true));
    records.extend(edit_call(at(22), "w1", "Write", Decision::Allow, false));
    write_records(&env, &lead, &lead_meta, records);

    let v = stats_of(&env, &lead);
    let gpt = &v["models"]["openai:gpt-6-luna"];
    assert_eq!(
        (&gpt["edit_calls"], &gpt["edit_failures"]),
        (&json!(3), &json!(1)),
        "{v:#}"
    );
    let claude = &v["models"]["anthropic:claude-opus-5-5"];
    assert_eq!(
        (&claude["edit_calls"], &claude["edit_failures"]),
        (&json!(2), &json!(1)),
        "{v:#}"
    );

    let out = env.fusor().args(["stats", &lead]).output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("Edit failures:"), "{text}");
    assert!(text.contains("openai:gpt-6-luna: 1 of 3"), "{text}");
    assert!(text.contains("anthropic:claude-opus-5-5: 1 of 2"), "{text}");
}

#[test]
fn stats_do_not_count_refused_edits() {
    use fusor_protocol::Decision;
    // A lead whose edits asked first: the person refused one, nobody could answer another,
    // one was approved and failed and one was approved and ran. A refused call never ran, so
    // it is neither an edit call nor a failed edit.
    let env = Env::new();
    let store = Arc::new(SessionStore::open(&env.fusor_dir()).unwrap());
    let t0: Timestamp = "2026-11-01T10:00:00Z".parse().unwrap();
    let at = |s: i64| t0 + Duration::seconds(s);
    let meta = meta_for("claude-opus-5-5", None, t0);
    let (lead, lock) = store.create_session(&meta).unwrap();
    drop(lock);
    let lead = lead.to_string();
    let ask = || Decision::Ask {
        reason: "edit".into(),
        class: Default::default(),
    };
    let mut records = vec![priced(at(10), "claude-opus-5-5", "0.010")];
    for (i, (content, is_error)) in [
        ("denied by the user; do not retry this command", true),
        (
            "denied by the user: not that file; do not retry this command",
            true,
        ),
        (
            "not run: nobody can approve this now; do not retry this command",
            true,
        ),
        ("old_string not found", true),
        ("ok", false),
    ]
    .into_iter()
    .enumerate()
    {
        let id = format!("e{i}");
        let ts = at(11 + i as i64);
        records.push((
            ts,
            LogEvent::ToolCall {
                id: id.clone(),
                name: "Edit".into(),
                input: json!({}),
                decision: ask(),
            },
        ));
        records.push((
            ts,
            LogEvent::ToolResult {
                id,
                content: content.into(),
                pointer: None,
                pointer_source: None,
                skill_activation: None,
                is_error,
                duration_ms: 1,
            },
        ));
    }
    write_records(&env, &lead, &meta, records);

    let v = stats_of(&env, &lead);
    let claude = &v["models"]["anthropic:claude-opus-5-5"];
    assert_eq!(
        (&claude["edit_calls"], &claude["edit_failures"]),
        (&json!(2), &json!(1)),
        "{v:#}"
    );
}
