use crate::error::GitAiError;
use crate::metrics::local_stats::mcp::{Kind, per_call, report};

pub(super) fn print_report(
    since: u32,
    period: String,
    json: bool,
    skill_filter: Option<&str>,
    tool_filter: Option<&str>,
    session_id: Option<&str>,
) -> Result<(), GitAiError> {
    if let Some(session_id) = session_id {
        let report = per_call::report(since, period, session_id, skill_filter, tool_filter)?;
        if json {
            println!("{}", serde_json::to_string_pretty(&report)?);
        } else {
            print_calls(report);
        }
        return Ok(());
    }
    let mut report = report(since, period)?;
    report.filter(skill_filter, tool_filter);
    if json {
        println!("{}", serde_json::to_string_pretty(&report)?);
        return Ok(());
    }
    println!("MCP usage ({})", report.period_label);
    if report.calls.is_empty() && report.relationships.is_empty() {
        println!("No matching MCP activity recorded.");
    }
    for row in report.calls {
        let counts = row.counts;
        println!(
            "  {} {:?} / {:?}  {} calls in {} sessions ({} completed, {} failed, {} unknown)",
            row.tool.agent,
            row.tool.server,
            row.tool.tool,
            counts.calls,
            counts.sessions,
            counts.completed,
            counts.failed,
            counts.unknown,
        );
    }
    for row in report.relationships {
        let link = row.relationship;
        let label = match link.kind {
            Kind::SkillAttributedCall => "skill-attributed calls",
            Kind::McpAttributedSkillInvocation => "MCP-attributed skill invocations",
            Kind::SkillReadBeforeMcp => "turns with the skill read before the MCP call",
            Kind::McpBeforeSkillRead => "turns with the MCP result before the skill read",
            Kind::Undetermined => "turns with undetermined skill/MCP order",
            Kind::SameTurn => "distinct turns using both",
        };
        let scope = link.scope.map(|s| format!(" ({s:?})")).unwrap_or_default();
        println!(
            "  {} {:?} / {:?}  skill {:?}{}  {}  {}",
            link.tool.agent, link.tool.server, link.tool.tool, link.skill, scope, label, row.count,
        );
    }
    Ok(())
}

fn print_calls(report: per_call::Report) {
    println!(
        "MCP calls for {:?} ({})",
        report.session_id, report.period_label
    );
    if report.calls.is_empty() {
        println!("No matching MCP calls recorded.");
    }
    for call in report.calls {
        let time = call
            .started_at_ms
            .and_then(chrono::DateTime::from_timestamp_millis)
            .map(|t| t.to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
            .unwrap_or_else(|| "time unknown".into());
        println!(
            "  {time}  {} {:?} / {:?}  {}  {:?}",
            call.tool.agent, call.tool.server, call.tool.tool, call.status, call.call_id
        );
        if let Some(skill) = call.attributed_skill {
            println!("    Attributed skill: {skill:?}");
        }
        if call.skill_reads.is_empty() {
            println!("    No matching skill read observed in this turn.");
        }
        for read in call.skill_reads {
            let label = match read.order {
                Kind::SkillReadBeforeMcp => "Read before call",
                Kind::McpBeforeSkillRead => "Read after call",
                _ => "Order undetermined",
            };
            println!("    {label}: {:?}", read.skill);
        }
    }
}
