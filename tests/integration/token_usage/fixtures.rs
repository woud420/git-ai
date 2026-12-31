use super::*;
use git_ai::model::repository::sqlite::open_with_memory_limits;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub(super) fn ledger(path: &str) -> (i64, i64, i64) {
    open_with_memory_limits(path)
        .unwrap()
        .query_row(
            "SELECT coalesce(sum(messages),0), coalesce(sum(input),0), coalesce(sum(output),0)
         FROM token_usage_buckets",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap()
}

// Windows resolves the Claude home from a known folder independently of HOME.
pub(super) fn claude_env<'a>(dir: &'a Path, db: &'a str) -> [(&'static str, &'a str); 2] {
    [
        ("GIT_AI_TEST_METRICS_DB_PATH", db),
        ("CLAUDE_CONFIG_DIR", dir.to_str().unwrap()),
    ]
}

pub(super) fn registry_path(repo: &TestRepo) -> PathBuf {
    repo.daemon_home_path()
        .join(".git-ai/internal/transcripts-db")
}

// Register a source at EOF for session work. Token reads have their own cursor.
pub(super) fn register(
    repo: &TestRepo,
    dir: &Path,
    id: &str,
    work_dir: Option<PathBuf>,
    age_days: u64,
) -> PathBuf {
    use git_ai::model::authorship_log_serialization::generate_session_id;
    use git_ai::operations::streams::{
        StreamRecord, StreamsDatabase, WatermarkType, sweep::StreamFormat,
    };

    let root = dir.join("projects/tokens");
    fs::create_dir_all(&root).unwrap();
    let path = root.join(format!("{id}.jsonl"));
    let now = chrono::Utc::now().timestamp_millis() as u64;
    let line = assistant("sample", 2, now).replace("fixture-session", id);
    fs::write(&path, &line).unwrap();
    let modified = std::time::SystemTime::now() - Duration::from_secs(age_days * 86400);
    File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(modified)
        .unwrap();
    let path = path.canonicalize().unwrap();
    let seconds = modified
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    let registry = StreamsDatabase::open(registry_path(repo)).unwrap();
    registry
        .insert_stream(&StreamRecord {
            session_id: generate_session_id(id, "claude"),
            stream_kind: "transcript".into(),
            tool: "claude".into(),
            stream_path: path.display().to_string(),
            stream_format: StreamFormat::ClaudeJsonl,
            watermark_type: WatermarkType::ByteOffset,
            watermark_value: line.len().to_string(),
            external_session_id: id.into(),
            external_parent_session_id: None,
            first_seen_at: seconds,
            last_processed_at: seconds,
            last_known_size: line.len() as i64,
            last_modified: Some(seconds),
            processing_errors: 0,
            last_error: None,
            repo_work_dir: work_dir.map(|dir| dir.display().to_string()),
        })
        .unwrap();
    path
}

pub(super) fn local_repo(dir: &Path, db: &str) -> TestRepo {
    TestRepo::new_with_daemon_env_and_patch(&claude_env(dir, db), |patch| {
        patch.feature_flags = Some(json!({"transcript_sweep": false}));
        patch.telemetry = Some("off".into());
    })
}
