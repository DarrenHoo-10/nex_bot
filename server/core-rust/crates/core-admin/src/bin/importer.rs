//! Controller adapter. The supervisor supplies one fixed action in argv.
use std::{env, process::ExitCode};

fn main() -> ExitCode {
    let args: Vec<_> = env::args_os().skip(1).collect();
    let Some(command) = core_admin::commands().find(|c| c.name == "import") else {
        return ExitCode::FAILURE;
    };
    (command.run)(&args)
}
