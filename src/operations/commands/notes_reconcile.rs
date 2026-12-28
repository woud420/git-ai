//! Explicitly refresh one SQLite cache hit from its native notes ref.
pub(crate) fn run(args: &[String]) {
    let usage = "Usage: git-ai notes reconcile <full-commit-oid>";
    match args {
        [arg] if matches!(arg.as_str(), "--help" | "-h") => {
            eprintln!("{usage}");
            eprintln!(
                "Refresh one SQLite fallback from refs/notes/ai. Removing the native note evicts only its verified cache copy."
            );
        }
        [oid] if crate::model::git_oid::is_non_zero_oid(oid) => {
            match crate::operations::git::notes_api::reconcile_ref_cache(&oid.to_ascii_lowercase())
            {
                Ok(true) => println!("Updated the local refs cache."),
                Ok(false) => println!("The local refs cache is unchanged."),
                Err(err) => {
                    eprintln!("Unable to reconcile the local refs cache: {err}");
                    std::process::exit(1);
                }
            }
        }
        _ => {
            eprintln!("{usage}");
            std::process::exit(1)
        }
    }
}
