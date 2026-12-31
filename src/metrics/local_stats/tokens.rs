//! Token-usage aggregation: per-message and per-session (codex) accumulation,
//! model pricing estimates, and the week-over-week spend comparison.

use crate::metrics::attrs::attr_pos;
use crate::metrics::events::session_event_pos;
use crate::metrics::local_stats::SESSION_RAW_JSON_KEY;
use crate::metrics::local_stats::types::{TokenModelStat, TokenSummary, WowSpend};
use crate::metrics::model_pricing::{ModelPricing, pricing_for};
use crate::metrics::pos_encoded::sparse_get_string;
use crate::metrics::types::MetricEvent;
use crate::model::repository::metrics_db::{MetricHistoryRecord, token_window::WEEK};
use chrono::NaiveDate;
use std::cmp::Reverse;
use std::collections::{BTreeMap, HashMap, HashSet};

use super::buckets::ts_to_local;

pub(super) type TokenReport = (TokenSummary, BTreeMap<NaiveDate, f64>);

#[derive(Default)]
pub(super) struct Legacy {
    pub(super) messages: HashMap<String, (String, TokenAccum, u32, String)>,
    pub(super) codex: HashMap<String, CodexSessionAccum>,
}

impl Legacy {
    pub(super) fn add(&mut self, record: &MetricHistoryRecord) {
        let event = &record.event;
        if sparse_get_string(&event.attrs, attr_pos::TOOL)
            .flatten()
            .as_deref()
            == Some("codex")
        {
            aggregate_codex_tokens(event, record.ts, &mut self.codex);
        } else {
            let sid = sparse_get_string(&event.attrs, attr_pos::SESSION_ID)
                .flatten()
                .unwrap_or_default();
            aggregate_session_tokens(event, record.ts, sid, &mut self.messages);
        }
    }

    pub(super) fn finish(self, now: u32, since: u32) -> TokenReport {
        build_token_summary(self.messages, self.codex, now, since)
    }
}

/// Per-model token accumulator.
#[derive(Debug, Default, Clone)]
pub(super) struct TokenAccum {
    pub(super) input: u64,
    pub(super) output: u64,
    pub(super) cache_read: u64,
    pub(super) cache_creation: u64,
}

impl std::ops::AddAssign<&TokenAccum> for TokenAccum {
    fn add_assign(&mut self, other: &TokenAccum) {
        self.input += other.input;
        self.output += other.output;
        self.cache_read += other.cache_read;
        self.cache_creation += other.cache_creation;
    }
}

/// Per-session codex accumulator. Codex reports *cumulative* session totals on
/// each `token_count` event, so we track the max of each raw field. The model
/// name arrives on a separate event (`payload.model`), captured when seen.
#[derive(Debug, Default, Clone)]
pub(super) struct CodexSessionAccum {
    pub(super) model: Option<String>,
    /// Unix timestamp of the latest token-usage event seen for this session
    /// (WoW bucketing).
    pub(super) last_usage_ts: u32,
    /// Cumulative input tokens (includes cached).
    pub(super) input_tokens: u64,
    /// Cumulative cached input tokens (subset of input_tokens).
    pub(super) cached_input_tokens: u64,
    /// Cumulative output tokens (includes reasoning).
    pub(super) output_tokens: u64,
}

impl CodexSessionAccum {
    /// Map codex token fields onto the shared `TokenAccum` schema.
    ///
    /// Codex `input_tokens` *includes* cached tokens, so non-cached input is
    /// the difference. Codex has no cache-creation concept.
    pub(super) fn to_token_accum(&self) -> TokenAccum {
        TokenAccum {
            input: self.input_tokens.saturating_sub(self.cached_input_tokens),
            output: self.output_tokens,
            cache_read: self.cached_input_tokens,
            cache_creation: 0,
        }
    }
}

fn estimate_cost(acc: &TokenAccum, pricing: &ModelPricing) -> f64 {
    (acc.input as f64 * pricing.input
        + acc.output as f64 * pricing.output
        + acc.cache_creation as f64 * pricing.cache_write
        + acc.cache_read as f64 * pricing.cache_read)
        / 1_000_000.0
}

/// Shorten a model id for display: strip a trailing "-YYYYMMDD" date snapshot
/// (e.g. "claude-haiku-4-5-20251001" -> "claude-haiku-4-5").
pub(super) fn shorten_model(model: &str) -> String {
    match model.rsplit_once('-') {
        Some((head, tail)) if tail.len() == 8 && tail.chars().all(|c| c.is_ascii_digit()) => {
            head.to_string()
        }
        _ => model.to_string(),
    }
}

/// Fold a set of message-usage entries into a per-model cost estimate (USD).
/// Used to compute each WoW half independently.
fn cost_for_message_slice(entries: impl Iterator<Item = (String, TokenAccum)>) -> f64 {
    let mut model_totals: HashMap<String, TokenAccum> = HashMap::new();
    for (model, acc) in entries {
        *model_totals.entry(model).or_default() += &acc;
    }
    model_totals
        .iter()
        .filter_map(|(model, acc)| pricing_for(model).map(|p| estimate_cost(acc, p)))
        .sum()
}

/// Returns the aggregate token summary plus a per-local-day spend map (USD),
/// derived from the same per-message / per-session data so the daily series
/// reconciles with the headline total.
pub(super) fn build_token_summary(
    message_usage: HashMap<String, (String, TokenAccum, u32, String)>,
    codex_sessions: HashMap<String, CodexSessionAccum>,
    now_ts: u32,
    since_ts: u32,
) -> (TokenSummary, BTreeMap<NaiveDate, f64>) {
    // Per-day spend, bucketed by the message/session timestamp's local date.
    let mut cost_by_day: BTreeMap<NaiveDate, f64> = BTreeMap::new();
    // Week-over-week split: "this week" = last 7 days, "last week" = 7–14 days ago.
    // Only meaningful when the query window covers at least 14 days; otherwise
    // last-week events were never fetched and last_week_cost would be 0 by
    // omission rather than by fact.
    let this_week_start = now_ts.saturating_sub(WEEK);
    let last_week_start = now_ts.saturating_sub(2 * WEEK);
    let wow_eligible = since_ts <= last_week_start;

    let mut this_week_msgs: Vec<(String, TokenAccum)> = Vec::new();
    let mut last_week_msgs: Vec<(String, TokenAccum)> = Vec::new();

    // Fold per-message (deduped, max) usage into per-model totals.
    // Key by shorten_model() so date-snapshot variants (e.g. claude-sonnet-4-6-20250101
    // and claude-sonnet-4-6-20250201) are folded into a single display row.
    let mut model_tokens: HashMap<String, TokenAccum> = HashMap::new();
    let mut model_session_ids: HashMap<String, HashSet<String>> = HashMap::new();
    for (_id, (model, acc, ts, sid)) in message_usage {
        let short = shorten_model(&model);

        if let Some(pricing) = pricing_for(&short) {
            *cost_by_day
                .entry(ts_to_local(ts).date_naive())
                .or_insert(0.0) += estimate_cost(&acc, pricing);
        }

        *model_tokens.entry(short.clone()).or_default() += &acc;

        if !sid.is_empty() {
            model_session_ids
                .entry(short.clone())
                .or_default()
                .insert(sid);
        }

        if ts >= this_week_start {
            this_week_msgs.push((short, acc));
        } else if ts >= last_week_start {
            last_week_msgs.push((short, acc));
        }
    }

    // Fold per-session codex totals into per-model totals, mapping codex's
    // field semantics onto ours: codex input_tokens *includes* cached, so the
    // non-cached input is the difference; cached maps to cache_read; codex has
    // no cache-creation concept.
    let mut this_week_codex: Vec<(String, TokenAccum)> = Vec::new();
    let mut last_week_codex: Vec<(String, TokenAccum)> = Vec::new();

    for (sid, acc) in codex_sessions {
        let model = acc.model.clone().unwrap_or_else(|| "codex".to_string());
        let short = shorten_model(&model);
        let mapped = acc.to_token_accum();

        if let Some(pricing) = pricing_for(&short) {
            *cost_by_day
                .entry(ts_to_local(acc.last_usage_ts).date_naive())
                .or_insert(0.0) += estimate_cost(&mapped, pricing);
        }

        *model_tokens.entry(short.clone()).or_default() += &mapped;
        model_session_ids
            .entry(short.clone())
            .or_default()
            .insert(sid);

        if acc.last_usage_ts >= this_week_start {
            this_week_codex.push((short, mapped));
        } else if acc.last_usage_ts >= last_week_start {
            last_week_codex.push((short, mapped));
        }
    }

    // Compute WoW spend from the two half-slices.
    let this_week_cost = cost_for_message_slice(this_week_msgs.into_iter().chain(this_week_codex));
    let last_week_cost = cost_for_message_slice(last_week_msgs.into_iter().chain(last_week_codex));

    let rows = model_tokens.into_iter().map(|(model, acc)| {
        let cost = pricing_for(&model).map(|p| estimate_cost(&acc, p));
        let sessions = model_session_ids.get(&model).map_or(0, |s| s.len() as u32);
        (model, acc, sessions, cost)
    });
    (
        finish_summary(rows, wow_eligible, this_week_cost, last_week_cost),
        cost_by_day,
    )
}

/// Formatting and order are shared across the rollout boundary.
pub(super) fn finish_summary(
    rows: impl Iterator<Item = (String, TokenAccum, u32, Option<f64>)>,
    wow_eligible: bool,
    this_week_cost: f64,
    last_week_cost: f64,
) -> TokenSummary {
    let wow_spend = if wow_eligible && (this_week_cost > 0.0 || last_week_cost > 0.0) {
        let (change_pct, new_this_week) = if last_week_cost > 0.0 {
            (
                Some((this_week_cost - last_week_cost) / last_week_cost * 100.0),
                false,
            )
        } else {
            (None, true)
        };
        Some(WowSpend {
            this_week_usd: this_week_cost,
            last_week_usd: last_week_cost,
            change_pct,
            new_this_week,
        })
    } else {
        None
    };

    let mut summary = TokenSummary::default();
    let mut by_model: Vec<TokenModelStat> = Vec::new();

    for (model, acc, sessions, cost) in rows {
        // Skip placeholder/synthetic entries that carried no real token counts.
        if acc.input == 0 && acc.output == 0 && acc.cache_read == 0 && acc.cache_creation == 0 {
            continue;
        }

        summary.input += acc.input;
        summary.output += acc.output;
        summary.cache_read += acc.cache_read;
        summary.cache_creation += acc.cache_creation;

        if let Some(c) = cost {
            summary.estimated_cost_usd += c;
        }

        let cache_total = acc.cache_read + acc.cache_creation;
        let cache_hit_ratio = if cache_total > 0 {
            Some(acc.cache_read as f64 / cache_total as f64)
        } else {
            None
        };

        by_model.push(TokenModelStat {
            model, // already shortened at insertion into model_tokens
            sessions,
            input: acc.input,
            output: acc.output,
            cache_read: acc.cache_read,
            cache_creation: acc.cache_creation,
            estimated_cost_usd: cost,
            cache_hit_ratio,
        });
    }

    by_model.sort_by(|a, b| {
        let rank =
            |m: &TokenModelStat| Reverse(m.input + m.output + m.cache_read + m.cache_creation);
        rank(a).cmp(&rank(b)).then_with(|| a.model.cmp(&b.model))
    });
    summary.by_model = by_model;
    summary.wow_spend = wow_spend;
    summary
}

/// Extract token usage from a session event's raw transcript JSON (position 0).
/// Only assistant messages carry usage. Keyed by message id, keeping the
/// field-wise max across re-emitted copies (streaming partials report lower
/// counts than the final message). `record_ts` is stored on first insertion
/// for week-over-week bucketing.
pub(super) fn aggregate_session_tokens(
    event: &MetricEvent,
    record_ts: u32,
    session_id: String,
    message_usage: &mut HashMap<String, (String, TokenAccum, u32, String)>,
) {
    debug_assert_eq!(session_event_pos::RAW_JSON, 0);
    let Some(raw) = event.values.get(SESSION_RAW_JSON_KEY) else {
        return;
    };
    let Some(message) = raw.get("message") else {
        return;
    };
    if message.get("role").and_then(|r| r.as_str()) != Some("assistant") {
        return;
    }
    let Some(usage) = message.get("usage") else {
        return;
    };
    let Some(id) = message.get("id").and_then(|i| i.as_str()) else {
        return;
    };

    let model = message
        .get("model")
        .and_then(|m| m.as_str())
        .unwrap_or("unknown")
        .to_string();

    let get = |key: &str| usage.get(key).and_then(|v| v.as_u64()).unwrap_or(0);

    let (stored_model, acc, _ts, stored_sid) =
        message_usage.entry(id.to_string()).or_insert_with(|| {
            (
                model.clone(),
                TokenAccum::default(),
                record_ts,
                session_id.clone(),
            )
        });
    // If the entry was created with an "unknown" placeholder model (e.g. from a
    // streaming partial that arrived before the final event), upgrade it now.
    if stored_model == "unknown" && model != "unknown" {
        *stored_model = model;
    }
    // Similarly, upgrade an empty session_id once a real one is available.
    if stored_sid.is_empty() && !session_id.is_empty() {
        *stored_sid = session_id;
    }
    // Field-wise max: input/cache are fixed per message; output grows while
    // streaming, so the final (largest) value is authoritative.
    acc.input = acc.input.max(get("input_tokens"));
    acc.output = acc.output.max(get("output_tokens"));
    acc.cache_read = acc.cache_read.max(get("cache_read_input_tokens"));
    acc.cache_creation = acc.cache_creation.max(get("cache_creation_input_tokens"));
}

/// Extract token usage from a codex session event. Codex emits `token_count`
/// events carrying cumulative `payload.info.total_token_usage`, and reports its
/// model on a separate event via `payload.model`. Both are keyed by session id;
/// cumulative totals are tracked as a per-session max.
pub(super) fn aggregate_codex_tokens(
    event: &MetricEvent,
    record_ts: u32,
    codex_sessions: &mut HashMap<String, CodexSessionAccum>,
) {
    let Some(session_id) = sparse_get_string(&event.attrs, attr_pos::SESSION_ID).flatten() else {
        return;
    };
    debug_assert_eq!(session_event_pos::RAW_JSON, 0);
    let Some(raw) = event.values.get(SESSION_RAW_JSON_KEY) else {
        return;
    };
    let Some(payload) = raw.get("payload") else {
        return;
    };

    let entry = codex_sessions.entry(session_id).or_default();

    // Capture the model name when it appears (not on token_count events).
    if let Some(model) = payload.get("model").and_then(|m| m.as_str())
        && entry.model.is_none()
    {
        entry.model = Some(model.to_string());
    }

    // Cumulative session totals; keep the running max.
    if let Some(usage) = payload.get("info").and_then(|i| i.get("total_token_usage")) {
        let get = |key: &str| usage.get(key).and_then(|v| v.as_u64()).unwrap_or(0);
        entry.last_usage_ts = entry.last_usage_ts.max(record_ts);
        entry.input_tokens = entry.input_tokens.max(get("input_tokens"));
        entry.cached_input_tokens = entry.cached_input_tokens.max(get("cached_input_tokens"));
        entry.output_tokens = entry.output_tokens.max(get("output_tokens"));
    }
}

#[cfg(test)]
mod pricing_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn pricing_catalog_preserves_cost_weights_and_json_shape() {
        let usage = HashMap::from([(
            "message-1".to_string(),
            (
                "claude-fable-5".to_string(),
                TokenAccum {
                    input: 1_000_000,
                    output: 1_000_000,
                    cache_read: 1_000_000,
                    cache_creation: 1_000_000,
                },
                1_000,
                "session-1".to_string(),
            ),
        )]);

        let (summary, _) = build_token_summary(usage, HashMap::new(), 1_000, 1_000);
        let json = serde_json::to_value(summary).unwrap();

        assert_eq!(json["estimated_cost_usd"], json!(73.5));
        assert_eq!(json["by_model"][0]["estimated_cost_usd"], json!(73.5));
        assert_eq!(
            json.as_object().unwrap().keys().collect::<Vec<_>>(),
            vec![
                "by_model",
                "cache_creation",
                "cache_read",
                "estimated_cost_usd",
                "input",
                "output",
                "wow_spend",
            ]
        );
    }

    #[test]
    fn pricing_fallbacks_are_bounded_to_model_tokens() {
        let fable = pricing_for("us.anthropic.claude-fable-5")
            .expect("provider-prefixed catalog model must have pricing");
        assert_eq!(fable.input, 10.0);
        assert_eq!(fable.output, 50.0);
        assert_eq!(fable.cache_read, 1.0);
        assert_eq!(fable.cache_write, 12.5);

        assert!(pricing_for("claude-opus-4-9").is_some());
        assert!(pricing_for("somegpt-5").is_none());
        assert!(pricing_for("totally-unknown-model").is_none());
    }
}
