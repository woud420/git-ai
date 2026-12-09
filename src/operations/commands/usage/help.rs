pub(super) fn print_help() {
    eprintln!("git-ai usage - Show local activity statistics");
    eprintln!();
    eprintln!("Usage: git-ai usage [options]");
    eprintln!("       git-ai usage skills --help   Codex skill frequency and turn lookup");
    eprintln!();
    eprintln!("Options:");
    eprintln!("  --period <1d|3d|7d|30d>           Time window (default: 30d)");
    eprintln!("  --mcp                             Report MCP calls and skill relationships");
    eprintln!(
        "  --tool <name>                     Match an exact tool name or connector action name"
    );
    eprintln!("  --per-call <session-id>           Show individual MCP calls and skill read order");
    eprintln!("  --skill <name>                    Show relationships for this exact skill name");
    eprintln!("  --json                            Output as JSON");
    eprintln!("  --help                            Show this help");
    eprintln!();
    eprintln!("Shows activity over the selected window from locally recorded metric events.");
    eprintln!("Metric rows older than approximately 365 days are pruned locally.");
}

pub(super) fn usage_error(message: &str) -> ! {
    eprintln!("{message}");
    eprintln!("Run 'git-ai usage --help' for usage.");
    std::process::exit(1);
}
