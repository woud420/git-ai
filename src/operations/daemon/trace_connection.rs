use super::*;
use crate::error::GitAiError;
use serde_json::Value;
use std::io::Read;
use std::sync::Arc;

#[cfg(not(windows))]
pub enum TraceConnectionBootstrap {
    Continue,
    Stop,
    Eof,
}

pub struct TraceLineOutcome {
    continue_reading: bool,
    #[cfg(not(windows))]
    bootstrap_complete: bool,
}

#[cfg(not(windows))]
pub const TRACE_CONNECTION_BOOTSTRAP_MAX_LINES: usize = 8;

#[cfg(not(windows))]
pub fn bootstrap_trace_connection_actor_reader<R: Read>(
    reader: &mut TraceReader<R>,
    coordinator: Arc<ActorDaemonCoordinator>,
    observed_roots: &mut std::collections::BTreeMap<String, bool>,
) -> Result<TraceConnectionBootstrap, GitAiError> {
    for _ in 0..TRACE_CONNECTION_BOOTSTRAP_MAX_LINES {
        let line = match read_trace_line(reader, &coordinator) {
            Ok(Some(line)) => line,
            Ok(None) => return Ok(TraceConnectionBootstrap::Eof),
            Err(error) if trace_bootstrap_read_timed_out(&error) => {
                return Ok(TraceConnectionBootstrap::Continue);
            }
            Err(error) => return Err(error),
        };
        let Some(outcome) =
            process_trace_connection_line(&line, coordinator.clone(), observed_roots)?
        else {
            continue;
        };
        if !outcome.continue_reading {
            return Ok(TraceConnectionBootstrap::Stop);
        }
        if outcome.bootstrap_complete {
            return Ok(TraceConnectionBootstrap::Continue);
        }
    }
    Ok(TraceConnectionBootstrap::Continue)
}

#[cfg(not(windows))]
pub fn trace_bootstrap_read_timed_out(error: &GitAiError) -> bool {
    matches!(
        error,
        GitAiError::IoError(io_error)
            if matches!(
                io_error.kind(),
                std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
            )
    )
}

pub fn handle_trace_connection_actor_reader<R: Read>(
    mut reader: TraceReader<R>,
    coordinator: Arc<ActorDaemonCoordinator>,
    mut observed_roots: std::collections::BTreeMap<String, bool>,
) -> Result<(), GitAiError> {
    let result = (|| {
        while let Some(line) = read_trace_line(&mut reader, &coordinator)? {
            if process_trace_connection_line(&line, coordinator.clone(), &mut observed_roots)?
                .is_some_and(|outcome| !outcome.continue_reading)
            {
                break;
            }
        }
        Ok(())
    })();
    let cleanup = finalize_trace_connection_roots(coordinator, observed_roots);
    result.and(cleanup)
}

pub fn process_trace_connection_line(
    line: &str,
    coordinator: Arc<ActorDaemonCoordinator>,
    observed_roots: &mut std::collections::BTreeMap<String, bool>,
) -> Result<Option<TraceLineOutcome>, GitAiError> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    // Trace2 frames are JSON objects. Any other line is ignored like a
    // malformed one: it cannot carry an ingest sequence, and the ingest worker
    // shuts the daemon down when it receives a payload without one.
    let mut parsed = match serde_json::from_str::<Value>(trimmed) {
        Ok(value) if value.is_object() => value,
        _ => return Ok(None),
    };
    if parsed.get("event").and_then(Value::as_str)
        == Some(super::socket_health::TRACE_HEALTH_PING_EVENT)
        && parsed.get("sid").is_none()
    {
        coordinator
            .trace_health_pings_received
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        return Ok(Some(TraceLineOutcome {
            continue_reading: false,
            #[cfg(not(windows))]
            bootstrap_complete: false,
        }));
    }
    coordinator.route_child(&mut parsed)?;
    #[cfg(not(windows))]
    let event = parsed
        .get("event")
        .and_then(Value::as_str)
        .unwrap_or_default();
    #[cfg(not(windows))]
    let mut bootstrap_complete = false;
    if let Some(sid) = parsed.get("sid").and_then(Value::as_str) {
        let was_unidentified = observed_roots.is_empty();
        let root_sid = trace_root_sid(sid).to_string();
        let by_root_frame = sid == root_sid;
        // Normally def_repo gives the listener its first opportunity to
        // capture reflog offsets. A dashed script instead waits for its
        // child without that frame. Yield now so the listener can accept
        // the writer's own connection before the parent exits.
        #[cfg(not(windows))]
        if by_root_frame
            && (event == "def_repo"
                || (event == "child_start" && parsed["child_class"] == "dashed"))
        {
            bootstrap_complete = true;
        }
        match observed_roots.entry(root_sid.clone()) {
            std::collections::btree_map::Entry::Vacant(slot) => {
                slot.insert(coordinator.trace_connection_identified(&root_sid, by_root_frame)?);
            }
            std::collections::btree_map::Entry::Occupied(mut slot)
                if by_root_frame && !*slot.get() =>
            {
                slot.insert(coordinator.trace_connection_identified(&root_sid, true)?);
            }
            _ => {}
        }
        if was_unidentified {
            coordinator.trace_unidentified_connection_identified_or_closed()?;
        }
    }
    // Only enqueue payloads for mutating commands.  Read-only invocations
    // (status, diff, stash list, worktree list, …) are handled inline by
    // prepare_trace_payload_for_ingest and must not enter the serial ingest
    // queue — doing so causes the >1-minute backlog seen with IDEs that
    // issue dozens of read-only git commands per second.
    let continue_reading = !(coordinator.prepare_trace_payload_for_ingest(&mut parsed)
        && coordinator.enqueue_trace_payload(parsed).is_err());
    Ok(Some(TraceLineOutcome {
        continue_reading,
        #[cfg(not(windows))]
        bootstrap_complete,
    }))
}

fn read_trace_line<R: Read>(
    reader: &mut TraceReader<R>,
    coordinator: &ActorDaemonCoordinator,
) -> Result<Option<String>, GitAiError> {
    let result = reader.read_line();
    if let Err(GitAiError::IoError(error)) = &result
        && error.kind() == std::io::ErrorKind::InvalidData
    {
        // Losing a trace frame invalidates causal evidence just like a full
        // ingest queue. Stop admission before connection cleanup releases it.
        tracing::error!(%error, "invalid trace frame; requesting shutdown");
        coordinator.request_shutdown();
    }
    result
}

pub fn finalize_trace_connection_roots(
    coordinator: Arc<ActorDaemonCoordinator>,
    observed_roots: std::collections::BTreeMap<String, bool>,
) -> Result<(), GitAiError> {
    if observed_roots.is_empty() {
        coordinator.trace_unidentified_connection_identified_or_closed()?;
        return Ok(());
    }

    let roots = observed_roots
        .into_iter()
        .filter_map(|(root, registered)| registered.then_some(root))
        .collect::<Vec<_>>();
    if roots.is_empty() {
        return Ok(());
    }
    let close_marker_roots = coordinator.record_trace_connection_close(&roots)?;
    coordinator.enqueue_trace_connection_close_markers(close_marker_roots)
}

#[cfg(test)]
mod tests;
