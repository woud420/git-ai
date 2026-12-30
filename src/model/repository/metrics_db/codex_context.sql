-- Auxiliary, local evidence only. Do not recover scope from pre-migration events.
-- A native event with a known turn but no clock belongs to that turn only.
-- SQL time-window reports exclude NULL rather than assigning an import date.
ALTER TABLE skill_turns ALTER COLUMN observed_at_ms DROP NOT NULL;
ALTER TABLE skill_turns ADD COLUMN last_observed_at_ms INTEGER;
ALTER TABLE codex_completed_items ADD COLUMN read_paths TEXT;

-- Catalog paths and literal read operands use the same digest. An ambiguous
-- catalog entry stays ambiguous, including across split transcript batches.
CREATE TABLE codex_skill_catalog (
    project TEXT NOT NULL, workspace TEXT NOT NULL, conversation_id TEXT NOT NULL,
    path_hash TEXT NOT NULL, name TEXT,
    source_id INTEGER NOT NULL REFERENCES metrics(id) ON DELETE CASCADE,
    PRIMARY KEY(project, workspace, conversation_id, path_hash)
) STRICT, WITHOUT ROWID;
CREATE INDEX codex_catalog_source ON codex_skill_catalog(source_id);

-- An exporter may cover one turn but be disabled on resume. Keep only
-- positively matched tool results from a finished, authorized turn.
CREATE TABLE codex_tool_exports (
    project TEXT NOT NULL, workspace TEXT NOT NULL, conversation_id TEXT NOT NULL,
    turn_id TEXT NOT NULL, tool_use_id TEXT NOT NULL, observed_at_ms INTEGER NOT NULL,
    PRIMARY KEY(project, workspace, conversation_id, turn_id, tool_use_id)
) STRICT, WITHOUT ROWID;
CREATE INDEX codex_tool_export_expiry ON codex_tool_exports(observed_at_ms);
