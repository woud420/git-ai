//! One decision for the whole report. A gap keeps every view on the
//! legacy calculation, including the per-repository breakdown.
use super::SESSION_RAW_JSON_KEY;
use super::buckets::ts_to_local;
use super::tokens::{TokenAccum, TokenReport, finish_summary, shorten_model};
use crate::metrics::attrs::attr_pos;
use crate::metrics::pos_encoded::sparse_get_string;
use crate::model::repository::metrics_db::MetricHistoryRecord;
use crate::model::repository::metrics_db::token_window::{TokenWindow, WEEK};
use crate::model::token_usage::{Cursor, Key, Tool};
use std::collections::{BTreeMap, HashMap, HashSet};

pub(super) struct Report {
    pub tokens: TokenReport,
    pub repo_costs: HashMap<String, f64>,
}

fn dollars(micro: u128) -> f64 {
    micro as f64 / 1_000_000.0
}

// Non-token sections still require the session events. Use only their
// identities to prove coverage and associate stored prices with repo URLs.
fn covered_costs(
    window: &TokenWindow,
    records: &[MetricHistoryRecord],
) -> Option<HashMap<String, f64>> {
    let mut seen = HashSet::new();
    let mut costs = HashMap::new();
    for record in records.iter().filter(|r| r.event_id == 5) {
        let event = &record.event;
        let Some(raw) = event.values.get(SESSION_RAW_JSON_KEY) else {
            continue;
        };
        let tool = if raw["message"]["role"] == "assistant" && raw["message"].get("usage").is_some()
        {
            Tool::Claude
        } else if raw["payload"]["info"].get("total_token_usage").is_some() {
            Tool::Codex
        } else {
            continue;
        };
        let provider = sparse_get_string(&event.attrs, attr_pos::TOOL).flatten()?;
        if !matches!(
            (provider.as_str(), tool),
            ("claude", Tool::Claude) | ("codex", Tool::Codex)
        ) {
            return None;
        }
        let session = sparse_get_string(&event.attrs, attr_pos::EXTERNAL_SESSION_ID).flatten();
        let session = session.as_deref().or_else(|| raw["sessionId"].as_str())?;
        let key = Cursor::new(tool, session)?.logical_key(raw)?;
        let detail = window.entries.get(&key)?;
        if let Some(url) = &record.repo_url
            && seen.insert(key)
        {
            *costs.entry(url.clone()).or_insert(0u128) +=
                u128::from(detail.cost.unwrap_or_default());
        }
    }
    Some(
        costs
            .into_iter()
            .map(|(url, cost)| (url, dollars(cost)))
            .collect(),
    )
}

#[derive(Default)]
struct Model {
    tokens: TokenAccum,
    sessions: HashSet<Key>,
    cost: Option<u128>,
}

pub(super) fn report(
    window: TokenWindow,
    records: &[MetricHistoryRecord],
    since: u32,
    now: u32,
) -> Option<Report> {
    let repo_costs = covered_costs(&window, records)?;
    let mut models: HashMap<String, Model> = HashMap::new();
    for entry in window.entries.into_values() {
        models
            .entry(shorten_model(&entry.model))
            .or_default()
            .sessions
            .insert(entry.source);
    }
    let mut daily = BTreeMap::new();
    let (mut this_week, mut last_week, mut total) = (0, 0, 0);
    for bucket in window.buckets {
        let model = models.get_mut(&shorten_model(&bucket.model))?;
        model.tokens.input += bucket.counts.input;
        model.tokens.output += bucket.counts.output;
        model.tokens.cache_read += bucket.counts.cache_read;
        model.tokens.cache_creation += bucket.counts.cache_write;
        if let Some(micro) = bucket.cost {
            let cost = u128::from(micro);
            *model.cost.get_or_insert(0) += cost;
            total += cost;
            *daily
                .entry(ts_to_local(bucket.ts).date_naive())
                .or_insert(0u128) += cost;
            if bucket.ts >= now.saturating_sub(WEEK) {
                this_week += cost;
            } else if bucket.ts >= now.saturating_sub(2 * WEEK) {
                last_week += cost;
            }
        }
    }

    let rows = models.into_iter().map(|(name, model)| {
        (
            name,
            model.tokens,
            model.sessions.len() as u32,
            model.cost.map(dollars),
        )
    });
    let mut summary = finish_summary(
        rows,
        since <= now.saturating_sub(2 * WEEK),
        dollars(this_week),
        dollars(last_week),
    );
    // Convert once per displayed total, including when many models are present.
    summary.estimated_cost_usd = dollars(total);
    let daily = daily
        .into_iter()
        .map(|(day, cost)| (day, dollars(cost)))
        .collect();
    Some(Report {
        tokens: (summary, daily),
        repo_costs,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::repository::metrics_db::{MetricsDatabase, TokenBatch};
    use crate::model::token_usage::{Counts, Entry};

    #[test]
    fn period_and_week_boundaries_split_only_the_intersecting_buckets() {
        let (mut db, _dir) = MetricsDatabase::new_temp_for_tests().unwrap();
        let now = 1_800_000_059;
        let since = now - 30 * 86_400;
        let cursor = Cursor::new(Tool::Claude, "session").unwrap();
        let mut end = cursor.clone();
        end.at_end = true;
        end.offset = 100;
        // Place one entry a millisecond before and one exactly at each
        // inclusive lower bound. All three pairs share a five-minute bucket.
        let entries = [since, now - 2 * WEEK, now - WEEK]
            .into_iter()
            .flat_map(|s| {
                let ms = u64::from(s) * 1000;
                [ms - 1, ms]
            })
            .enumerate()
            .map(|(i, timestamp_ms)| Entry {
                timestamp_ms,
                key: [i as u8; 32],
                model: "test".into(),
                counts: Counts {
                    input: 1,
                    ..Default::default()
                },
            })
            .collect();
        let batch = TokenBatch::prepare(
            cursor,
            None,
            end,
            entries,
            u64::from(now) * 1000,
            [0; 32],
            |_| Ok(Some(1)),
        )
        .unwrap();
        db.store_token_batch(&batch).unwrap();

        let load = |start, filter| db.usage_history(start, now, filter, &[5]).unwrap().1;
        let report = report(load(since, None).unwrap(), &[], since, now).unwrap();
        let (summary, daily) = report.tokens;
        assert_eq!(summary.input, 5);
        assert_eq!(summary.by_model[0].sessions, 1);
        assert_eq!(summary.estimated_cost_usd, 0.000005);
        assert_eq!(daily.len(), 3);
        let wow = summary.wow_spend.unwrap();
        assert_eq!(wow.this_week_usd, 0.000001);
        assert_eq!(wow.last_week_usd, 0.000002);
        assert_eq!(wow.change_pct, Some(-50.0));
        assert!(load(since, Some("repo")).is_none());
        assert!(load(0, None).is_none());
    }
}
