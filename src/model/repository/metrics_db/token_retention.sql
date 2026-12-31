ALTER TABLE token_usage_sources ADD COLUMN missing_since_ms INTEGER;
CREATE INDEX token_unseen ON token_usage_sources(observed_ms) WHERE missing_since_ms IS NULL;
CREATE INDEX token_missing ON token_usage_sources(missing_since_ms) WHERE missing_since_ms IS NOT NULL;

-- A retired contribution cannot be reversed or added a second time. Keep
-- only an opaque key and the expiry of its aggregate, with no source link.
CREATE TABLE token_usage_retired (
    entry BLOB PRIMARY KEY CHECK (length(entry) = 32),
    bucket_ms INTEGER NOT NULL
) STRICT, WITHOUT ROWID;
CREATE INDEX token_retired_expiry ON token_usage_retired(bucket_ms);
CREATE TRIGGER token_retire_entry AFTER DELETE ON token_usage_entries
BEGIN
    INSERT INTO token_usage_retired(entry, bucket_ms) VALUES (OLD.entry, OLD.bucket_ms);
END;
