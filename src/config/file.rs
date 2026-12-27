#[cfg(any(test, feature = "test-support"))]
mod test_patch;
#[cfg(any(test, feature = "test-support"))]
use test_patch::apply_test_config_patch;

use std::collections::HashMap;
use std::env;
use std::fs;
use std::path::PathBuf;
use std::str::FromStr;

mod git_binary;
pub use git_binary::is_real_git_candidate;
#[cfg(all(test, unix))]
pub(crate) use git_binary::path_is_git_ai_binary;

mod git_path;
use git_path::resolve_git_path;

mod schema;
#[cfg(any(test, feature = "test-support"))]
pub use schema::ConfigPatch;
pub use schema::{CodexHooksFormat, FileConfig, UpdateChannel};

use glob::Pattern;

use crate::feature_flags::FeatureFlags;
use crate::operations::mdm::paths::git_ai_home_dir;

use super::notes_backend::{NotesBackendConfig, NotesBackendKind};
use super::{
    Config, DEFAULT_API_BASE_URL, DEFAULT_MAX_CHECKPOINT_FILE_SIZE_BYTES,
    DEFAULT_MAX_CHECKPOINT_TOTAL_LINES, DEFAULT_MAX_CHECKPOINT_TOTAL_SIZE_BYTES,
    MAX_DAEMON_MEMORY_LIMIT_MB,
};

#[cfg(any(test, feature = "test-support"))]
use std::sync::RwLock;

#[cfg(any(test, feature = "test-support"))]
pub(crate) static TEST_FEATURE_FLAGS_OVERRIDE: RwLock<Option<FeatureFlags>> = RwLock::new(None);

pub(crate) fn load_file_config() -> Option<FileConfig> {
    let data = fs::read(config_file_path()?).ok()?;
    parse_file_config_bytes(&data).ok()
}

/// Master telemetry switch resolution: off unless explicitly enabled via the
/// `telemetry` key ("on"/"off") or the legacy `telemetry_oss` key ("on").
pub(crate) fn resolve_telemetry_enabled(telemetry: Option<&str>, legacy_oss: Option<&str>) -> bool {
    match telemetry.map(str::trim) {
        Some("on") => true,
        Some("off") => false,
        Some(other) => {
            eprintln!("Warning: Invalid telemetry value '{}', using 'off'", other);
            false
        }
        None => legacy_oss.map(str::trim) == Some("on"),
    }
}

/// Strip a leading UTF-8 byte-order mark (`EF BB BF`, the encoding of
/// `'\u{feff}'`) from `data`, if present. Shared by config-file parsing
/// (Windows PowerShell 5.1 writes UTF-8 with BOM by default for
/// `Out-File -Encoding UTF8`) and checkpoint hook-input decoding, both of
/// which need to tolerate BOM-prefixed input.
pub(crate) fn strip_utf8_bom(data: &[u8]) -> &[u8] {
    data.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(data)
}

pub(crate) fn parse_file_config_bytes(data: &[u8]) -> Result<FileConfig, serde_json::Error> {
    serde_json::from_slice::<FileConfig>(strip_utf8_bom(data))
}

pub fn config_file_path() -> Option<PathBuf> {
    Some(git_ai_home_dir().join("config.json"))
}

/// Load the raw file config
pub fn load_file_config_public() -> Result<FileConfig, String> {
    let path =
        config_file_path().ok_or_else(|| "Could not determine config file path".to_string())?;

    load_file_config_at(&path)
}

pub(crate) fn load_file_config_at(path: &std::path::Path) -> Result<FileConfig, String> {
    let data = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error)
            if error.kind() == std::io::ErrorKind::NotFound
                && path
                    .symlink_metadata()
                    .is_err_and(|failure| failure.kind() == std::io::ErrorKind::NotFound) =>
        {
            return Ok(FileConfig::default());
        }
        Err(error) => return Err(format!("Failed to read config file: {error}")),
    };

    parse_file_config_bytes(&data).map_err(|e| format!("Failed to parse config file: {}", e))
}

/// Save the file config
pub fn save_file_config(config: &FileConfig) -> Result<(), String> {
    let path =
        config_file_path().ok_or_else(|| "Could not determine config file path".to_string())?;

    let json = serde_json::to_string_pretty(config)
        .map_err(|e| format!("Failed to serialize config: {}", e))?;

    // Replaced by rename: a concurrent load never sees a partial file (which
    // would silently fall back to defaults and stop collection).
    crate::atomic_write::write_atomic(&path, json.as_bytes())
        .map_err(|e| format!("Failed to write config file: {}", e))
}

pub(crate) fn build_config() -> Config {
    // A missing or unreadable file behaves like an empty one.
    let file_cfg = load_file_config().unwrap_or_default();
    let exclude_prompts_in_repositories = compile_glob_field(
        file_cfg.exclude_prompts_in_repositories,
        "exclude_prompts_in_repositories",
    );
    let include_prompts_in_repositories = compile_glob_field(
        file_cfg.include_prompts_in_repositories,
        "include_prompts_in_repositories",
    );
    let allowed_repositories =
        compile_glob_field(file_cfg.allowed_repositories, "allowed_repositories");
    let exclude_repositories =
        compile_glob_field(file_cfg.exclude_repositories, "exclude_repositories");
    let telemetry_oss_disabled = file_cfg.telemetry_oss.as_deref() == Some("off");
    let telemetry_enabled = resolve_telemetry_enabled(
        file_cfg.telemetry.as_deref(),
        file_cfg.telemetry_oss.as_deref(),
    );
    let telemetry_enterprise_dsn = file_cfg.telemetry_enterprise_dsn.filter(|s| !s.is_empty());

    // Default to disabled (true) unless this is an OSS build
    // OSS builds set OSS_BUILD env var at compile time to "1", which enables auto-updates by default
    let auto_update_flags_default_disabled = option_env!("OSS_BUILD") != Some("1");

    let disable_version_checks = file_cfg
        .disable_version_checks
        .unwrap_or(auto_update_flags_default_disabled);
    let disable_auto_updates = file_cfg
        .disable_auto_updates
        .unwrap_or(auto_update_flags_default_disabled);
    let update_channel = file_cfg
        .update_channel
        .as_deref()
        .and_then(UpdateChannel::from_str)
        .unwrap_or_default();

    let git_path = resolve_git_path(file_cfg.git_path.as_deref());

    // Build feature flags from file config
    let feature_flags = build_feature_flags(file_cfg.feature_flags);

    // Env var wins over the config file, like every other setting
    let api_base_url = env_or_file(
        "GIT_AI_API_BASE_URL",
        file_cfg.api_base_url,
        DEFAULT_API_BASE_URL.to_string(),
    );

    // Get prompt_storage setting (defaults to "local": prompts stay on this
    // machine unless the user explicitly opts into "notes" or "default"/CAS)
    // Valid values: "default", "notes", "local"
    let prompt_storage = file_cfg
        .prompt_storage
        .unwrap_or_else(|| "local".to_string());
    let prompt_storage = match prompt_storage.as_str() {
        "default" | "notes" | "local" => prompt_storage,
        other => {
            eprintln!(
                "Warning: Invalid prompt_storage value '{}', using 'local'",
                other
            );
            "local".to_string()
        }
    };

    // Get default_prompt_storage setting (fallback for repos not in include list)
    // Valid values: "default", "notes", "local", or None (defaults to "local")
    let default_prompt_storage = file_cfg.default_prompt_storage.and_then(|s| {
        if matches!(s.as_str(), "default" | "notes" | "local") {
            Some(s)
        } else {
            eprintln!(
                "Warning: Invalid default_prompt_storage value '{}', ignoring",
                s
            );
            None
        }
    });

    // Get API key from env var or config file (env var takes precedence)
    let api_key = env::var("GIT_AI_API_KEY")
        .ok()
        .filter(|s| !s.is_empty())
        .or_else(|| file_cfg.api_key.filter(|s| !s.is_empty()));

    // Get quiet setting (defaults to false)
    let quiet = file_cfg.quiet.unwrap_or(false);

    let allow_superuser = file_cfg.allow_superuser.unwrap_or(false);

    let author = file_cfg.author.unwrap_or_default().normalized();

    // Build custom attributes: file config as base, env var overrides
    let custom_attributes = build_custom_attributes(file_cfg.custom_attributes);

    let git_ai_hooks = file_cfg
        .git_ai_hooks
        .unwrap_or_default()
        .into_iter()
        .filter_map(|(hook_name, commands)| {
            let hook_name = hook_name.trim().to_string();
            if hook_name.is_empty() {
                return None;
            }

            let commands: Vec<String> = commands
                .into_iter()
                .map(|command| command.trim().to_string())
                .filter(|command| !command.is_empty())
                .collect();
            if commands.is_empty() {
                return None;
            }

            Some((hook_name, commands))
        })
        .collect::<HashMap<String, Vec<String>>>();

    let codex_hooks_format = file_cfg
        .codex_hooks_format
        .as_deref()
        .and_then(|value| {
            let parsed = CodexHooksFormat::from_str(value);
            if parsed.is_none() {
                eprintln!(
                    "Warning: Invalid codex_hooks_format value '{}', using 'config_toml'",
                    value
                );
            }
            parsed
        })
        .unwrap_or_default();

    // Resolve notes_backend config: env vars override file config, which overrides defaults.
    let file_backend = file_cfg.notes_backend;
    let kind_from_env = env::var("GIT_AI_NOTES_BACKEND_KIND")
        .ok()
        .and_then(|s| match s.as_str() {
            "http" => Some(NotesBackendKind::Http),
            "git_notes" | "git-notes" => Some(NotesBackendKind::GitNotes),
            "sqlite" => Some(NotesBackendKind::Sqlite),
            _ => None,
        });
    let url_from_env = env::var("GIT_AI_NOTES_BACKEND_URL").ok();

    // Unconfigured default: sqlite in production. Test builds default to
    // git_notes because in-process test code (which cannot use per-test config
    // patches without racing on process env) predates the sqlite backend and
    // asserts against refs/notes/ai; sqlite-backend behavior is covered by
    // tests that pin the kind explicitly.
    #[cfg(any(test, feature = "test-support"))]
    let unconfigured_kind = NotesBackendKind::GitNotes;
    #[cfg(not(any(test, feature = "test-support")))]
    let unconfigured_kind = NotesBackendKind::default();

    let notes_backend = NotesBackendConfig {
        kind: kind_from_env
            .or_else(|| file_backend.as_ref().map(|b| b.kind))
            .unwrap_or(unconfigured_kind),
        backend_url: url_from_env.or_else(|| file_backend.and_then(|b| b.backend_url)),
    };

    // Transcript streaming lookback: env > file > default (7 days). 0 means unlimited (None).
    let transcript_streaming_lookback_days = Some(env_or_file(
        "GIT_AI_TRANSCRIPT_STREAMING_LOOKBACK_DAYS",
        file_cfg.transcript_streaming_lookback_days,
        7u32,
    ))
    .filter(|&v| v != 0);

    // Checkpoint content limits: env > file > defaults.
    let max_checkpoint_file_size_bytes = env_or_file(
        "GIT_AI_MAX_CHECKPOINT_FILE_SIZE_BYTES",
        file_cfg.max_checkpoint_file_size_bytes,
        DEFAULT_MAX_CHECKPOINT_FILE_SIZE_BYTES,
    );

    let max_checkpoint_total_size_bytes = env_or_file(
        "GIT_AI_MAX_CHECKPOINT_TOTAL_SIZE_BYTES",
        file_cfg.max_checkpoint_total_size_bytes,
        DEFAULT_MAX_CHECKPOINT_TOTAL_SIZE_BYTES,
    );

    let max_checkpoint_total_lines = env_or_file(
        "GIT_AI_MAX_CHECKPOINT_TOTAL_LINES",
        file_cfg.max_checkpoint_total_lines,
        DEFAULT_MAX_CHECKPOINT_TOTAL_LINES,
    );

    let daemon_memory_limit_mb = file_cfg
        .daemon_memory_limit_mb
        .and_then(normalize_daemon_memory_limit_mb);

    let config = Config {
        git_path,
        exclude_prompts_in_repositories,
        include_prompts_in_repositories,
        allowed_repositories,
        exclude_repositories,
        telemetry_enabled,
        telemetry_oss_disabled,
        telemetry_enterprise_dsn,
        disable_version_checks,
        disable_auto_updates,
        update_channel,
        feature_flags,
        api_base_url,
        prompt_storage,
        default_prompt_storage,
        api_key,
        quiet,
        allow_superuser,
        author,
        custom_attributes,
        git_ai_hooks,
        codex_hooks_format,
        notes_backend,
        transcript_streaming_lookback_days,
        max_checkpoint_file_size_bytes,
        max_checkpoint_total_size_bytes,
        max_checkpoint_total_lines,
        max_transcript_line_bytes: super::budgets::positive_byte_budget(
            "GIT_AI_MAX_TRANSCRIPT_LINE_BYTES",
            file_cfg.max_transcript_line_bytes,
            super::DEFAULT_MAX_TRANSCRIPT_LINE_BYTES,
        ),
        max_transcript_batch_bytes: super::budgets::positive_byte_budget(
            "GIT_AI_MAX_TRANSCRIPT_BATCH_BYTES",
            file_cfg.max_transcript_batch_bytes,
            super::DEFAULT_MAX_TRANSCRIPT_BATCH_BYTES,
        ),
        max_transcript_file_bytes: super::budgets::positive_byte_budget(
            "GIT_AI_MAX_TRANSCRIPT_FILE_BYTES",
            file_cfg.max_transcript_file_bytes,
            super::DEFAULT_MAX_TRANSCRIPT_FILE_BYTES,
        ),
        max_metrics_flush_chunk_bytes: super::budgets::positive_byte_budget(
            "GIT_AI_MAX_METRICS_FLUSH_CHUNK_BYTES",
            file_cfg.max_metrics_flush_chunk_bytes,
            super::DEFAULT_MAX_METRICS_FLUSH_CHUNK_BYTES,
        ),
        daemon_memory_limit_mb,
    };

    #[cfg(any(test, feature = "test-support"))]
    let config = {
        let mut config = config;
        apply_test_config_patch(&mut config);
        config
    };

    config
}

/// Compile a `Vec<String>` glob-pattern config field into `Vec<Pattern>`,
/// dropping (and warning about) any pattern that fails to compile.
fn compile_glob_field(patterns_opt: Option<Vec<String>>, field_name: &str) -> Vec<Pattern> {
    patterns_opt
        .unwrap_or_default()
        .into_iter()
        .filter_map(|pattern_str| {
            Pattern::new(&pattern_str)
                .map_err(|e| {
                    eprintln!(
                        "Warning: Invalid glob pattern in {} '{}': {}",
                        field_name, pattern_str, e
                    );
                })
                .ok()
        })
        .collect()
}

/// Resolve a numeric config value: env var > file config > default.
fn env_or_file<T: FromStr>(env_key: &str, file_val: Option<T>, default: T) -> T {
    env::var(env_key)
        .ok()
        .and_then(|v| v.parse::<T>().ok())
        .or(file_val)
        .unwrap_or(default)
}

/// Build custom attributes from file config and `GIT_AI_CUSTOM_ATTRIBUTES` env var.
/// Env var keys override file config keys on conflict.
fn build_custom_attributes(file_attrs: Option<HashMap<String, String>>) -> HashMap<String, String> {
    let mut attrs = file_attrs.unwrap_or_default();

    if let Ok(env_val) = env::var("GIT_AI_CUSTOM_ATTRIBUTES") {
        if let Ok(env_attrs) = serde_json::from_str::<HashMap<String, serde_json::Value>>(&env_val)
        {
            for (k, v) in env_attrs {
                match v {
                    serde_json::Value::String(s) => {
                        attrs.insert(k, s);
                    }
                    serde_json::Value::Number(n) => {
                        attrs.insert(k, n.to_string());
                    }
                    serde_json::Value::Bool(b) => {
                        attrs.insert(k, b.to_string());
                    }
                    _ => {} // silently drop arrays, objects, null
                }
            }
        } else {
            tracing::debug!("GIT_AI_CUSTOM_ATTRIBUTES is not valid JSON, ignoring");
        }
    }

    attrs
}

fn build_feature_flags(mut file_flags_value: Option<serde_json::Value>) -> FeatureFlags {
    // Backward-compatible alias: accept `feature_flags.globalGitHooks` from config files.
    if let Some(serde_json::Value::Object(ref mut flags)) = file_flags_value
        && let Some(value) = flags.get("globalGitHooks").cloned()
        && !flags.contains_key("global_git_hooks")
    {
        flags.insert("global_git_hooks".to_string(), value);
    }

    // Try to deserialize the feature flags from the JSON value
    let file_flags = file_flags_value.and_then(|value| {
        // Use from_value to deserialize, but ignore any errors and fall back to defaults
        serde_json::from_value(value).ok()
    });

    FeatureFlags::from_env_and_file(file_flags)
}

fn normalize_daemon_memory_limit_mb(limit_mb: u64) -> Option<u64> {
    if limit_mb == 0 || limit_mb > MAX_DAEMON_MEMORY_LIMIT_MB {
        eprintln!(
            "Warning: daemon_memory_limit_mb must be between 1 and {MAX_DAEMON_MEMORY_LIMIT_MB} MiB; memory monitoring is disabled"
        );
        return None;
    }
    Some(limit_mb)
}
