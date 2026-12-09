use crate::error::GitAiError;
use crate::metrics::local_stats::mcp::{Kind, report};

pub(super) fn print_report(
    since: u32,
    period: String,
    json: bool,
    skill_filter: Option<&str>,
    tool_filter: Option<&str>,
) -> Result<(), GitAiError> {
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
