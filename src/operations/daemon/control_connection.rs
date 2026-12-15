//! Server side of the daemon control socket: reads requests and writes responses.

use super::checkpoint_transport::{handle_capnp_checkpoint, write_response};
use super::client_helpers::DAEMON_CONTROL_MAX_FRAME_BYTES;
use super::json_lines::read_json_line_bounded;
use super::{ActorDaemonCoordinator, ControlRequest, ControlResponse};
use crate::error::GitAiError;
#[cfg(not(windows))]
use interprocess::local_socket::prelude::*;
#[cfg(windows)]
use named_pipe::PipeServer as WindowsPipeServer;
use std::io::{BufReader, Read, Write};
use std::sync::Arc;
use std::time::Duration;

#[cfg(windows)]
pub fn handle_windows_control_pipe_connection(
    mut server: WindowsPipeServer,
    coordinator: Arc<ActorDaemonCoordinator>,
    runtime_handle: tokio::runtime::Handle,
) {
    let mut reader = BufReader::new(&mut server);
    if let Err(e) = handle_control_connection_actor_reader_with_timeout(
        &mut reader,
        coordinator,
        runtime_handle,
        |server, timeout| {
            server.set_read_timeout(timeout);
            Ok(())
        },
    ) {
        tracing::debug!(%e, "control connection error");
    }
}

#[cfg(not(windows))]
pub fn handle_control_connection_actor(
    stream: LocalSocketStream,
    coordinator: Arc<ActorDaemonCoordinator>,
    runtime_handle: tokio::runtime::Handle,
) -> Result<(), GitAiError> {
    let mut reader = BufReader::new(stream);
    handle_control_connection_actor_reader_with_timeout(
        &mut reader,
        coordinator,
        runtime_handle,
        |stream, timeout| stream.set_recv_timeout(timeout),
    )
}

pub fn handle_control_connection_actor_reader<R: Read + Write>(
    reader: &mut BufReader<R>,
    coordinator: Arc<ActorDaemonCoordinator>,
    runtime_handle: tokio::runtime::Handle,
) -> Result<(), GitAiError> {
    handle_control_connection_actor_reader_with_timeout(
        reader,
        coordinator,
        runtime_handle,
        |_, _| {
            Err(std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                "binary checkpoint bodies require a receive timeout",
            ))
        },
    )
}

fn handle_control_connection_actor_reader_with_timeout<R: Read + Write>(
    reader: &mut BufReader<R>,
    coordinator: Arc<ActorDaemonCoordinator>,
    runtime_handle: tokio::runtime::Handle,
    mut set_read_timeout: impl FnMut(&mut R, Option<Duration>) -> std::io::Result<()>,
) -> Result<(), GitAiError> {
    while let Some(line) = read_json_line_bounded(reader, DAEMON_CONTROL_MAX_FRAME_BYTES)? {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let parsed = serde_json::from_str::<ControlRequest>(trimmed);
        let encoded_bytes = line.len();
        drop(line);
        if let Ok(ControlRequest::CheckpointDeliverCapnpV1 { encoded_bytes }) = &parsed {
            handle_capnp_checkpoint(
                reader,
                &coordinator,
                &runtime_handle,
                *encoded_bytes as usize,
                &mut set_read_timeout,
            )?;
            continue;
        }
        let mut checkpoint_admission = None;
        let mut shutdown_after_response = false;
        let response = match parsed {
            Ok(req) => match coordinator.control_admission.reserve(&req, encoded_bytes) {
                Ok(admission) => {
                    checkpoint_admission = admission;
                    shutdown_after_response = matches!(req, ControlRequest::Shutdown);
                    runtime_handle.block_on(async { coordinator.handle_control_request(req).await })
                }
                Err(response) => response,
            },
            Err(e) => ControlResponse::err(format!("invalid control request: {}", e)),
        };
        let should_stop = shutdown_after_response && response.ok;
        let write_result = write_response(reader.get_mut(), &response);
        if should_stop {
            coordinator.request_stop();
        }
        write_result?;
        drop(checkpoint_admission);
    }
    Ok(())
}
