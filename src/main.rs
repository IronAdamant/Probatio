fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    probatio::process::watch_parent();
    if std::env::var_os(probatio::process::PARENT_ENV).is_some() {
        // A call the MCP server started gets its own kill-on-close job (Windows), so stopping this
        // process for a cancel also ends every process under it, including MSYS ones (Git Bash's
        // `sleep`) that `taskkill /T` does not reach, and nothing holds the mutant tree after.
        probatio::process::contain_descendants();
    }
    match args.first().map(String::as_str) {
        Some("mcp") => {
            if args.len() > 1 {
                let extra = args[1..].join(" ");
                let envelope = probatio::envelope::Envelope::new(
                    false,
                    "mcp",
                    format!("Unknown argument {extra} for mcp."),
                    "Run `probatio mcp` with no extra flags or arguments.",
                );
                std::process::exit(probatio::envelope::emit(&envelope));
            }
            std::process::exit(probatio::mcp::serve());
        }
        Some("--version" | "-V") => {
            if args.len() > 1 {
                let extra = args[1..].join(" ");
                let envelope = probatio::envelope::Envelope::new(
                    false,
                    "version",
                    format!("Unknown argument {extra} for --version."),
                    "Run `probatio --version` with no extra flags or arguments.",
                );
                std::process::exit(probatio::envelope::emit(&envelope));
            }
            std::process::exit(print_version());
        }
        Some("ready") => {
            let rest = &args[1..];
            let flags = probatio::args::Flags::parse(rest);
            let known = [
                ("json", false),
                ("project-root", false),
                ("allow-home-root", false),
            ];
            let unknown = flags.unknown(&known);
            let stray = flags.texts("_");
            if !unknown.is_empty() || !flags.positionals.is_empty() || !stray.is_empty() {
                let summary = if !unknown.is_empty() {
                    probatio::args::unknown_summary(&unknown)
                } else {
                    let bad = flags
                        .positionals
                        .first()
                        .or_else(|| stray.first())
                        .cloned()
                        .unwrap_or_default();
                    format!("Unknown argument {bad} for ready.")
                };
                if rest.iter().any(|arg| arg == "--json") {
                    let line = probatio::json::Value::object(vec![
                        ("tool", probatio::json::Value::String("probatio".into())),
                        (
                            "version",
                            probatio::json::Value::String(env!("CARGO_PKG_VERSION").into()),
                        ),
                        ("ready", probatio::json::Value::Bool(false)),
                        ("state", probatio::json::Value::String("error".into())),
                        ("health", probatio::json::Value::String("ERROR".into())),
                        ("summary", probatio::json::Value::String(summary)),
                        (
                            "fix",
                            probatio::json::Value::String(
                                "Valid flags for `probatio ready`: --json, --project-root <dir>, --allow-home-root."
                                    .into(),
                            ),
                        ),
                    ]);
                    println!("{}", probatio::json::stringify_compact(&line));
                    std::process::exit(1);
                }
                let envelope = probatio::envelope::Envelope::new(
                    false,
                    "ready",
                    summary,
                    "Valid flags for `probatio ready`: --json, --project-root <dir>, --allow-home-root.",
                );
                std::process::exit(probatio::envelope::emit(&envelope));
            }
            let cwd = std::env::current_dir().unwrap_or_default();
            let project_root = flags.get("project-root").map(std::path::Path::new);
            let allow_home = flags.bool("allow-home-root", false);
            let line = probatio::diffscope::ready_with_options(&cwd, project_root, allow_home);
            let is_ready = line
                .get("ready")
                .and_then(probatio::json::Value::as_bool)
                .unwrap_or(false);
            if rest.iter().any(|arg| arg == "--json") {
                println!("{}", probatio::json::stringify_compact(&line));
            } else {
                let text = |key: &str| {
                    line.get(key)
                        .and_then(probatio::json::Value::as_str)
                        .unwrap_or("")
                        .to_string()
                };
                println!("{}", text("summary"));
                if is_ready {
                    println!("fix: none needed");
                } else {
                    println!("fix: {}", text("fix"));
                }
            }
            std::process::exit(if is_ready { 0 } else { 1 });
        }
        _ => {}
    }
    let mut leading_verbose: Option<bool> = None;
    let mut dispatch_slice = args.as_slice();
    while let Some(first) = dispatch_slice.first().map(String::as_str) {
        match first {
            "--verbose" => {
                leading_verbose = Some(true);
                dispatch_slice = &dispatch_slice[1..];
            }
            "--no-verbose" => {
                leading_verbose = Some(false);
                dispatch_slice = &dispatch_slice[1..];
            }
            "--verbose=true" => {
                leading_verbose = Some(true);
                dispatch_slice = &dispatch_slice[1..];
            }
            "--verbose=false" => {
                leading_verbose = Some(false);
                dispatch_slice = &dispatch_slice[1..];
            }
            _ => break,
        }
    }
    let parsed_flags = probatio::args::Flags::parse(dispatch_slice);
    let human = parsed_flags.human();
    let verbose = parsed_flags.bool("verbose", leading_verbose.unwrap_or(false));
    let envelope = probatio::dispatch(dispatch_slice);
    let code = probatio::envelope::emit_with_options(&envelope, human, verbose);
    std::process::exit(code);
}

fn print_version() -> i32 {
    let envelope = probatio::envelope::Envelope::new(
        true,
        "version",
        env!("CARGO_PKG_VERSION"),
        "This is the Probatio binary.",
    );
    probatio::envelope::emit(&envelope)
}
