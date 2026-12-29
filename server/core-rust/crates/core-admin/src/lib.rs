//! Administrative commands are deliberately unreachable from HTTP handlers.
pub mod forward;
pub use forward::unified_cutover;
pub mod import;
pub mod mapping;
pub mod probes;
pub(crate) mod shared_import;
mod site;
pub mod switch;

use std::{ffi::OsString, process::ExitCode};

pub struct Command {
    pub name: &'static str,
    pub run: fn(&[OsString]) -> ExitCode,
}

pub fn commands() -> impl Iterator<Item = &'static Command> {
    import::COMMANDS
        .iter()
        .chain(probes::COMMANDS)
        .chain(import::return_export::cleaner::COMMANDS)
        .chain(switch::COMMANDS)
        .chain(std::iter::once(&site::COMMAND))
        .chain(std::iter::once(&forward::COMMAND))
        .chain(std::iter::once(&unified_cutover::COMMAND))
        .chain(std::iter::once(&shared_import::COMMAND))
        .chain(mapping::identity::COMMANDS)
        .chain(mapping::devices::COMMANDS)
}
