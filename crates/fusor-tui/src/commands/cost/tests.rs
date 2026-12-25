use std::sync::Arc;

use fusor_agent::FakeProvider;
use ratatui::style::Style;

use super::*;
use crate::palette::Background;
use crate::render::row_lines;
use crate::tests::{chat, chat_sized, env, launch, test_cost};

const LUNA: &str = "openai:gpt-6-luna";

fn amount(cents: i64) -> ModelCost {
    ModelCost {
        metered: Some(Charge::Known(Decimal::new(cents, 2))),
        plan: false,
    }
}

#[tokio::test]
async fn cost_leads_with_one_figure_and_names_each_role() {
    let e = env();
    let mut c = chat(launch(&e, Arc::new(FakeProvider::default()), None));
    let text = c.cost_report().await;
    assert!(text.contains(
        "$0.01 so far in this session Lead Opus 5.5 $0.01 Sidekick None Critic None Prices as of "
    ), "{text}");
    assert!(text.ends_with("/stats has the tokens."), "{text}");
    c.quit().await;
}

#[tokio::test]
async fn plan_rows_use_the_roles_actual_payer_even_before_the_first_receipt() {
    let e = env();
    let mut l = launch(&e, Arc::new(FakeProvider::default()), None);
    l.critic = crate::CriticChoice::Active(crate::CriticRole {
        model: ModelRef {
            provider: ProviderId::OpenAi,
            model: "gpt-6.3-astra".into(),
        },
        source: "session".into(),
        access: Access::Plan,
        depth: Default::default(),
    });
    // The lead moved to a key. The critic did not. A plan-only record
    // from a previous lead has no dollar amount either.
    l.providers.openai_label = crate::OpenAiLabel::Key;
    l.text.cost = |_, _, _, _| {
        let mut report = test_cost(Decimal::ZERO, true);
        report.rows.retain(|_, cost| cost.plan);
        Ok(report)
    };
    let mut c = chat(l);
    let text = c.cost_report().await;
    assert!(
        text.contains("$0.00 metered so far in this session"),
        "{text}"
    );
    assert!(
        text.contains("Lead GPT-6 Luna ChatGPT plan earlier"),
        "{text}"
    );
    assert!(text.contains("Critic GPT-6.3 Astra ChatGPT plan"), "{text}");
    c.quit().await;
}

#[tokio::test]
async fn a_payer_change_keeps_both_payers_on_the_current_model() {
    let e = env();
    let mut l = launch(&e, Arc::new(FakeProvider::default()), None);
    l.providers.openai_label = crate::OpenAiLabel::Key;
    l.text.cost = |_, _, _, _| {
        let mut report = test_cost(Decimal::ZERO, true);
        report.rows.retain(|_, row| row.plan);
        Ok(report)
    };
    let mut c = chat(l);
    c.app.ctl.as_mut().unwrap().model = ModelRef {
        provider: ProviderId::OpenAi,
        model: "gpt-6-luna".into(),
    };
    let text = c.cost_report().await;
    assert!(
        text.contains("Lead GPT-6 Luna $0.00 metered + ChatGPT plan Sidekick"),
        "{text}"
    );
    let ctl = c.app.ctl.as_mut().unwrap();
    ctl.providers.openai_label = crate::OpenAiLabel::Plan;
    ctl.text.cost = |_, _, _, _| {
        let mut report = test_cost(Decimal::new(10, 2), false);
        report.rows = BTreeMap::from([((CostRole::Lead, LUNA.into()), amount(10))]);
        Ok(report)
    };
    let text = c.cost_report().await;
    assert!(
        text.contains("Lead GPT-6 Luna $0.10 metered + ChatGPT plan Sidekick"),
        "{text}"
    );
    c.quit().await;
}

#[tokio::test]
async fn cost_compares_route_names_as_drawn() {
    let e = env();
    let mut l = launch(&e, Arc::new(FakeProvider::default()), None);
    l.text.cost = |_, _, _, _| {
        let mut report = test_cost(Decimal::new(3, 2), false);
        report.rows = BTreeMap::from([
            ((CostRole::Lead, "anthropic:f\too".into()), amount(1)),
            ((CostRole::Lead, "openai:foo".into()), amount(2)),
        ]);
        Ok(report)
    };
    let mut c = chat(l);
    let text = c.cost_report().await;
    assert!(
        text.contains("Lead anthropic:foo $0.01 earlier Lead openai:foo $0.02 earlier"),
        "{text}"
    );
    c.quit().await;
}

#[tokio::test]
async fn cost_fits_both_widths_in_a_short_window() {
    for cols in [100, 60] {
        let e = env();
        let mut l = launch(&e, Arc::new(FakeProvider::default()), None);
        l.deps.prices.as_of = fusor_protocol::timestamp::parse_date("2026-11-11").unwrap();
        l.stand_in = Some(ModelRef {
            provider: ProviderId::OpenAi,
            model: "gpt-6-luna".into(),
        });
        l.text.cost = |_, _, _, _| {
            let mut report = test_cost(Decimal::new(38, 2), false);
            report.total = Charge::Known(Decimal::new(42, 2));
            report
                .rows
                .insert((CostRole::Sidekick, LUNA.into()), amount(4));
            Ok(report)
        };
        let mut c = chat_sized(l, cols, 14);
        c.app.transcript.aside_note("Done in 4s");
        c.send("/cost");
        assert_eq!(c.committed(), ["  Done in 4s", "", "› /cost"]);
        c.app.finish_costs().await;
        c.draw().unwrap();
        let screen = c.committed();
        let mut expected = vec![
            "  Done in 4s",
            "",
            "› /cost",
            "",
            "  $0.42 so far in this session",
            "",
            "  Lead       Opus 5.5       $0.38",
            "  Sidekick   GPT-6 Luna     $0.04",
            "  Critic     None",
            "",
            "  Prices as of 11 November 2026. An answer that you interrupt is not counted.",
            "  /stats has the tokens.",
        ];
        if cols == 60 {
            expected[10] = "  Prices as of 11 November 2026. An answer that you";
            expected.insert(11, "  interrupt is not counted.");
        }
        assert_eq!(screen, expected, "{cols}");
        c.quit().await;
    }
}

#[tokio::test]
async fn cost_uses_the_palette_and_keeps_every_word_down_to_one_cell() {
    let e = env();
    let mut c = chat(launch(&e, Arc::new(FakeProvider::default()), None));
    for (colour, rgb, background) in [
        (true, true, Background::Dark),
        (true, true, Background::Light),
        (true, false, Background::Unknown),
        (false, false, Background::Unknown),
    ] {
        let app = &mut c.app;
        app.colour_enabled = colour;
        app.true_colour = rgb;
        app.background = background;
        let p = app.palette();
        app.transcript.take_pending();
        show(app, "/cost");
        let echo = row_lines(&app.transcript.take_pending(), 100, app);
        let sent = row_lines(&[Row::new(Kind::User, "› /cost")], 100, app);
        assert!(
            echo.last()
                .unwrap()
                .styled_graphemes(Style::new())
                .eq(sent[0].styled_graphemes(Style::new()))
        );
        app.finish_costs().await;
        let rows = app.transcript.take_pending();
        let lines = row_lines(&rows, 100, app);
        let lines = lines
            .iter()
            .skip_while(|l| l.width() == 0)
            .collect::<Vec<_>>();
        for (row, column, name, style) in [
            (0, 2, "$0.01", p.plain.add_modifier(Modifier::BOLD)),
            (0, 8, "so far in this session", p.plain),
            (2, 2, "Lead", p.dim),
            (2, 13, "Opus 5.5", p.plain),
            (2, 28, "$0.01", p.plain),
            (3, 13, "None", p.dim),
            (6, 2, "Prices as of", p.dim),
            (7, 2, "/stats", p.act),
            (7, 9, "has the tokens.", p.dim),
        ] {
            let line = lines[row];
            assert_eq!(line.to_string().find(name), Some(column), "{line:?}");
            for g in line
                .styled_graphemes(Style::new())
                .skip(column)
                .take(name.len())
            {
                assert_eq!(g.style, style, "{name} in {line:?}");
            }
        }
        let expected: String = rows
            .iter()
            .flat_map(|r| r.text.split_whitespace())
            .collect();
        for cols in 1..=60 {
            let lines = row_lines(&rows, cols, app);
            assert!(
                lines.iter().all(|l| l.width() <= cols as usize),
                "{cols} {lines:?}"
            );
            let actual = lines.iter().map(ToString::to_string).collect::<String>();
            assert_eq!(
                actual.split_whitespace().collect::<String>(),
                expected,
                "{cols}"
            );
        }
    }
    c.quit().await;
}

#[tokio::test]
async fn cost_keeps_subcents_earlier_routes_and_plan_use_by_role() {
    let e = env();
    let mut l = launch(&e, Arc::new(FakeProvider::default()), None);
    l.text.cost = |_, _, _, _| {
        let mut report = test_cost(Decimal::new(5, 3), true);
        report.total = Charge::Known(Decimal::new(1, 2));
        report.rows.insert(
            (
                CostRole::Lead,
                "openrouter:anthropic/claude-opus-5.5".into(),
            ),
            ModelCost {
                metered: Some(Charge::Known(Decimal::new(49, 4))),
                plan: false,
            },
        );
        report.rows.insert(
            (CostRole::Scout, LUNA.into()),
            ModelCost {
                metered: Some(Charge::Known(Decimal::new(1, 4))),
                plan: true,
            },
        );
        Ok(report)
    };
    let mut c = chat(l);
    let screen = c.cost_report().await;
    for part in [
        "$0.01 metered so far in this session",
        "Lead anthropic:claude-opus-5-5 $0.005",
        "Lead openrouter:anthropic/claude-opus-5.5 $0.0049 earlier",
        "Lead GPT-6 Luna ChatGPT plan earlier",
        "Scout GPT-6 Luna $0.0001 metered + ChatGPT plan",
    ] {
        assert!(screen.contains(part), "{part} in {screen}");
    }
    c.quit().await;
}

#[tokio::test]
async fn cost_never_replaces_an_unknown_amount_with_zero_or_the_meter() {
    let e = env();
    let mut l = launch(&e, Arc::new(FakeProvider::default()), None);
    l.deps.meter.charge(Decimal::ONE);
    l.text.cost = |_, _, _, _| {
        let mut report = test_cost(Decimal::new(18, 2), false);
        report.total = Charge::Unknown(Some(Decimal::new(18, 2)));
        report.rows.insert(
            (CostRole::Critic, LUNA.into()),
            ModelCost {
                metered: Some(Charge::Unknown(None)),
                plan: false,
            },
        );
        report.issue = Some("a billed failure has no model price".into());
        report.stale = true;
        Ok(report)
    };
    let mut c = chat(l);
    let screen = c.cost_report().await;
    for part in [
        "Unknown ($0.18 known) so far in this session",
        "Lead Opus 5.5 $0.18",
        "Critic GPT-6 Luna Unknown earlier",
        "a billed failure has no model price",
        "estimate may be stale",
    ] {
        assert!(screen.contains(part), "{part} in {screen}");
    }
    assert!(
        !screen.contains("$0.00") && !screen.contains("$1.00"),
        "{screen}"
    );
    c.app.ctl.as_mut().unwrap().text.cost = |_, _, _, _| Err("unreadable session log".into());
    let screen = c.cost_report().await;
    assert!(
        screen.contains("Cannot read") && screen.contains("unreadable session log"),
        "{screen}"
    );
    assert!(!screen.contains('$'), "{screen}");
    c.quit().await;
}

#[tokio::test]
async fn a_wide_grapheme_cannot_clip_the_last_cent_of_a_report_row() {
    let e = env();
    let mut l = launch(&e, Arc::new(FakeProvider::default()), None);
    l.text.cost = |_, _, _, _| {
        let mut report = test_cost(Decimal::new(19, 2), false);
        report.rows.clear();
        report.rows.insert(
            (CostRole::Lead, "anthropic:claude-*\u{fe0f}".into()),
            amount(19),
        );
        Ok(report)
    };
    let mut c = chat_sized(l, 32, 14);
    c.send("/cost");
    c.app.finish_costs().await;
    c.draw().unwrap();
    let screen = c.committed().join("\n");
    assert!(screen.contains("claude-*\u{fe0f}"), "{screen}");
    assert_eq!(screen.matches("$0.19").count(), 2, "{screen}");
    c.quit().await;
}

#[tokio::test]
async fn different_routes_are_named_even_across_roles_and_before_first_use() {
    let e = env();
    let mut l = launch(&e, Arc::new(FakeProvider::default()), None);
    l.stand_in = Some(ModelRef {
        provider: ProviderId::OpenRouter,
        model: "anthropic/claude-opus-5.5".into(),
    });
    let mut c = chat(l);
    for cents in [0, 4] {
        if cents > 0 {
            c.app.ctl.as_mut().unwrap().text.cost = |_, _, _, _| {
                let mut report = test_cost(Decimal::new(1, 2), false);
                report.rows.insert(
                    (
                        CostRole::Sidekick,
                        "openrouter:anthropic/claude-opus-5.5".into(),
                    ),
                    amount(4),
                );
                report.total = Charge::Known(Decimal::new(5, 2));
                Ok(report)
            };
        }
        let screen = c.cost_report().await;
        assert!(
            screen.contains("Lead anthropic:claude-opus-5-5 $0.01"),
            "{screen}"
        );
        assert!(
            screen.contains(&format!(
                "Sidekick openrouter:anthropic/claude-opus-5.5 $0.0{cents}"
            )),
            "{screen}"
        );
    }
    c.quit().await;
}

#[tokio::test]
async fn a_missing_lead_log_cannot_establish_a_zero_charge() {
    let e = env();
    let mut l = launch(&e, Arc::new(FakeProvider::default()), None);
    l.critic = crate::CriticChoice::Active(crate::CriticRole {
        model: ModelRef {
            provider: ProviderId::OpenAi,
            model: "gpt-6.3-astra".into(),
        },
        source: "session".into(),
        access: Access::Metered,
        depth: Default::default(),
    });
    l.stand_in = Some(ModelRef {
        provider: ProviderId::Anthropic,
        model: "claude-haiku-5-5".into(),
    });
    l.text.cost = |_, _, _, _| {
        let mut report = test_cost(Decimal::ZERO, false);
        report.rows.clear();
        report.total = Charge::Unknown(Some(Decimal::ZERO));
        report.lead_log_missing = true;
        Ok(report)
    };
    let mut c = chat(l);
    let screen = c.cost_report().await;
    assert!(screen.contains("Unknown ($0.00 known)"), "{screen}");
    assert!(
        screen.contains(
            "Lead Opus 5.5 Unknown Sidekick Haiku 5.5 $0.00 Critic GPT-6.3 Astra Unknown"
        ),
        "{screen}"
    );
    let ctl = c.app.ctl.as_mut().unwrap();
    ctl.providers.openai_label = crate::OpenAiLabel::Plan;
    ctl.model = ModelRef {
        provider: ProviderId::OpenAi,
        model: "gpt-6-luna".into(),
    };
    let screen = c.cost_report().await;
    assert!(
        screen.contains("Lead GPT-6 Luna ChatGPT plan Sidekick"),
        "{screen}"
    );
    c.quit().await;
}

#[tokio::test]
async fn an_unknown_critic_does_not_taint_an_unused_sidekick() {
    let e = env();
    let mut l = launch(&e, Arc::new(FakeProvider::default()), None);
    l.stand_in = Some(ModelRef {
        provider: ProviderId::Anthropic,
        model: "claude-haiku-5-5".into(),
    });
    l.text.cost = |_, _, _, _| {
        let mut report = test_cost(Decimal::new(25, 2), false);
        report.total = Charge::Unknown(Some(Decimal::new(25, 2)));
        report.rows.insert(
            (CostRole::Critic, LUNA.into()),
            ModelCost {
                metered: Some(Charge::Unknown(None)),
                plan: false,
            },
        );
        Ok(report)
    };
    let mut c = chat(l);
    let screen = c.cost_report().await;
    assert!(screen.contains("Unknown ($0.25 known)"), "{screen}");
    assert!(
        screen.contains("Lead Opus 5.5 $0.25 Sidekick Haiku 5.5 $0.00 Critic GPT-6 Luna Unknown"),
        "{screen}"
    );
    c.quit().await;
}

#[test]
fn cost_takes_choices_and_the_receipt_cutoff_before_the_worker_runs() {
    use std::sync::mpsc;
    use std::time::Duration;

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(1)
        .build()
        .unwrap();
    runtime.block_on(async {
        let e = env();
        let mut l = launch(&e, Arc::new(FakeProvider::default()), None);
        l.text.cost = |store, id, _, at| {
            let log = store.read_log(id).unwrap();
            assert!(at < log.last().unwrap().ts);
            Ok(test_cost(Decimal::new(1, 2), false))
        };
        let mut c = chat(l);
        let (tx, rx) = mpsc::channel();
        let hold = tokio::task::spawn_blocking(move || rx.recv_timeout(Duration::from_secs(10)));
        c.send("/cost");
        let ctl = c.app.ctl.as_mut().unwrap();
        ctl.model = ModelRef {
            provider: ProviderId::OpenAi,
            model: "gpt-6-luna".into(),
        };
        ctl.store
            .append(
                &ctl.lock,
                &fusor_protocol::LogEvent::SessionResumed {
                    model: ctl.model.clone(),
                    fusor_version: "test".into(),
                },
            )
            .unwrap();
        tx.send(()).unwrap();
        hold.await.unwrap().unwrap();
        c.app.finish_costs().await;
        c.draw().unwrap();
        let text = c
            .committed()
            .join(" ")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        assert!(text.contains("Lead Opus 5.5 $0.01 Sidekick None"), "{text}");
        c.quit().await;
    });
}

#[tokio::test]
async fn a_slow_cost_read_keeps_input_and_redraw_live_and_replies_once_to_its_chat() {
    use crate::tests::end;
    use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
    use fusor_agent::HeldProvider;
    use std::sync::{Mutex, mpsc};
    use std::time::Duration;

    static RELEASE: Mutex<Option<mpsc::Receiver<()>>> = Mutex::new(None);
    let (tx, rx) = mpsc::channel();
    *RELEASE.lock().unwrap() = Some(rx);
    let e = env();
    let provider = Arc::new(HeldProvider::indexed(vec![end("held")], vec![]));
    let mut l = launch(&e, provider.clone(), None);
    l.text.cost = |_, _, _, _| {
        let rx = RELEASE.lock().unwrap().take().unwrap();
        rx.recv_timeout(Duration::from_secs(15))
            .expect("input must continue while reading");
        Ok(test_cost(Decimal::new(19, 2), false))
    };
    let mut c = chat(l);
    c.send("start");
    provider.wait_for(0).await;
    c.send("/cost");
    assert_eq!(c.committed(), ["› start", "", "› /cost"]);
    c.send("/permissions");
    c.on_event(Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)));
    c.type_str("still typing");
    c.draw().unwrap();
    assert!(c.app.interrupting);
    assert!(c.live_region().contains("still typing"));
    assert!(!c.screen().contains("$0.19"));
    provider.wait_dropped(0).await;
    let mut other = chat(launch(&e, Arc::new(FakeProvider::default()), None));
    assert_ne!(c.id, other.id);
    assert!(
        other
            .cost_report()
            .await
            .contains("$0.01 so far in this session")
    );
    tx.send(()).unwrap();
    c.pump_until(|c| c.screen().contains("$0.19 so far in this session"))
        .await;
    c.idle().await;
    assert_eq!(
        c.screen().matches("$0.19 so far in this session").count(),
        1
    );
    let transcript = c.committed().join("\n");
    assert_eq!(transcript.matches("› /cost").count(), 1);
    assert!(transcript.contains("› /cost\n\n› /permissions\n\n  mode: default"));
    assert!(transcript.find("  mode: default").unwrap() < transcript.find("  $0.19").unwrap());
    assert!(c.app.costs.is_empty());
    other.draw().unwrap();
    assert!(!other.screen().contains("$0.19"));
    other.quit().await;
    assert_eq!(c.app.editor.text(), "still typing");
    c.app.editor = Default::default();
    c.quit().await;
}

#[tokio::test]
async fn a_charge_keeps_all_its_digits_together_when_it_fits_the_screen() {
    let e = env();
    let c = chat(launch(&e, Arc::new(FakeProvider::default()), None));
    for (amount, usd) in [
        ("$0.19", "$0.19"),
        ("Unknown ($0.19 known)", "$0.19"),
        ("$0.1234567890123456789", "$0.1234567890123456789"),
    ] {
        let line = Line::raw(format!("claude-*\u{fe0f}      {amount}"));
        let rows = [Row::report("Lead", 13, line, c.app.palette().dim)];
        for cols in usd.len() as u16..=60 {
            let lines = row_lines(&rows, cols, &c.app);
            assert!(
                lines.iter().any(|l| l.to_string().contains(usd)),
                "{cols} {lines:?}"
            );
            assert!(
                lines
                    .iter()
                    .all(|l| crate::words::line_width(l) <= usize::from(cols)),
                "{cols} {lines:?}"
            );
        }
    }
    c.quit().await;
}

#[tokio::test]
async fn a_checkpoint_without_a_model_stays_out_of_the_current_roles() {
    let e = env();
    let mut l = launch(&e, Arc::new(FakeProvider::default()), None);
    l.text.cost = |_, _, _, _| {
        let mut report = test_cost(Decimal::new(25, 2), false);
        report.total = Charge::Unknown(Some(Decimal::new(35, 2)));
        report.issue = Some("a spend checkpoint differs from the sidekick logs".into());
        report
            .rows
            .insert((CostRole::Unattributed, String::new()), amount(10));
        Ok(report)
    };
    let mut c = chat(l);
    let report = c.cost_report().await;
    assert!(report.contains("Unknown ($0.35 known)"), "{report}");
    assert!(
        report.contains("Cost is incomplete because a spend checkpoint"),
        "{report}"
    );
    assert!(
        report.contains("Lead Opus 5.5 $0.25 Sidekick None Critic None Unattributed $0.10 Prices"),
        "{report}"
    );
    c.quit().await;
}
