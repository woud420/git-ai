//! Per-repository activity breakdown.

use crate::metrics::local_stats::compute_activity_from_records;
use crate::metrics::local_stats::types::{BucketGranularity, RepoActivitySummary, TokenSummary};
use crate::model::repository::metrics_db::MetricHistoryRecord;
use std::collections::HashMap;

/// Aggregate a pre-fetched slice of events into a per-repository breakdown.
pub(super) fn repo_summaries_from_records(
    all_records: &[MetricHistoryRecord],
    since_ts: u32,
    granularity: BucketGranularity,
    costs: Option<&HashMap<String, f64>>,
) -> Vec<RepoActivitySummary> {
    // Group records by repo_url, skipping events with no repo (NULL) — these
    // predate repo_url emission and have no meaningful identity to display.
    let mut by_repo: HashMap<&str, Vec<&MetricHistoryRecord>> = HashMap::new();
    for record in all_records {
        if let Some(ref url) = record.repo_url {
            by_repo.entry(url.as_str()).or_default().push(record);
        }
    }

    let mut summaries: Vec<RepoActivitySummary> = by_repo
        .into_iter()
        .map(|(url, records)| {
            // Only spend is exposed per repo. Never fall back independently
            // for repositories with no priced entries.
            let report = costs.map(|by_repo| {
                (
                    TokenSummary {
                        estimated_cost_usd: by_repo.get(url).copied().unwrap_or_default(),
                        ..Default::default()
                    },
                    Default::default(),
                )
            });
            let stats = compute_activity_from_records(
                &records,
                since_ts,
                String::new(),
                granularity,
                report,
            );
            RepoActivitySummary {
                repo_url: url.to_string(),
                ai_lines: stats.commits.ai_lines,
                commits: stats.commits.total,
                sessions: stats.sessions.total,
                estimated_cost_usd: stats.tokens.estimated_cost_usd,
            }
        })
        .collect();

    summaries.sort_by_key(|s| std::cmp::Reverse(s.ai_lines));
    summaries
}
