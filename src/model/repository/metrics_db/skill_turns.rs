use super::MetricsDatabase;
use crate::error::GitAiError;
use rusqlite::params;

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct SkillDefinition {
    pub location: String,
    pub sha256: String,
    pub version: Option<String>,
}

pub(crate) struct SkillTurn {
    pub conversation: String,
    pub turn: String,
    pub scope: String,
    pub name: String,
    pub timestamp_ms: Option<i64>,
    pub last_timestamp_ms: Option<i64>,
    pub workspace: String,
    pub project: String,
    pub prompt_id: Option<String>,
    pub explicit: bool,
    pub implicit: bool,
    pub definition: Option<SkillDefinition>,
}

#[derive(Default)]
pub(crate) struct SkillExport {
    pub skills: Vec<SkillTurn>,
    pub covered: Vec<ExportedTool>,
}

pub(crate) struct ExportedTool {
    pub project: String,
    pub workspace: String,
    pub conversation: String,
    pub turn: String,
    pub call: String,
    pub timestamp_ms: i64,
}

impl MetricsDatabase {
    pub(crate) fn codex_skills_for_turn(
        &self,
        conversation: &str,
        turn: &str,
    ) -> Result<Vec<(String, String)>, GitAiError> {
        let mut query = self.conn.prepare_cached(
            "SELECT skill_scope, skill_name FROM skill_turns
             WHERE agent='codex' AND conversation_id=?1 AND turn_id=?2",
        )?;
        let rows = query.query_map(params![conversation, turn], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub(crate) fn persist_skill_turns(
        &mut self,
        rows: &[SkillTurn],
        covered: &[ExportedTool],
    ) -> Result<(), GitAiError> {
        let tx = self.conn.transaction()?;
        {
            let mut insert = tx.prepare_cached(
                "INSERT INTO skill_turns
                 (agent, conversation_id, turn_id, skill_scope, skill_name, observed_at_ms,
                  workspace, project, prompt_id, explicit, implicit, location, content_sha256, declared_version, last_observed_at_ms)
                 VALUES ('codex', ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)
                 ON CONFLICT (agent, conversation_id, turn_id, skill_scope, skill_name) DO UPDATE SET
                    explicit = max(explicit, excluded.explicit),
                    implicit = max(implicit, excluded.implicit),
                    observed_at_ms = coalesce(min(observed_at_ms, excluded.observed_at_ms),
                                              observed_at_ms, excluded.observed_at_ms),
                    last_observed_at_ms = max(last_observed_at_ms, excluded.last_observed_at_ms),
                    prompt_id = excluded.prompt_id,
                    location = excluded.location,
                    content_sha256 = excluded.content_sha256,
                    declared_version = excluded.declared_version
                  WHERE skill_turns.project = excluded.project
                    AND skill_turns.workspace = excluded.workspace",
            )?;
            for row in rows {
                let definition = row.definition.as_ref();
                insert.execute(params![
                    row.conversation,
                    row.turn,
                    row.scope,
                    row.name,
                    row.timestamp_ms,
                    row.workspace,
                    row.project,
                    row.prompt_id,
                    row.explicit,
                    row.implicit,
                    definition.map(|d| &d.location),
                    definition.map(|d| &d.sha256),
                    definition.and_then(|d| d.version.as_ref()),
                    row.last_timestamp_ms
                ])?;
            }
        }
        if !covered.is_empty() {
            let mut insert = tx.prepare_cached(
                "INSERT INTO codex_tool_exports(project, workspace, conversation_id, turn_id,
                    tool_use_id, observed_at_ms) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT DO NOTHING",
            )?;
            for tool in covered {
                insert.execute(params![
                    tool.project,
                    tool.workspace,
                    tool.conversation,
                    tool.turn,
                    tool.call,
                    tool.timestamp_ms
                ])?;
            }
        }
        tx.commit()?;
        Ok(())
    }
}
