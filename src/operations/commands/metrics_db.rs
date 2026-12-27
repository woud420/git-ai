//! Explicit maintenance of the daemon's existing metrics database.
use crate::model::daemon_control::{ControlRequest, ControlResponse, MetricsCompaction};
use crate::operations::daemon::{DaemonConfig, send_control_request_with_timeout};
use std::time::Duration;

const USAGE: &str = "Usage: git-ai metrics-db compact

Delete events older than the running daemon's retention period, even if they
were never uploaded. Reclaim storage and truncate the write-ahead log. This
can require twice the database size in free disk space. Run git-ai config
metrics_retention_days to see the configured period.";

pub(crate) fn handle(args: &[String]) {
    if args
        .iter()
        .any(|arg| matches!(arg.as_str(), "help" | "-h" | "--help"))
    {
        println!("{USAGE}");
        return;
    }
    if !matches!(args, [command] if command == "compact") {
        eprintln!("{USAGE}");
        std::process::exit(1);
    }
    match compact() {
        Ok(report) => println!(
            "metrics-db compact: deleted {} event(s) older than {} days, reclaimed space and truncated the write-ahead log",
            report.deleted, report.days
        ),
        Err(error) => {
            eprintln!("metrics-db compact: {error}");
            std::process::exit(1);
        }
    }
}

fn compact() -> Result<MetricsCompaction, String> {
    let config = DaemonConfig::from_env_or_default_paths().map_err(|error| error.to_string())?;
    let response = send_control_request_with_timeout(
        &config.control_socket_path,
        &ControlRequest::CompactMetrics,
        Duration::from_secs(1800),
    ).map_err(|error| format!(
        "could not reach the daemon or confirm completion ({error}). If stopped, run `git-ai bg start`. If outdated, update and run `git-ai bg restart`."
    ))?;
    parse_report(response)
}

fn parse_report(response: ControlResponse) -> Result<MetricsCompaction, String> {
    if !response.ok {
        let error = response
            .error
            .unwrap_or_else(|| "daemon returned an error".into());
        if error.contains("invalid control request") || error.contains("unknown variant") {
            return Err("the running daemon does not support compaction. Update git-ai and run `git-ai bg restart`.".into());
        }
        return Err(error);
    }
    response
        .data
        .and_then(|data| serde_json::from_value::<MetricsCompaction>(data).ok())
        .filter(|report| report.days > 0)
        .ok_or_else(|| {
            "daemon did not confirm compaction. Update git-ai and run `git-ai bg restart`.".into()
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_daemons_and_missing_reports_do_not_claim_success() {
        for response in [
            ControlResponse::err("invalid control request: unknown variant metrics.compact"),
            ControlResponse::ok(None, None),
            ControlResponse::ok(None, Some(serde_json::json!({"deleted":1,"days":0}))),
        ] {
            assert!(
                parse_report(response)
                    .unwrap_err()
                    .contains("git-ai bg restart")
            );
        }
        assert_eq!(
            parse_report(ControlResponse::err("disk full")).unwrap_err(),
            "disk full"
        );
    }
}
