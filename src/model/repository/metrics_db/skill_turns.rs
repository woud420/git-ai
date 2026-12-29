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
    pub timestamp_ms: i64,
    pub workspace: String,
    pub project: String,
    pub prompt_id: Option<String>,
    pub explicit: bool,
    pub implicit: bool,
    pub definition: Option<SkillDefinition>,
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

    pub(crate) fn persist_skill_turns(&mut self, rows: &[SkillTurn]) -> Result<(), GitAiError> {
        let tx = self.conn.transaction()?;
        {
            let mut insert = tx.prepare_cached(
                "INSERT INTO skill_turns
                 (agent, conversation_id, turn_id, skill_scope, skill_name, observed_at_ms,
                  workspace, project, prompt_id, explicit, implicit, location, content_sha256, declared_version)
                 VALUES ('codex', ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)
                 ON CONFLICT (agent, conversation_id, turn_id, skill_scope, skill_name) DO UPDATE SET
                    explicit = max(explicit, excluded.explicit),
                    implicit = max(implicit, excluded.implicit),
                    observed_at_ms = min(observed_at_ms, excluded.observed_at_ms),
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
                    definition.and_then(|d| d.version.as_ref())
                ])?;
            }
        }
        tx.commit()?;
        Ok(())
    }
}
