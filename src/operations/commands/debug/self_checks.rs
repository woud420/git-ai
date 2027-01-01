use super::{
    DebugOptions, SKIP_TRACE2_CHECKS_FLAG, append_indented_block_with_prefix, debug_progress,
};
use crate::operations::daemon::attribution_self_check::run_attribution_self_check;
use crate::operations::daemon::self_check::{
    DiagnosticCheckResult, DiagnosticStatus, GitDiagnosticTarget,
};
use crate::operations::daemon::trace2_validation::{
    check_trace2_global_config, run_trace2_file_self_check,
};
use std::fmt::Write as _;

pub(super) struct GitDebugDiagnostics {
    target: GitDiagnosticTarget,
    trace2_config: DiagnosticCheckResult,
    attribution: DiagnosticCheckResult,
    trace2: DiagnosticCheckResult,
}

pub(super) fn collect_git_diagnostics(
    configured_git: &str,
    options: DebugOptions,
) -> Vec<GitDebugDiagnostics> {
    let targets = vec![
        GitDiagnosticTarget::new("configured git", configured_git),
        GitDiagnosticTarget::new("terminal git", "git"),
    ];

    let trace2_configs = run_trace2_checks(
        &targets,
        options.skip_trace2_checks,
        "Trace2 config check",
        "trace2 global config check skipped",
        check_trace2_global_config,
    );
    let attribution_handles: Vec<_> = targets
        .clone()
        .into_iter()
        .map(|target| {
            let label = target.label.clone();
            debug_progress(format!("starting attribution self-check for {}", label));
            std::thread::spawn(move || {
                let result = run_attribution_self_check(&target);
                debug_progress(format!(
                    "attribution self-check for {} {}",
                    label,
                    result.status.as_str()
                ));
                result
            })
        })
        .collect();
    let attributions: Vec<_> = attribution_handles
        .into_iter()
        .map(|handle| {
            handle.join().unwrap_or_else(|_| {
                DiagnosticCheckResult::failed(
                    "attribution self-check failed",
                    vec!["attribution self-check worker panicked".to_string()],
                    Vec::new(),
                )
            })
        })
        .collect();
    // Trace2 file checks temporarily rewrite global git config, so they must remain serialized.
    let trace2_checks = run_trace2_checks(
        &targets,
        options.skip_trace2_checks,
        "Trace2 file self-check",
        "trace2 file self-check skipped",
        run_trace2_file_self_check,
    );

    targets
        .into_iter()
        .zip(trace2_configs)
        .zip(attributions)
        .zip(trace2_checks)
        .map(
            |(((target, trace2_config), attribution), trace2)| GitDebugDiagnostics {
                target,
                trace2_config,
                attribution,
                trace2,
            },
        )
        .collect()
}

/// Runs `check` on each target in turn, or reports every target as skipped.
fn run_trace2_checks(
    targets: &[GitDiagnosticTarget],
    skip: bool,
    name: &str,
    skipped_summary: &str,
    check: fn(&GitDiagnosticTarget) -> DiagnosticCheckResult,
) -> Vec<DiagnosticCheckResult> {
    if skip {
        debug_progress(format!("skipping {name}s ({SKIP_TRACE2_CHECKS_FLAG})"));
        return targets
            .iter()
            .map(|_| skipped_trace2_check(skipped_summary))
            .collect();
    }
    targets
        .iter()
        .map(|target| {
            debug_progress(format!("starting {name} for {}", target.label));
            let result = check(target);
            debug_progress(format!(
                "{name} for {} {}",
                target.label,
                result.status.as_str()
            ));
            result
        })
        .collect()
}

fn skipped_trace2_check(summary: &str) -> DiagnosticCheckResult {
    DiagnosticCheckResult::skipped(
        summary,
        vec![format!("skipped by {}", SKIP_TRACE2_CHECKS_FLAG)],
    )
}

pub(super) fn append_git_diagnostics(
    out: &mut String,
    daemon: &DiagnosticCheckResult,
    diagnostics: &[GitDebugDiagnostics],
) {
    let _ = writeln!(out, "== Git Self Checks ==");
    let _ = writeln!(out, "daemon");
    append_diagnostic_check(out, "Daemon check", daemon, false);
    for diagnostic in diagnostics {
        let _ = writeln!(
            out,
            "{} (program: {})",
            diagnostic.target.label, diagnostic.target.program
        );
        append_diagnostic_check(out, "Trace2 config check", &diagnostic.trace2_config, false);
        append_diagnostic_check(
            out,
            "Attribution self-check",
            &diagnostic.attribution,
            false,
        );
        append_diagnostic_check(out, "Trace2 file self-check", &diagnostic.trace2, true);
    }
}

fn append_diagnostic_check(
    out: &mut String,
    label: &str,
    check: &DiagnosticCheckResult,
    always_show_trace2: bool,
) {
    let _ = writeln!(
        out,
        "  {}: {} - {}",
        label,
        check.status.as_str(),
        check.summary
    );
    for detail in &check.details {
        let _ = writeln!(out, "    {}", detail);
    }

    if always_show_trace2 && let Some(trace2_json) = check.trace2_json.as_ref() {
        let _ = writeln!(out, "    trace2 JSON received:");
        append_indented_block_with_prefix(out, trace2_json, "      ");
    }

    if check.status == DiagnosticStatus::Failed {
        let _ = writeln!(out, "    command log:");
        for command in &check.commands {
            let _ = writeln!(out, "      $ {}", command.command);
            if let Some(cwd) = &command.cwd {
                let _ = writeln!(out, "        cwd: {}", cwd);
            }
            let _ = writeln!(
                out,
                "        status: {}",
                if command.timed_out {
                    "<timeout>".to_string()
                } else {
                    command
                        .status
                        .map(|code| code.to_string())
                        .unwrap_or_else(|| "<unavailable>".to_string())
                }
            );
            if command.timed_out {
                let _ = writeln!(out, "        timed out: yes");
            }
            if !command.stdout.trim().is_empty() {
                let _ = writeln!(out, "        stdout:");
                append_indented_block_with_prefix(out, &command.stdout, "          ");
            }
            if !command.stderr.trim().is_empty() {
                let _ = writeln!(out, "        stderr:");
                append_indented_block_with_prefix(out, &command.stderr, "          ");
            }
        }
    }
}
