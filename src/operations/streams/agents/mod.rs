/// Declares a stream agent whose only state is its read batch size. `new()` and
/// `Default` use `agent::DEFAULT_BATCH_SIZE`; unit tests can shrink it with
/// `with_batch_size` to exercise paging.
macro_rules! batch_sized_agent {
    ($(#[$meta:meta])* $name:ident) => {
        $(#[$meta])*
        pub struct $name {
            batch_size: usize,
        }

        impl $name {
            pub fn new() -> Self {
                Self {
                    batch_size: $crate::operations::streams::agent::DEFAULT_BATCH_SIZE,
                }
            }

            #[cfg(test)]
            pub fn with_batch_size(batch_size: usize) -> Self {
                Self { batch_size }
            }
        }

        impl Default for $name {
            fn default() -> Self {
                Self::new()
            }
        }
    };
}

mod amp;
pub mod claude;
mod codex;
pub(crate) mod codex_skills;
mod continue_cli;
mod copilot;
mod copilot_cli;
pub mod copilot_otel;
mod cursor;
mod discovery;
mod droid;
mod gemini;
pub mod opencode;
mod pi;
#[cfg(test)]
pub(crate) mod test_support;
mod windsurf;

pub use amp::AmpAgent;
pub use claude::ClaudeAgent;
pub use codex::CodexAgent;
pub use continue_cli::ContinueAgent;
pub use copilot::CopilotAgent;
pub use copilot_cli::CopilotCliAgent;
pub use cursor::CursorAgent;
pub use droid::DroidAgent;
pub use gemini::GeminiAgent;
pub use opencode::OpenCodeAgent;
pub use pi::PiAgent;
pub use windsurf::WindsurfAgent;

use crate::operations::streams::agent::Agent;

const ALL_AGENT_TYPES: &[&str] = &[
    "claude",
    "cursor",
    "droid",
    "copilot",
    "copilot-cli",
    "gemini",
    "continue-cli",
    "windsurf",
    "codex",
    "amp",
    "opencode",
    "pi",
];

/// Get an agent implementation by type name.
///
/// Returns None for agents without sweep/read support (e.g., "human", "mock_ai").
pub fn get_agent(agent_type: &str) -> Option<Box<dyn Agent>> {
    match agent_type {
        "claude" => Some(Box::new(ClaudeAgent::new())),
        "cursor" => Some(Box::new(CursorAgent::new())),
        "droid" => Some(Box::new(DroidAgent::new())),
        "copilot" | "github-copilot" => Some(Box::new(CopilotAgent::new())),
        "copilot-cli" | "github-copilot-cli" => Some(Box::new(CopilotCliAgent::new())),
        "gemini" => Some(Box::new(GeminiAgent::new())),
        "continue-cli" => Some(Box::new(ContinueAgent::new())),
        "windsurf" => Some(Box::new(WindsurfAgent::new())),
        "codex" => Some(Box::new(CodexAgent::new())),
        "amp" => Some(Box::new(AmpAgent::new())),
        "opencode" => Some(Box::new(OpenCodeAgent::new())),
        "pi" => Some(Box::new(PiAgent::new())),
        _ => None,
    }
}

/// Get all registered agents as (type_name, agent) pairs.
pub fn get_all_agents() -> Vec<(String, Box<dyn Agent>)> {
    ALL_AGENT_TYPES
        .iter()
        .filter_map(|&name| get_agent(name).map(|agent| (name.to_string(), agent)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::get_all_agents;
    use crate::operations::streams::sweep::SweepStrategy;
    use std::time::Duration;

    #[test]
    fn every_registered_agent_sweeps_on_the_default_period() {
        for (name, agent) in get_all_agents() {
            assert_eq!(
                agent.sweep_strategy(),
                SweepStrategy::Periodic(Duration::from_secs(30 * 60)),
                "{name}"
            );
        }
    }
}
