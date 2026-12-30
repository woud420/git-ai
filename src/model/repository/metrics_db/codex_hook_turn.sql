ALTER TABLE codex_checkpoints ADD COLUMN hook_turn TEXT;

-- A native hook turn can veto a contradictory join. It cannot establish
-- a link without an independently matched, successful completion.
DROP VIEW codex_checkpoint_turns;
CREATE VIEW codex_checkpoint_turns AS
SELECT c.project, c.workspace, c.session_id, c.trace_id, c.delivery_id,
       c.conversation_id, c.tool_use_id, c.edit_kind,
       CASE WHEN c.conflict = 0 AND i.conflict = 0 AND c.edit_kind = i.edit_kind
                 AND (c.hook_turn IS NULL OR c.hook_turn = i.turn_id)
            THEN i.turn_id END AS turn_id,
       i.started_at_ms, i.completed_at_ms, i.source_id, c.conflict AS checkpoint_conflict,
       'codex.item_completed' AS evidence_source,
       min(c.observed_ts, coalesce(i.observed_ts, c.observed_ts)) AS observed_ts
FROM codex_checkpoints c
LEFT JOIN codex_completed_items i USING (project, workspace, conversation_id, tool_use_id);
