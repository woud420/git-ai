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
    let matches_tool = |name: &str| tool_filter.is_none_or(|filter| filter == name);
    report
        .calls
        .retain(|row| skill_filter.is_none() && matches_tool(&row.tool.tool));
    report.relationships.retain(|row| {
        matches_tool(&row.relationship.tool.tool)
            && skill_filter.is_none_or(|name| name == row.relationship.skill)
    });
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
            Kind::SameTurn => "distinct turns using both",
        };
        let scope = link.scope.map(|s| format!(" ({s:?})")).unwrap_or_default();
        println!(
            "  {} {:?} / {:?}  skill {:?}{}  {} {}",
            link.tool.agent, link.tool.server, link.tool.tool, link.skill, scope, row.count, label,
        );
    }
    Ok(())
}
