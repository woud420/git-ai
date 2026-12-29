-- Local facts only. There is no new metric kind, payload or upload queue.
-- Each side has one durable row per identity. The view never caches a match
-- that a late, contradictory item has invalidated.
CREATE TABLE codex_checkpoints (
    project TEXT NOT NULL,
    workspace TEXT NOT NULL,
    session_id TEXT NOT NULL,
    trace_id TEXT NOT NULL,
    delivery_id TEXT NOT NULL,
    conversation_id TEXT NOT NULL,
    tool_use_id TEXT NOT NULL,
    edit_kind TEXT NOT NULL,
    observed_ts INTEGER NOT NULL,
    conflict INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (project, workspace, session_id, trace_id)
) STRICT, WITHOUT ROWID;
CREATE INDEX codex_checkpoint_expiry ON codex_checkpoints(observed_ts);

CREATE TABLE codex_completed_items (
    project TEXT NOT NULL,
    workspace TEXT NOT NULL,
    conversation_id TEXT NOT NULL,
    tool_use_id TEXT NOT NULL,
    turn_id TEXT,
    edit_kind TEXT,
    started_at_ms INTEGER,
    completed_at_ms INTEGER,
    source_id INTEGER NOT NULL REFERENCES metrics(id) ON DELETE CASCADE,
    observed_ts INTEGER NOT NULL,
    conflict INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (project, workspace, conversation_id, tool_use_id)
) STRICT, WITHOUT ROWID;
CREATE INDEX codex_item_source ON codex_completed_items(source_id);
CREATE INDEX codex_item_turn ON codex_completed_items(conversation_id, turn_id);

-- Context and completion can straddle a stream watermark. A mismatched
-- context stores only an opaque turn key, never the other worktree's path.
CREATE TABLE codex_turn_scopes (
    turn_key BLOB PRIMARY KEY,
    project TEXT,
    workspace TEXT,
    source_id INTEGER NOT NULL REFERENCES metrics(id) ON DELETE CASCADE
) STRICT, WITHOUT ROWID;
CREATE INDEX codex_scope_source ON codex_turn_scopes(source_id);

CREATE VIEW codex_checkpoint_turns AS
SELECT c.project, c.workspace, c.session_id, c.trace_id, c.delivery_id,
       c.conversation_id, c.tool_use_id, c.edit_kind,
       CASE WHEN c.conflict = 0 AND i.conflict = 0 AND c.edit_kind = i.edit_kind
            THEN i.turn_id END AS turn_id,
       i.started_at_ms, i.completed_at_ms, i.source_id, c.conflict AS checkpoint_conflict,
       'codex.item_completed' AS evidence_source,
       min(c.observed_ts, coalesce(i.observed_ts, c.observed_ts)) AS observed_ts
FROM codex_checkpoints c
LEFT JOIN codex_completed_items i USING (project, workspace, conversation_id, tool_use_id);
