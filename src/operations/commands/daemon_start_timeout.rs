use crate::operations::daemon::{DaemonConfig, daemon_log_dir};
use std::process::Child;
use std::time::Duration;

const LOG_TAIL_LINES: usize = 20;

/// Describe a `bg start` timeout, including whether the spawned daemon is
/// still running and the end of its own log. The log is found through the
/// child's PID because the PID file can still name an earlier daemon.
pub(super) fn timeout_message(
    config: &DaemonConfig,
    timeout: Duration,
    daemon: &mut Child,
) -> String {
    let state = match daemon.try_wait() {
        Ok(Some(status)) => format!("exited with {status}"),
        Ok(None) => "is still running".to_string(),
        Err(error) => format!("has an unknown state: {error}"),
    };
    let log_path = daemon_log_dir(config).join(format!("{}.log", daemon.id()));
    let log = match std::fs::read(&log_path) {
        Ok(contents) => {
            let contents = String::from_utf8_lossy(&contents);
            let lines: Vec<&str> = contents.lines().collect();
            let tail = &lines[lines.len().saturating_sub(LOG_TAIL_LINES)..];
            format!("daemon log ({}):\n{}", log_path.display(), tail.join("\n"))
        }
        Err(error) => format!("no daemon log at {}: {error}", log_path.display()),
    };
    format!(
        "timed out after {timeout:?} waiting for daemon sockets {} and {}; daemon process {} {state}\n{log}",
        config.control_socket_path.display(),
        config.trace_socket_path.display(),
        daemon.id(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    #[test]
    fn timeout_message_reports_exit_status_and_own_log_tail() {
        let home = tempfile::tempdir().unwrap();
        let config = DaemonConfig::from_home(home.path());
        // An unknown libtest flag makes this test binary exit with an error.
        let mut daemon = Command::new(std::env::current_exe().unwrap())
            .arg("--not-a-libtest-flag")
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let status = daemon.wait().unwrap();

        let without_log = timeout_message(&config, Duration::from_secs(2), &mut daemon);
        assert!(without_log.starts_with("timed out after 2s waiting for daemon sockets "));
        assert!(without_log.contains(&format!("exited with {status}")));
        assert!(without_log.contains("no daemon log at "));

        let log_dir = daemon_log_dir(&config);
        std::fs::create_dir_all(&log_dir).unwrap();
        let log: String = (1..=30).map(|n| format!("line {n}\n")).collect();
        std::fs::write(log_dir.join(format!("{}.log", daemon.id())), log).unwrap();
        std::fs::write(log_dir.join("0.log"), "earlier daemon\n").unwrap();

        let with_log = timeout_message(&config, Duration::from_secs(2), &mut daemon);
        assert!(with_log.contains("line 11\n") && with_log.ends_with("line 30"));
        assert!(!with_log.contains("line 10\n"), "{with_log}");
        assert!(!with_log.contains("earlier daemon"), "{with_log}");
    }
}
