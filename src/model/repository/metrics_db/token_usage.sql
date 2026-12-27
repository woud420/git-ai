-- These tables do not participate in metric delivery or reingestion.
CREATE TABLE token_usage_sources (
    source BLOB PRIMARY KEY CHECK (length(source) = 32),
    tool TEXT NOT NULL,
    parser TEXT NOT NULL,
    cursor BLOB NOT NULL,
    observed_ms INTEGER NOT NULL CHECK (observed_ms >= 0),
    retries INTEGER NOT NULL DEFAULT 0 CHECK (retries >= 0),
    retry_after_ms INTEGER
) STRICT, WITHOUT ROWID;

CREATE TABLE token_usage_entries (
    entry BLOB PRIMARY KEY CHECK (length(entry) = 32),
    source BLOB NOT NULL REFERENCES token_usage_sources(source),
    preceding_report BLOB CHECK (length(preceding_report) = 32),
    timestamp_ms INTEGER NOT NULL CHECK (timestamp_ms >= 0),
    bucket_ms INTEGER NOT NULL CHECK (bucket_ms = timestamp_ms / 300000 * 300000),
    model TEXT NOT NULL,
    catalog BLOB NOT NULL CHECK (length(catalog) = 32),
    input INTEGER NOT NULL CHECK (input >= 0),
    cache_read INTEGER NOT NULL CHECK (cache_read >= 0),
    cache_write INTEGER NOT NULL CHECK (cache_write >= 0),
    output INTEGER NOT NULL CHECK (output >= 0),
    reasoning INTEGER NOT NULL CHECK (reasoning >= 0),
    cost_micro_usd INTEGER CHECK (cost_micro_usd >= 0),
    revision INTEGER NOT NULL CHECK (revision > 0)
) STRICT, WITHOUT ROWID;
CREATE INDEX token_usage_by_source ON token_usage_entries(source);
CREATE INDEX token_usage_by_time ON token_usage_entries(timestamp_ms);

CREATE TABLE token_usage_buckets (
    bucket_ms INTEGER NOT NULL CHECK (bucket_ms >= 0 AND bucket_ms % 300000 = 0),
    tool TEXT NOT NULL,
    model TEXT NOT NULL,
    catalog BLOB NOT NULL CHECK (length(catalog) = 32),
    input INTEGER NOT NULL CHECK (input >= 0),
    cache_read INTEGER NOT NULL CHECK (cache_read >= 0),
    cache_write INTEGER NOT NULL CHECK (cache_write >= 0),
    output INTEGER NOT NULL CHECK (output >= 0),
    reasoning INTEGER NOT NULL CHECK (reasoning >= 0),
    cost_micro_usd INTEGER CHECK (cost_micro_usd >= 0),
    messages INTEGER NOT NULL CHECK (messages >= 0),
    revision INTEGER NOT NULL CHECK (revision > 0),
    PRIMARY KEY (bucket_ms, tool, model, catalog)
) STRICT, WITHOUT ROWID;
