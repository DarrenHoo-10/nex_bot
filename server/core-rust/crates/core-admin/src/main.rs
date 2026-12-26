use std::{env, process::ExitCode};

fn main() -> ExitCode {
    let args: Vec<_> = env::args_os().skip(1).collect();
    match args.first().and_then(|s| s.to_str()) {
        Some("--version") => println!("core-admin {}", env!("CARGO_PKG_VERSION")),
        Some("--help") => {
            println!("core-admin <command> | --version");
            for command in core_admin::commands() {
                println!("  {}", command.name);
            }
        }
        Some(name) if let Some(command) = core_admin::commands().find(|cmd| cmd.name == name) => {
            return (command.run)(&args[1..]);
        }
        _ => {
            eprintln!("Unknown or missing core-admin command");
            return ExitCode::FAILURE;
        }
    }
    ExitCode::SUCCESS
}
