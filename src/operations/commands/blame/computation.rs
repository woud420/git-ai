use std::collections::HashMap;
use std::fs;
use std::path::Path;

use crate::error::GitAiError;
use crate::model::authorship_log::PromptRecord;
use crate::model::authorship_log_serialization::AuthorshipLog;
#[cfg(windows)]
use crate::operations::git::path_format::normalize_to_posix;
use crate::operations::git::repository::Repository;

use super::codex_context::CodexLines;
use super::hunk_parser::prepare_blame_hunks;
use super::json_output::output_json_format;
use super::output::output_default_format;
use super::overlay::overlay_ai_authorship;
use super::porcelain::{output_incremental_format, output_porcelain_format};
use super::{BlameAnalysisResult, GitAiBlameOptions, PreparedBlameRequest};

fn historical_relative_path<'a>(
    file: &'a Path,
    workdir: &Path,
    canonical_root: &Path,
) -> Option<&'a Path> {
    if let Ok(relative) = file
        .strip_prefix(workdir)
        .or_else(|_| file.strip_prefix(canonical_root))
    {
        return Some(relative);
    }
    // A checkout alias (e.g. Windows 8.3 names) can differ from both roots.
    // Stop at the first match so a newer symlink inside the checkout cannot
    // redirect a path that belongs to the requested revision.
    let mut prefix = std::path::PathBuf::new();
    for part in file.parent()?.components() {
        prefix.push(part);
        if prefix.is_absolute()
            && prefix
                .canonicalize()
                .is_ok_and(|path| path == canonical_root)
        {
            return file.strip_prefix(prefix).ok();
        }
    }
    None
}

impl Repository {
    fn normalize_blame_file_path(
        &self,
        file_path: &str,
        at_revision: bool,
    ) -> Result<String, GitAiError> {
        let repo_root = self.workdir().map_err(|e| {
            GitAiError::Generic(format!("Repository has no working directory: {}", e))
        })?;

        // Normalize the file path to be relative to repo root.
        // This is important for AI authorship lookup which stores paths relative to repo root.
        let file_path_buf = Path::new(file_path);
        let relative_file_path = if at_revision && file_path_buf.is_absolute() {
            let outside =
                || GitAiError::Generic(format!("File '{file_path}' is outside the repository"));
            let relative =
                historical_relative_path(file_path_buf, &repo_root, self.canonical_workdir())
                    .ok_or_else(outside)?;
            // A historical path may no longer exist, or may now be a symlink.
            // Resolve ../ from a subdirectory without leaving the repository.
            let mut path = std::path::PathBuf::new();
            for component in relative.components() {
                if component == std::path::Component::ParentDir {
                    if !path.pop() {
                        return Err(outside());
                    }
                } else {
                    path.push(component);
                }
            }
            path.to_string_lossy().into_owned()
        } else if file_path_buf.is_absolute() {
            // Convert absolute path to relative path.
            // Canonicalize both paths to handle symlinks (e.g., /var -> /private/var on macOS).
            let canonical_file_path = file_path_buf.canonicalize().map_err(|e| {
                GitAiError::Generic(format!(
                    "Failed to canonicalize file path '{}': {}",
                    file_path, e
                ))
            })?;
            let canonical_repo_root = repo_root.canonicalize().map_err(|e| {
                GitAiError::Generic(format!(
                    "Failed to canonicalize repository root '{}': {}",
                    repo_root.display(),
                    e
                ))
            })?;

            canonical_file_path
                .strip_prefix(&canonical_repo_root)
                .map_err(|_| {
                    GitAiError::Generic(format!(
                        "File path '{}' is not within repository root '{}'",
                        file_path,
                        repo_root.display()
                    ))
                })?
                .to_string_lossy()
                .to_string()
        } else {
            file_path.to_string()
        };

        // Normalize path separators and leading ./.
        #[cfg(windows)]
        let relative_file_path = {
            let normalized = normalize_to_posix(&relative_file_path);
            normalized
                .strip_prefix("./")
                .unwrap_or(&normalized)
                .to_string()
        };

        #[cfg(not(windows))]
        let relative_file_path = {
            relative_file_path
                .strip_prefix("./")
                .unwrap_or(&relative_file_path)
                .to_string()
        };

        Ok(relative_file_path)
    }

    fn effective_blame_options(options: &GitAiBlameOptions) -> GitAiBlameOptions {
        // For JSON output, default to HEAD to exclude uncommitted changes
        // and use prompt hashes as names so we can correlate with prompt_records.
        if options.json {
            let mut opts = options.clone();
            if opts.newest_commit.is_none() {
                opts.newest_commit = Some("HEAD".to_string());
            }
            opts.use_prompt_hashes_as_names = true;
            opts
        } else if options.show_prompt {
            let mut opts = options.clone();
            opts.use_prompt_hashes_as_names = true;
            opts
        } else {
            options.clone()
        }
    }

    fn read_blame_file_content(
        &self,
        relative_file_path: &str,
        options: &GitAiBlameOptions,
    ) -> Result<String, GitAiError> {
        // Read file content from one of:
        // 1. Provided contents_data (from --contents flag)
        // 2. A specific commit
        // 3. The working directory
        if let Some(ref data) = options.contents_data {
            // Use pre-read contents data (from --contents stdin or file)
            Ok(String::from_utf8_lossy(data).to_string())
        } else if let Some(ref commit) = options.newest_commit {
            // Read file content from the specified commit.
            // This ensures blame is independent of which branch is checked out.
            let commit_obj = self.find_commit(commit.clone())?;
            let tree = commit_obj.tree()?;

            match tree.get_path(std::path::Path::new(relative_file_path)) {
                Ok(entry) => {
                    if let Ok(blob) = self.find_blob(entry.id()) {
                        let blob_content = blob.content().unwrap_or_default();
                        Ok(String::from_utf8_lossy(&blob_content).to_string())
                    } else {
                        Err(GitAiError::Generic(format!(
                            "File '{}' is not a blob in commit {}",
                            relative_file_path, commit
                        )))
                    }
                }
                Err(_) => Err(GitAiError::Generic(format!(
                    "File '{}' not found in commit {}",
                    relative_file_path, commit
                ))),
            }
        } else {
            // Read from working directory.
            let repo_root = self.workdir().map_err(|e| {
                GitAiError::Generic(format!("Repository has no working directory: {}", e))
            })?;
            let abs_file_path = repo_root.join(relative_file_path);

            if !abs_file_path.exists() {
                return Err(GitAiError::Generic(format!(
                    "File not found: {}",
                    abs_file_path.display()
                )));
            }

            let raw_bytes = fs::read(&abs_file_path)?;
            Ok(String::from_utf8_lossy(&raw_bytes).into_owned())
        }
    }

    pub(super) fn prepare_blame_request(
        &self,
        file_path: &str,
        options: &GitAiBlameOptions,
    ) -> Result<PreparedBlameRequest, GitAiError> {
        let options = Self::effective_blame_options(options);
        let relative_file_path = self.normalize_blame_file_path(
            file_path,
            options.show_skills && options.newest_commit.is_some(),
        )?;
        let file_content = self.read_blame_file_content(&relative_file_path, &options)?;
        let total_lines = file_content.lines().count() as u32;

        // Determine the line ranges to process.
        let line_ranges = if options.line_ranges.is_empty() {
            vec![(1, total_lines)]
        } else {
            options.line_ranges.clone()
        };

        // Validate line ranges.
        for (start, end) in &line_ranges {
            if *start == 0 || *end == 0 || start > end || *end > total_lines {
                return Err(GitAiError::Generic(format!(
                    "Invalid line range: {}:{}. File has {} lines",
                    start, end, total_lines
                )));
            }
        }

        Ok(PreparedBlameRequest {
            relative_file_path,
            file_content,
            line_ranges,
            options,
        })
    }

    #[allow(clippy::type_complexity)]
    pub(super) fn run_blame_analysis_pipeline(
        &self,
        relative_file_path: &str,
        line_ranges: &[(u32, u32)],
        options: &GitAiBlameOptions,
    ) -> Result<
        (
            BlameAnalysisResult,
            Vec<AuthorshipLog>,
            HashMap<String, Vec<String>>,
            std::collections::HashSet<String>, // commits with real authorship notes
            CodexLines,
        ),
        GitAiError,
    > {
        // Step 1: Get Git's native blame for all ranges in one invocation.
        let blame_hunks = self.blame_hunks_for_ranges(relative_file_path, line_ranges, options)?;

        // Step 2: Overlay AI authorship information.
        let (
            line_authors,
            prompt_records,
            session_records,
            humans,
            authorship_logs,
            prompt_commits,
            commits_with_notes,
            codex_lines,
        ) = overlay_ai_authorship(self, &blame_hunks, relative_file_path, options)?;

        Ok((
            BlameAnalysisResult {
                line_authors,
                prompt_records,
                session_records,
                blame_hunks,
                humans,
            },
            authorship_logs,
            prompt_commits,
            commits_with_notes,
            codex_lines,
        ))
    }

    #[allow(clippy::type_complexity)]
    pub fn blame(
        &self,
        file_path: &str,
        options: &GitAiBlameOptions,
    ) -> Result<(HashMap<u32, String>, HashMap<String, PromptRecord>), GitAiError> {
        let request = self.prepare_blame_request(file_path, options)?;
        let lines: Vec<&str> = request.file_content.lines().collect();
        // The renderers print git's own hunks and the overlay works per line,
        // so one unsplit blame serves both.
        let mut analysis_options = request.options.clone();
        analysis_options.split_hunks_by_ai_author = false;
        let (analysis, authorship_logs, prompt_commits, commits_with_notes, codex_lines) = self
            .run_blame_analysis_pipeline(
                &request.relative_file_path,
                &request.line_ranges,
                &analysis_options,
            )?;
        let BlameAnalysisResult {
            line_authors,
            prompt_records,
            blame_hunks,
            ..
        } = analysis;

        if request.options.no_output {
            return Ok((line_authors, prompt_records));
        }

        let context = options
            .show_skills
            .then(|| codex_lines.resolve(self.canonical_workdir()));
        // Output based on format
        if options.json {
            output_json_format(
                self,
                &line_authors,
                &prompt_records,
                &authorship_logs,
                &prompt_commits,
                &request.relative_file_path,
                context.as_ref(),
            )?;
        } else {
            let prepared = prepare_blame_hunks(blame_hunks);
            if request.options.porcelain || request.options.line_porcelain {
                output_porcelain_format(&prepared, &lines, &request.options, &commits_with_notes);
            } else if request.options.incremental {
                output_incremental_format(&prepared, &commits_with_notes);
            } else {
                output_default_format(
                    &prepared,
                    &line_authors,
                    &prompt_records,
                    &request.relative_file_path,
                    &lines,
                    &request.options,
                    context.as_ref(),
                );
            }
        }

        Ok((line_authors, prompt_records))
    }

    pub fn blame_analysis(
        &self,
        file_path: &str,
        options: &GitAiBlameOptions,
    ) -> Result<BlameAnalysisResult, GitAiError> {
        let request = self.prepare_blame_request(file_path, options)?;
        let (analysis, ..) = self.run_blame_analysis_pipeline(
            &request.relative_file_path,
            &request.line_ranges,
            &request.options,
        )?;
        Ok(analysis)
    }
}
