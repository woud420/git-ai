//! Debug-only rollout check. Never print a message, ID or raw payload.
use super::TokenSummary;
use super::durable::Report;
use super::tokens::{Legacy, TokenAccum, shorten_model};
use crate::metrics::attrs::attr_pos;
use crate::metrics::model_pricing::{pricing_for, token_cost::estimate};
use crate::metrics::pos_encoded::sparse_get_string;
use crate::model::repository::metrics_db::MetricHistoryRecord;
use crate::model::token_usage::Counts;
use std::collections::HashMap;

pub(super) fn compare(
    records: &[MetricHistoryRecord],
    covered: Option<&Report>,
    since: u32,
    now: u32,
) {
    if std::env::var("GIT_AI_USAGE_COMPARE_TOKENS").as_deref() != Ok("1") {
        return;
    }
    let result = match covered {
        None => "incomplete",
        Some(report) if matches_legacy(records, &report.tokens.0, since, now) == Some(true) => {
            "matched"
        }
        Some(_) => "mismatch",
    };
    eprintln!("token comparison {result}");
}

fn matches_legacy(
    records: &[MetricHistoryRecord],
    actual: &TokenSummary,
    since: u32,
    now: u32,
) -> Option<bool> {
    let mut legacy = Legacy::default();
    let mut prices: HashMap<String, u128> = HashMap::new();
    let mut price = |model: &str, acc: &TokenAccum| {
        let model = shorten_model(model);
        if let Some(rate) = pricing_for(&model) {
            let counts = Counts {
                input: acc.input,
                output: acc.output,
                cache_read: acc.cache_read,
                cache_write: acc.cache_creation,
                reasoning: 0,
            };
            *prices.entry(model).or_default() += estimate(counts, rate).ok()? as u128;
        }
        Some(())
    };

    for record in records.iter().filter(|r| r.event_id == 5) {
        let sid = sparse_get_string(&record.event.attrs, attr_pos::SESSION_ID)
            .flatten()
            .unwrap_or_default();
        let previous = legacy
            .codex
            .get(&sid)
            .map(|s| s.to_token_accum())
            .unwrap_or_default();
        legacy.add(record);
        // Round each increment of the legacy cumulative maximum, never a
        // session total or the sum of floating-point dollar estimates.
        if let Some(session) = legacy.codex.get(&sid) {
            let current = session.to_token_accum();
            price(
                session.model.as_deref().unwrap_or("codex"),
                &TokenAccum {
                    input: current.input.checked_sub(previous.input)?,
                    output: current.output.checked_sub(previous.output)?,
                    cache_read: current.cache_read.checked_sub(previous.cache_read)?,
                    cache_creation: 0,
                },
            )?;
        }
    }
    for (model, acc, _, _) in legacy.messages.values() {
        price(model, acc)?;
    }
    let (expected, _) = legacy.finish(now, since);
    let dollars = |cost: u128| cost as f64 / 1_000_000.0;
    Some(
        expected.by_model.len() == actual.by_model.len()
            && dollars(prices.values().sum()) == actual.estimated_cost_usd
            && expected
                .by_model
                .iter()
                .zip(&actual.by_model)
                .all(|(a, b)| {
                    a.model == b.model
                        && a.sessions == b.sessions
                        && a.input == b.input
                        && a.output == b.output
                        && a.cache_read == b.cache_read
                        && a.cache_creation == b.cache_creation
                        && prices.get(&a.model).copied().map(dollars) == b.estimated_cost_usd
                }),
    )
}
