//! Local projections of applied Codex checkpoints and completed rollout items.
//! No table is a source of upload envelopes. The two inputs can arrive
//! in either order, including in separate daemon lifetimes.
use super::MetricsDatabase;
pub use super::skill_usage::TurnSkill;
use crate::error::GitAiError;
use rusqlite::{OpenFlags, Transaction, params};
use sha2::{Digest, Sha256};

#[cfg(test)]
mod tests;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct Scope {
    pub project: String,
    pub workspace: String,
}

#[derive(Debug, Clone)]
pub(crate) struct AppliedEdit {
    pub session: String,
    pub trace: String,
    pub delivery: String,
    pub conversation: String,
    pub hook_turn: Option<String>,
    pub call: String,
    pub kind: String,
    pub observed_ts: u64,
}

pub(crate) struct CompletedItem {
    pub index: usize,
    pub call: String,
    pub turn: Option<String>,
    pub kind: Option<&'static str>,
    pub interval: Option<(i64, i64)>,
    pub read_paths: Vec<String>,
}

pub(crate) struct ItemBatch {
    pub scope: Scope,
    pub conversation: String,
    pub items: Vec<CompletedItem>,
    pub contexts: Vec<TurnContext>,
    pub catalog: Vec<(usize, String, String)>,
}

pub(crate) struct TurnContext {
    pub index: usize,
    pub turn: String,
    pub same_worktree: bool,
}

impl ItemBatch {
    fn turn_key(&self, turn: &str) -> [u8; 32] {
        Sha256::new()
            .chain_update(&self.conversation)
            .chain_update([0])
            .chain_update(turn)
            .finalize()
            .into()
    }

    fn persist_contexts(&self, tx: &Transaction<'_>, ids: &[i64]) -> rusqlite::Result<()> {
        let mut record = tx.prepare_cached(
            "INSERT INTO codex_turn_scopes(turn_key, project, workspace, source_id)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(turn_key) DO UPDATE SET project=NULL, workspace=NULL
             WHERE project IS NOT excluded.project OR workspace IS NOT excluded.workspace",
        )?;
        let mut invalidate = tx.prepare_cached(
            "DELETE FROM codex_completed_items AS i WHERE conversation_id=?1 AND turn_id=?2
             AND EXISTS (SELECT 1 FROM codex_turn_scopes s WHERE s.turn_key=?3
                         AND (s.workspace IS NOT i.workspace OR s.project IS NOT i.project))",
        )?;
        for ctx in &self.contexts {
            let key = self.turn_key(&ctx.turn);
            record.execute(params![
                key,
                ctx.same_worktree.then_some(&self.scope.project),
                ctx.same_worktree.then_some(&self.scope.workspace),
                ids[ctx.index],
            ])?;
            invalidate.execute(params![self.conversation, ctx.turn, key])?;
        }
        Ok(())
    }

    // Couple each projection to the actual retained session metric. A failed
    // transaction leaves the stream watermark untouched so the batch retries.
    pub(super) fn persist(&self, tx: &Transaction<'_>, ids: &[i64]) -> rusqlite::Result<()> {
        if !self.contexts.is_empty() {
            self.persist_contexts(tx, ids)?;
        }
        if !self.catalog.is_empty() {
            let mut record = tx.prepare_cached(
                "INSERT INTO codex_skill_catalog
                    (project, workspace, conversation_id, path_hash, name, source_id)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT(project, workspace, conversation_id, path_hash) DO UPDATE
                 SET name=NULL WHERE name IS NOT excluded.name",
            )?;
            for (index, path_hash, name) in &self.catalog {
                record.execute(params![
                    self.scope.project,
                    self.scope.workspace,
                    self.conversation,
                    path_hash,
                    name,
                    ids[*index]
                ])?;
            }
        }
        let mut insert = tx.prepare_cached(
            "INSERT INTO codex_completed_items
               (project, workspace, conversation_id, tool_use_id, turn_id, edit_kind,
                started_at_ms, completed_at_ms, source_id, observed_ts, read_paths)
             SELECT ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, id, event_ts, ?11
             FROM metrics WHERE id=?9 AND event_ts IS NOT NULL
             AND NOT EXISTS (SELECT 1 FROM codex_turn_scopes WHERE turn_key=?10
                             AND (project IS NOT ?1 OR workspace IS NOT ?2))
             ON CONFLICT(project, workspace, conversation_id, tool_use_id) DO UPDATE SET
                conflict = conflict OR turn_id IS NOT excluded.turn_id
                                    OR edit_kind IS NOT excluded.edit_kind,
                read_paths = CASE WHEN read_paths IS excluded.read_paths THEN read_paths END,
                started_at_ms = CASE WHEN started_at_ms IS excluded.started_at_ms
                                     AND completed_at_ms IS excluded.completed_at_ms
                                     THEN started_at_ms END,
                completed_at_ms = CASE WHEN started_at_ms IS excluded.started_at_ms
                                       AND completed_at_ms IS excluded.completed_at_ms
                                       THEN completed_at_ms END,
                source_id = CASE WHEN excluded.observed_ts < observed_ts
                                 THEN excluded.source_id ELSE source_id END,
                observed_ts = min(observed_ts, excluded.observed_ts)",
        )?;
        for item in &self.items {
            insert.execute(params![
                self.scope.project,
                self.scope.workspace,
                self.conversation,
                item.call,
                item.turn,
                item.kind,
                item.interval.map(|v| v.0),
                item.interval.map(|v| v.1),
                ids[item.index],
                item.turn.as_deref().map(|turn| self.turn_key(turn)),
                (!item.read_paths.is_empty())
                    .then(|| serde_json::json!(item.read_paths).to_string()),
            ])?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SkillCoverage {
    /// At least one native observation in this exact turn and worktree.
    Observed,
    /// This turn has a matching exporter tool result and no native skill row.
    Covered,
    /// No positive evidence of an exporter covering this turn.
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillRead {
    pub name: String,
    pub call: String,
    pub started_at_ms: Option<i64>,
    pub completed_at_ms: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnLink {
    pub delivery_id: String,
    pub conversation_id: String,
    pub tool_use_id: String,
    pub turn_id: String,
    pub evidence_source: String,
    pub started_at_ms: Option<i64>,
    pub completed_at_ms: Option<i64>,
    pub skills: Vec<TurnSkill>,
    pub reads: Vec<SkillRead>,
    pub prompt_id: Option<String>,
    pub coverage: SkillCoverage,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Resolution {
    Verified(Box<TurnLink>),
    Missing,
    Ambiguous,
    Unavailable,
}

const LOOKUP: &str = "
    SELECT k.key, c.delivery_id, c.conversation_id, c.tool_use_id, c.turn_id,
           c.evidence_source, c.started_at_ms, c.completed_at_ms,
           c.checkpoint_conflict, c.source_id,
           s.skill_scope, s.skill_name, s.workspace, s.project, s.prompt_id, s.observed_at_ms,
           s.explicit, s.implicit, s.location, s.content_sha256, s.declared_version,
           s.last_observed_at_ms
    FROM json_each(?3) k
    CROSS JOIN codex_checkpoint_turns c
      ON c.project=?1 AND c.workspace=?2
     AND c.session_id=json_extract(k.value, '$[0]') AND c.trace_id=json_extract(k.value, '$[1]')
     AND c.observed_ts>=?4
    LEFT JOIN skill_turns s ON s.agent='codex'
     AND s.conversation_id=c.conversation_id AND s.turn_id=c.turn_id
     AND s.workspace=c.workspace AND s.project=c.project
     AND (s.observed_at_ms IS NULL OR s.observed_at_ms>=?4*1000)
    ORDER BY k.key, s.skill_scope, s.skill_name";

// Fetch only the turns referenced by verified checkpoints. A second query
// avoids multiplying skill rows by every completion in the same turn.
const TURN_DETAILS: &str = "
    SELECT k.key, i.tool_use_id, i.edit_kind, i.started_at_ms, i.completed_at_ms,
           i.conflict, catalog.name, exported.tool_use_id
    FROM json_each(?3) k
    CROSS JOIN codex_completed_items i
      ON i.project=?1 AND i.workspace=?2
     AND i.conversation_id=json_extract(k.value,'$[0]') AND i.turn_id=json_extract(k.value,'$[1]')
     AND i.observed_ts>=?4
    LEFT JOIN json_each(i.read_paths) path
    LEFT JOIN codex_skill_catalog catalog
      ON catalog.project=?1 AND catalog.workspace=?2 AND catalog.conversation_id=i.conversation_id
     AND catalog.path_hash=path.value
     AND EXISTS (SELECT 1 FROM metrics WHERE id=catalog.source_id AND event_ts>=?4)
    LEFT JOIN codex_tool_exports exported
      ON exported.project=?1 AND exported.workspace=?2 AND exported.conversation_id=i.conversation_id
     AND exported.turn_id=i.turn_id AND exported.tool_use_id=i.tool_use_id
     AND i.edit_kind IN ('file_edit','bash')
     AND exported.observed_at_ms>=?4*1000
     AND NOT EXISTS (SELECT 1 FROM skill_turns s WHERE s.agent='codex'
                     AND s.conversation_id=i.conversation_id AND s.turn_id=i.turn_id)
    WHERE i.edit_kind='prompt' OR i.read_paths IS NOT NULL OR exported.tool_use_id IS NOT NULL
    ORDER BY k.key, i.started_at_ms IS NULL, i.started_at_ms, i.tool_use_id, catalog.name";

fn populate_turns(
    tx: &Transaction<'_>,
    scope: &Scope,
    results: &mut [Resolution],
    cutoff: u64,
) -> Result<(), GitAiError> {
    use std::collections::{BTreeMap, BTreeSet};
    let mut grouped = BTreeMap::new();
    for result in results {
        if let Resolution::Verified(link) = result {
            grouped
                .entry((link.conversation_id.clone(), link.turn_id.clone()))
                .or_insert_with(Vec::new)
                .push(link);
        }
    }
    let (keys, mut groups): (Vec<_>, Vec<_>) = grouped.into_iter().unzip();
    let mut stmt = tx.prepare_cached(TURN_DETAILS)?;
    for (chunk, links) in keys.chunks(128).zip(groups.chunks_mut(128)) {
        let mut prompts = vec![BTreeSet::new(); chunk.len()];
        let keys = serde_json::to_string(chunk)?;
        let mut rows = stmt.query(params![scope.project, scope.workspace, keys, cutoff])?;
        while let Some(row) = rows.next()? {
            let slot: usize = row.get(0)?;
            let call: String = row.get(1)?;
            let conflict: bool = row.get(5)?;
            if row.get::<_, Option<String>>(2)?.as_deref() == Some("prompt") {
                prompts[slot].insert(Some(call));
                if conflict {
                    prompts[slot].insert(None);
                }
                continue;
            }
            if conflict {
                continue;
            }
            let exported = row.get::<_, Option<String>>(7)?.is_some();
            let name: Option<String> = row.get(6)?;
            for link in &mut links[slot] {
                if exported && link.skills.is_empty() {
                    link.coverage = SkillCoverage::Covered;
                }
                if let Some(name) = &name {
                    link.reads.push(SkillRead {
                        name: name.clone(),
                        call: call.clone(),
                        started_at_ms: row.get(3)?,
                        completed_at_ms: row.get(4)?,
                    });
                }
            }
        }
        for (links, mut ids) in links.iter_mut().zip(prompts) {
            for skill in &links[0].skills {
                if skill.prompt_id.is_some() {
                    ids.insert(skill.prompt_id.clone());
                }
            }
            if ids.len() == 1 {
                let id = ids.pop_first().flatten();
                for link in links {
                    link.prompt_id = id.clone();
                }
            }
        }
    }
    Ok(())
}

impl MetricsDatabase {
    /// Readers must never create, migrate, or fall back to a different store.
    pub(crate) fn checkpoint_reader() -> Result<Self, GitAiError> {
        let conn = crate::model::repository::sqlite::open_with_flags_and_memory_limits(
            Self::database_path()?,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        Ok(Self { conn })
    }

    pub(crate) fn store_codex_checkpoints(
        &mut self,
        edits: &[(Scope, AppliedEdit)],
    ) -> Result<(), GitAiError> {
        if edits.is_empty() || self.is_fallback() {
            return Ok(());
        }
        let tx = self.conn.transaction()?;
        {
            let mut insert = tx.prepare_cached(
                "INSERT INTO codex_checkpoints
                    (project, workspace, session_id, trace_id, delivery_id, conversation_id,
                     tool_use_id, edit_kind, observed_ts, hook_turn)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
                 ON CONFLICT(project, workspace, session_id, trace_id) DO UPDATE SET
                    conflict = conflict OR delivery_id <> excluded.delivery_id
                                        OR conversation_id <> excluded.conversation_id
                                        OR tool_use_id <> excluded.tool_use_id
                                        OR edit_kind <> excluded.edit_kind
                                        OR (hook_turn IS NOT NULL AND excluded.hook_turn IS NOT NULL
                                           AND hook_turn <> excluded.hook_turn),
                    hook_turn = coalesce(hook_turn, excluded.hook_turn),
                    observed_ts = min(observed_ts, excluded.observed_ts)",
            )?;
            for (scope, edit) in edits {
                insert.execute(params![
                    scope.project,
                    scope.workspace,
                    edit.session,
                    edit.trace,
                    edit.delivery,
                    edit.conversation,
                    edit.call,
                    edit.kind,
                    edit.observed_ts,
                    edit.hook_turn,
                ])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn codex_checkpoint_turns(
        &self,
        scope: &Scope,
        keys: &[(&str, &str)],
        cutoff: u64,
    ) -> Result<Vec<Resolution>, GitAiError> {
        let mut results = vec![Resolution::Missing; keys.len()];
        let tx = self.conn.unchecked_transaction()?;
        {
            let mut stmt = tx.prepare_cached(LOOKUP)?;
            for (chunk, out) in keys.chunks(128).zip(results.chunks_mut(128)) {
                let keys = serde_json::to_string(chunk)?;
                let mut rows = stmt.query(params![scope.project, scope.workspace, keys, cutoff])?;
                while let Some(r) = rows.next()? {
                    let slot = &mut out[r.get::<_, usize>(0)?];
                    let Some(turn_id) = r.get::<_, Option<String>>(4)? else {
                        if r.get::<_, Option<bool>>(8)? == Some(true)
                            || r.get::<_, Option<i64>>(9)?.is_some()
                        {
                            *slot = Resolution::Ambiguous;
                        }
                        continue;
                    };
                    if !matches!(slot, Resolution::Verified(_)) {
                        *slot = Resolution::Verified(Box::new(TurnLink {
                            delivery_id: r.get(1)?,
                            conversation_id: r.get(2)?,
                            tool_use_id: r.get(3)?,
                            turn_id,
                            evidence_source: r.get(5)?,
                            started_at_ms: r.get(6)?,
                            completed_at_ms: r.get(7)?,
                            skills: vec![],
                            reads: vec![],
                            prompt_id: None,
                            coverage: SkillCoverage::Unknown,
                        }));
                    }
                    if let Resolution::Verified(link) = slot
                        && r.get_ref(10)? != rusqlite::types::ValueRef::Null
                    {
                        link.skills.push(TurnSkill::from_row(r, 10)?);
                        link.coverage = SkillCoverage::Observed;
                    }
                }
            }
        }
        populate_turns(&tx, scope, &mut results, cutoff)?;
        tx.commit()?;
        Ok(results)
    }
}
