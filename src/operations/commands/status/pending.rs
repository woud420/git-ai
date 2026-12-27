use crate::operations::daemon::{
    DaemonConfig, control_api::ControlRequest, send_control_request_with_timeout,
};
use std::time::Duration;

pub(super) fn daemon_status() -> (
    bool,
    Option<crate::model::repository::commit_links::LinkStatus>,
) {
    let data = DaemonConfig::from_env_or_default_paths()
        .ok()
        .and_then(|config| {
            let response = send_control_request_with_timeout(
                &config.control_socket_path,
                &ControlRequest::StatusDaemon,
                Duration::from_millis(500),
            )
            .ok()?;
            response.ok.then_some(response.data).flatten()
        });
    let Some(mut data) = data else {
        return (false, crate::operations::commit_links::status());
    };
    let pending = data
        .get("checkpoints_outstanding")
        .and_then(serde_json::Value::as_u64)
        .is_some_and(|count| count > 0);
    let links = data
        .get_mut("commit_links")
        .and_then(|value| serde_json::from_value(value.take()).ok());
    (pending, links)
}
