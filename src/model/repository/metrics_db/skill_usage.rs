use super::MetricsDatabase;
use rusqlite::params;
use serde::Serialize;

#[derive(Serialize)]
pub(crate) struct SkillFrequency {
    pub scope: String,
    pub name: String,
    pub distinct_turns: u64,
    pub last_used_ms: i64,
}

#[derive(Serialize)]
pub(crate) struct SkillSummary {
    pub total_observed_uses: u64,
    pub distinct_skills: usize,
    pub distinct_prompts: u64,
    pub last_used_ms: Option<i64>,
    pub skills: Vec<SkillFrequency>,
}

#[derive(Serialize)]
pub(crate) struct TurnSkill {
    pub scope: String,
    pub name: String,
    pub workspace: String,
    pub project: String,
    pub prompt_id: Option<String>,
    pub observed_at_ms: i64,
    pub explicit: bool,
    pub implicit: bool,
    pub location: Option<String>,
    pub content_sha256: Option<String>,
    pub declared_version: Option<String>,
}

impl MetricsDatabase {
    pub(crate) fn codex_skill_summary(
        &self,
        since_ms: i64,
        until_ms: i64,
        workspace: Option<&str>,
        project: Option<&str>,
    ) -> rusqlite::Result<SkillSummary> {
        const FILTER: &str = "FROM skill_turns WHERE agent = 'codex'
                AND observed_at_ms BETWEEN ?1 AND ?2
                AND (?3 IS NULL OR workspace = ?3) AND (?4 IS NULL OR project = ?4)";
        // The collector may commit new turns between queries. Count prompt links
        // and skill uses against the same snapshot.
        let tx = self.conn.unchecked_transaction()?;
        let filter = params![since_ms, until_ms, workspace, project];
        let skills = tx
            .prepare(&format!(
                "SELECT skill_scope, skill_name, count(*), max(observed_at_ms) {FILTER}
             GROUP BY skill_scope, skill_name ORDER BY count(*) DESC, skill_scope, skill_name"
            ))?
            .query_map(filter, |row| {
                Ok(SkillFrequency {
                    scope: row.get(0)?,
                    name: row.get(1)?,
                    distinct_turns: row.get(2)?,
                    last_used_ms: row.get(3)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let distinct_prompts = tx.query_row(&format!(
            "SELECT count(*) FROM (SELECT DISTINCT conversation_id, prompt_id {FILTER} AND prompt_id IS NOT NULL)"
        ),filter, |r| r.get(0))?;
        tx.commit()?;
        Ok(SkillSummary {
            total_observed_uses: skills.iter().map(|s| s.distinct_turns).sum(),
            distinct_skills: skills.len(),
            distinct_prompts,
            last_used_ms: skills.iter().map(|s| s.last_used_ms).max(),
            skills,
        })
    }

    pub(crate) fn codex_turn_skills(
        &self,
        conversation: &str,
        turn: &str,
    ) -> rusqlite::Result<Vec<TurnSkill>> {
        self.conn
            .prepare(
                "SELECT skill_scope, skill_name, workspace, project, prompt_id, observed_at_ms,
                    explicit, implicit, location, content_sha256, declared_version
             FROM skill_turns WHERE agent = 'codex' AND conversation_id = ?1 AND turn_id = ?2
             ORDER BY skill_scope, skill_name",
            )?
            .query_map(params![conversation, turn], |r| {
                Ok(TurnSkill {
                    scope: r.get(0)?,
                    name: r.get(1)?,
                    workspace: r.get(2)?,
                    project: r.get(3)?,
                    prompt_id: r.get(4)?,
                    observed_at_ms: r.get(5)?,
                    explicit: r.get(6)?,
                    implicit: r.get(7)?,
                    location: r.get(8)?,
                    content_sha256: r.get(9)?,
                    declared_version: r.get(10)?,
                })
            })?
            .collect()
    }
}
