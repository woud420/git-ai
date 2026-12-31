//! Explicit, local backfill. No daemon connection, telemetry or upload request.
use crate::model::repository::metrics_db::MetricsDatabase;
use crate::operations::streams::StreamsDatabase;
use crate::operations::streams::token_ingest::{Mode, Progress, ingest};
use crate::operations::streams::token_usage::Stop;
use std::io::{self, Write};
use std::num::NonZeroUsize;

const HELP: &str = "Usage: git-ai backfill-tokens [--restart] [--max-batches N]

Rebuild local token history for registered Claude and Codex transcripts in
allowed repositories. Only counts and byte positions are printed.
Ctrl+C pauses the run. Run again to resume from each committed byte position.

  --restart        Re-read each source from byte zero, preserving saved totals
  --max-batches N  Pause after N nonempty batches";

#[derive(Default)]
struct Options {
    restart: bool,
    limit: Option<NonZeroUsize>,
}

fn parse(args: &[String]) -> Option<Options> {
    let mut opts = Options::default();
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--restart" if !opts.restart => opts.restart = true,
            "--max-batches" if opts.limit.is_none() => {
                opts.limit = Some(args.next()?.parse().ok()?)
            }
            _ => return None,
        }
    }
    Some(opts)
}

pub(crate) fn handle(args: &[String]) {
    if args
        .iter()
        .any(|s| matches!(s.as_str(), "-h" | "--help" | "help"))
    {
        println!("{HELP}");
        return;
    }
    let Some(options) = parse(args) else {
        eprintln!("{HELP}");
        std::process::exit(2);
    };
    if let Err(error) = run(options) {
        eprintln!("backfill-tokens: {error}");
        std::process::exit(1);
    }
}

// Flush each committed boundary before doing more work. A killed process
// resumes from SQLite even if it stopped before writing the progress line.
fn report(line: std::fmt::Arguments<'_>) -> Result<(), &'static str> {
    let mut out = io::stdout().lock();
    writeln!(out, "{line}")
        .and_then(|()| out.flush())
        .map_err(|_| "progress output closed")
}

fn run(options: Options) -> Result<(), &'static str> {
    let path = crate::config::internal_dir_path()
        .ok_or("cannot locate local state")?
        .join("transcripts-db");
    if !path
        .try_exists()
        .map_err(|_| "cannot check the transcript registry")?
    {
        return report(format_args!("No registered transcripts."));
    }
    let registry =
        StreamsDatabase::open(path).map_err(|_| "cannot open the transcript registry")?;
    let mut db = MetricsDatabase::new().map_err(|_| "cannot open local token history")?;
    let mut first = 1;
    let mut sources = 0;
    let mut skipped = 0;
    let mut failed = 0;
    let mut batches = 0;
    let mut active = None;

    report(format_args!("Local token history. Press Ctrl+C to pause."))?;
    while let Some((key, source)) = registry
        .token_stream(first, i64::MAX)
        .map_err(|_| "cannot read the transcript registry")?
    {
        let starting = active != Some(key);
        if starting {
            sources += 1;
            active = Some(key);
        }
        let mode = if starting && options.restart {
            Mode::Restart
        } else {
            Mode::Resume
        };
        match ingest(&mut db, source, mode) {
            Ok(Progress::Skipped) => skipped += 1,
            Ok(Progress::Truncated(saved)) => {
                failed += 1;
                report(format_args!(
                    "Source {sources} is shorter than saved byte {saved}. Check the file before using --restart."
                ))?;
            }
            Err(_) => {
                failed += 1;
                report(format_args!(
                    "Source {sources} failed. Rerun to resume the last committed batch."
                ))?;
            }
            Ok(Progress::Read { from, saved, stop }) => {
                report(format_args!(
                    "Source {sources} from byte {from}, saved byte {saved}"
                ))?;
                match stop {
                    Stop::End | Stop::Limit => {}
                    Stop::Partial => report(format_args!("Waiting for a complete record."))?,
                    _ => {
                        failed += 1;
                        report(format_args!("Stopped at an unverified record."))?;
                    }
                }
                if saved > from {
                    batches += 1;
                    if options.limit.is_some_and(|n| n.get() == batches) {
                        report(format_args!(
                            "Paused at the batch limit. Run git-ai backfill-tokens to resume."
                        ))?;
                        break;
                    }
                }
                if stop == Stop::Limit {
                    first = key;
                    continue;
                }
            }
        }
        let Some(next) = key.checked_add(1) else {
            break;
        };
        first = next;
    }
    report(format_args!(
        "{sources} sources, {batches} batches, {skipped} skipped, {failed} failed."
    ))?;
    if failed > 0 {
        return Err("some sources are incomplete");
    }
    Ok(())
}
