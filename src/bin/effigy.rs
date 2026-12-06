fn main() {
    // The absolute run deadline is sampled once, before any capture, staging or
    // admission (effigy#992). A too-short deadline refuses here, before
    // anything starts.
    if let Err(error) = effigy_core::run_deadline::configure_from_env() {
        eprintln!("effigy: {error}");
        std::process::exit(2);
    }
    if let Err(error) = effigy_core::output_cap::configure_from_env() {
        eprintln!("effigy: {error}");
        std::process::exit(2);
    }
    let raw_args: Vec<String> = std::env::args().skip(1).collect();
    if raw_args == ["__worktree-archive-scratch-root"] {
        match effigy_manifest::load_user_config() {
            Ok(config) => match config.scratch.root() {
                Some(root) if root.is_absolute() && !root.to_string_lossy().contains('\n') => {
                    println!("{}", root.display());
                }
                Some(_) => {
                    eprintln!("archive scratch root must be an absolute single-line path");
                    std::process::exit(1);
                }
                None => std::process::exit(2),
            },
            Err(error) => {
                eprintln!("cannot load archive scratch configuration: {error}");
                std::process::exit(1);
            }
        }
        return;
    }
    #[cfg(target_os = "macos")]
    if matches!(raw_args.as_slice(), [gateway, entry, ..]
        if gateway == "gateway" && entry == barge_gateway::bind_broker::ENTRY)
    {
        let result = match raw_args.as_slice() {
            [_, _, uid] => uid
                .parse()
                .map_err(std::io::Error::other)
                .and_then(barge_gateway::bind_broker::serve_launchd),
            _ => Err(std::io::Error::other("expected setup-pinned operator UID")),
        };
        if let Err(error) = result {
            eprintln!("{error}");
            std::process::exit(1);
        }
        return;
    }
    if raw_args
        .first()
        .is_some_and(|arg| matches!(arg.as_str(), "__gateway-run" | "__gateway-user-run"))
    {
        match effigy_cli::parse_command(raw_args) {
            Ok(effigy_cli::Command::InternalGateway(args)) => {
                if let Err(error) = effigy::runner::run_internal_gateway(args) {
                    eprintln!("{error}");
                    std::process::exit(1);
                }
            }
            Err(error) => {
                eprintln!("{error}");
                std::process::exit(2);
            }
            Ok(_) => unreachable!("gateway entrypoint parsed as another command"),
        }
        return;
    }
    if let Err(error) = effigy::run_main(raw_args) {
        let _ = effigy_core::output_cap::write(
            effigy_core::output_cap::Stream::Stderr,
            format!("{error}\n").as_bytes(),
        );
        let _ = effigy_core::output_cap::finish();
        std::process::exit(1);
    }
    let _ = effigy_core::output_cap::finish();
}
