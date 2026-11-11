//! `fusor stats`: a session's usage and cost per model, cold resumes and unexpected cache
//! misses, all read from its log.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::str::FromStr;

use chrono::{DateTime, Utc};
use fusor_protocol::{CacheTtl, LogEvent, Usage};
use fusor_provider::pricing::{BUILTIN_PRICES, PriceTable, load_price_table, turn_cost};
use fusor_store::{LogRecord, SessionId, SessionStore};
use rust_decimal::Decimal;
use serde_json::{Value, json};

use crate::{Launch, exit};

/// Tokens and cost. `cost_usd` is `None` once anything in it has no price or the sum
/// overflows: an unknown cost is never shown as zero.
#[derive(Debug, Clone, PartialEq)]
pub struct Tally {
    pub usage: Usage,
    pub cost_usd: Option<Decimal>,
}

impl Default for Tally {
    fn default() -> Self {
        Self {
            usage: Usage::default(),
            cost_usd: Some(Decimal::ZERO),
        }
    }
}

impl Tally {
    fn add(&mut self, usage: &Usage, cost: Option<Decimal>) {
        self.usage.add(usage);
        // A sum past `Decimal::MAX`, which only a crafted log holds, is unknown too.
        self.cost_usd = self.cost_usd.zip(cost).and_then(|(a, b)| a.checked_add(b));
    }

    pub fn json(&self) -> Value {
        let u = &self.usage;
        json!({
            "input": u.input,
            "cache_write_5m": u.cache_write_5m,
            "cache_write_1h": u.cache_write_1h,
            "cache_read": u.cache_read,
            "output": u.output,
            "cost_usd": self.cost_usd.map(|c| c.to_string()),
        })
    }
}

/// A model turn after the first that read nothing from the cache.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Miss {
    /// The turn's number, counting model turns from 1.
    pub turn: u32,
    /// From the end of the previous turn to the start of this one.
    pub gap_ms: i64,
    pub ttl: CacheTtl,
    pub prefix_changed: bool,
}

/// What a session's log says about its usage and cost.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Summary {
    /// Per model as requested.
    pub models: BTreeMap<String, Tally>,
    pub total: Tally,
    /// Model turns that completed.
    pub turns: u32,
    /// Misses explained by an expired cache or a changed prefix.
    pub cold_resumes: Vec<Miss>,
    /// Misses with the same prefix inside the TTL: the cache should have hit.
    pub unexpected_misses: Vec<Miss>,
    /// Whether this was read from the log. If not, only `total.cost_usd` is known, and
    /// the counts and per-model figures are not.
    pub logged: bool,
}

impl Summary {
    /// Each completed turn counts at the `cost_usd` it logged. A failed attempt that was
    /// billed (a `ProviderError` with usage) is priced on its own, at the session's
    /// requested model, from `prices`; with no price there, the cost becomes unknown.
    pub fn from_log(records: &[LogRecord], prices: &PriceTable) -> Self {
        let mut s = Self {
            logged: true,
            ..Self::default()
        };
        let mut requested = None;
        let mut prev: Option<(DateTime<Utc>, String)> = None;
        for record in records {
            match &record.event {
                LogEvent::SessionStarted { meta } => requested = Some(meta.model.model.clone()),
                LogEvent::ModelTurn {
                    model,
                    request,
                    usage,
                    cost_usd,
                    duration_ms,
                    ..
                } => {
                    s.turns += 1;
                    s.add(model, usage, Some(*cost_usd));
                    // A duration too large to subtract leaves the start unknown, and no miss
                    // is classified for the turn.
                    let started = i64::try_from(*duration_ms)
                        .ok()
                        .and_then(chrono::TimeDelta::try_milliseconds)
                        .and_then(|d| record.ts.checked_sub_signed(d));
                    if let Some((ended, prefix)) = &prev
                        && let Some(started) = started
                        && usage.cache_read == 0
                    {
                        let miss = Miss {
                            turn: s.turns,
                            gap_ms: started
                                .signed_duration_since(*ended)
                                .num_milliseconds()
                                .max(0),
                            ttl: request.cache_ttl,
                            prefix_changed: *prefix != request.prefix.sha256,
                        };
                        if miss.prefix_changed || miss.gap_ms >= ttl_ms(miss.ttl) {
                            s.cold_resumes.push(miss);
                        } else {
                            s.unexpected_misses.push(miss);
                        }
                    }
                    prev = Some((record.ts, request.prefix.sha256.clone()));
                }
                LogEvent::ProviderError {
                    usage: Some(usage), ..
                } => {
                    let model = requested.clone().unwrap_or_default();
                    let cost = prices.lookup(&model).map(|p| turn_cost(p, usage));
                    s.add(&model, usage, cost);
                }
                _ => {}
            }
        }
        s
    }

    /// What is known when the log could not be read: the spend the session counted.
    pub fn unread(spend_usd: Decimal) -> Self {
        Self {
            total: Tally {
                usage: Usage::default(),
                cost_usd: Some(spend_usd),
            },
            ..Self::default()
        }
    }

    fn add(&mut self, model: &str, usage: &Usage, cost: Option<Decimal>) {
        self.models
            .entry(model.to_owned())
            .or_default()
            .add(usage, cost);
        self.total.add(usage, cost);
    }

    pub fn models_json(&self) -> Value {
        self.models
            .iter()
            .map(|(m, t)| (m.clone(), t.json()))
            .collect::<serde_json::Map<_, _>>()
            .into()
    }
}

fn ttl_ms(ttl: CacheTtl) -> i64 {
    match ttl {
        CacheTtl::FiveMinutes => 5 * 60 * 1000,
        CacheTtl::OneHour => 60 * 60 * 1000,
    }
}

/// The price table: built-in, with `prices.json` in the Fusor home over it.
pub fn prices(fusor_dir: &std::path::Path) -> Result<PriceTable, String> {
    load_price_table(BUILTIN_PRICES, Some(&fusor_dir.join("prices.json")))
        .map_err(|e| e.to_string())
}

/// `{"as_of": ..., "stale": ...}` for the price table today.
pub fn prices_json(prices: &PriceTable) -> Value {
    json!({
        "as_of": prices.as_of.to_string(),
        "stale": prices.is_stale(Utc::now().date_naive()),
    })
}

pub fn run(session: &str, as_json: bool) -> u8 {
    let launch = match Launch::here() {
        Ok(l) => l,
        Err(code) => return code,
    };
    let fusor_dir = &launch.paths.fusor_dir;
    let id = if session == "last" {
        match last_session(fusor_dir) {
            Some(id) => id,
            None => {
                eprintln!("fusor: no sessions in {}", fusor_dir.display());
                return exit::FAILED;
            }
        }
    } else {
        match SessionId::from_str(session) {
            Ok(id) => id,
            Err(_) => {
                eprintln!("fusor: {session:?} is not a session id or `last`");
                return exit::USAGE;
            }
        }
    };
    let prices = match prices(fusor_dir) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("fusor: {e}");
            return exit::FAILED;
        }
    };
    let records = match SessionStore::open(fusor_dir).and_then(|s| s.read_log(&id)) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("fusor: session {id}: {e}");
            return exit::FAILED;
        }
    };
    let summary = Summary::from_log(&records, &prices);
    if as_json {
        println!("{:#}", stats_json(&id, &summary, &prices));
    } else {
        print!("{}", stats_text(&id, &summary));
    }
    exit::OK
}

/// The most recent session: ids are v7 UUIDs, which sort by creation time.
fn last_session(fusor_dir: &std::path::Path) -> Option<SessionId> {
    std::fs::read_dir(fusor_dir.join("sessions"))
        .ok()?
        .filter_map(|e| e.ok()?.file_name().to_str()?.parse::<SessionId>().ok())
        .max()
}

fn miss_json(m: &Miss, with_prefix: bool) -> Value {
    let mut v = json!({
        "turn": m.turn,
        "gap_secs": m.gap_ms / 1000,
        "ttl": ttl_label(m.ttl),
    });
    if with_prefix {
        v["prefix_changed"] = json!(m.prefix_changed);
    }
    v
}

fn stats_json(id: &SessionId, s: &Summary, prices: &PriceTable) -> Value {
    json!({
        "session_id": id.to_string(),
        "turns": s.turns,
        "models": s.models_json(),
        "total": s.total.json(),
        "cold_resumes": {
            "count": s.cold_resumes.len(),
            "turns": s.cold_resumes.iter().map(|m| miss_json(m, true)).collect::<Value>(),
        },
        "unexpected_misses": s.unexpected_misses.iter().map(|m| miss_json(m, false)).collect::<Value>(),
        // Both need the sidekick model, which arrives in M1.
        "wasted_spend_usd": null,
        "lead_only_range_usd": null,
        "prices": prices_json(prices),
    })
}

fn stats_text(id: &SessionId, s: &Summary) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "Session {id}: {} model turns", s.turns);
    let _ = writeln!(
        out,
        "{:<24} {:>12} {:>12} {:>12} {:>12} {:>12} {:>14}",
        "model", "input", "write 5m", "write 1h", "cache read", "output", "cost (USD)"
    );
    let row = |out: &mut String, name: &str, t: &Tally| {
        let u = &t.usage;
        let cost = t
            .cost_usd
            .map_or_else(|| "unknown".to_owned(), |c| c.to_string());
        let _ = writeln!(
            out,
            "{name:<24} {:>12} {:>12} {:>12} {:>12} {:>12} {cost:>14}",
            u.input, u.cache_write_5m, u.cache_write_1h, u.cache_read, u.output
        );
    };
    for (model, t) in &s.models {
        row(&mut out, model, t);
    }
    row(&mut out, "total", &s.total);
    let _ = writeln!(out, "Cold resumes: {}", s.cold_resumes.len());
    for m in &s.cold_resumes {
        let why = if m.prefix_changed {
            ", prefix changed"
        } else {
            ""
        };
        let _ = writeln!(
            out,
            "  turn {}: gap {} s, TTL {}{why}",
            m.turn,
            m.gap_ms / 1000,
            ttl_label(m.ttl)
        );
    }
    let _ = writeln!(
        out,
        "Unexpected cache misses: {}",
        s.unexpected_misses.len()
    );
    for m in &s.unexpected_misses {
        let _ = writeln!(
            out,
            "  turn {}: unexpected cache miss, same prefix {} s after the last turn, inside the {} TTL",
            m.turn,
            m.gap_ms / 1000,
            ttl_label(m.ttl)
        );
    }
    out.push_str("Wasted spend: n/a until M1\nLead-only range: n/a until M1\n");
    out
}

fn ttl_label(ttl: CacheTtl) -> &'static str {
    match ttl {
        CacheTtl::FiveMinutes => "5m",
        CacheTtl::OneHour => "1h",
    }
}
