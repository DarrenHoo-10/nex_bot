//! Core-side catalog. The adapter only consumes the selected declarations.
//! A parity test compares this snapshot with the old broker and computer schemas.
use core_domain::{CoreError, Result};
use core_wire::runner::v1::{Object, ToolCall, ToolDefinition};

pub fn builtins() -> Result<Vec<ToolDefinition>> {
    serde_json::from_str(include_str!("tools.json")).map_err(|_| CoreError::Internal)
}

/// Convert a raw proposal before D09 checks authorization. A model-supplied
/// action must never be allowed to override the device capability.
pub fn action(call: &ToolCall) -> Result<Object> {
    let mut args = call.arguments.clone();
    if call.name == "computer_use"
        && args
            .insert("action".into(), "device.computer".into())
            .is_some()
    {
        return Err(CoreError::Invalid);
    }
    Ok(args)
}
