//! Administrative commands are deliberately unreachable from HTTP handlers.
pub mod import;
pub mod mapping;
pub mod switch;

use std::{ffi::OsString, process::ExitCode};

pub struct Command {
    pub name: &'static str,
    pub run: fn(&[OsString]) -> ExitCode,
}

pub fn commands() -> impl Iterator<Item = &'static Command> {
    import::COMMANDS
        .iter()
        .chain(switch::COMMANDS)
        .chain(mapping::identity::COMMANDS)
        .chain(mapping::devices::COMMANDS)
        .chain([&mapping::conversations::sessions::ESTIMATE])
}
