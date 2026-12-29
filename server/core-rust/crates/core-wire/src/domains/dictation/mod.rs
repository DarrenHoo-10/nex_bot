use serde::{Deserialize, Serialize};

pub const PATH: &str = "/api/dictation/stream";
pub const SAMPLE_RATE: usize = 16000;
pub const MAX_AUDIO: usize = SAMPLE_RATE * 2 * 300;
pub const FRAME_LIMIT: usize = 32 * 1024;
#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum Command {
    Start { version: u32 },
    Stop,
    Cancel,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Failure {
    Unavailable,
    Busy,
    Invalid,
    Timeout,
    Failed,
    Unauthorized,
}

#[derive(Serialize, Debug, PartialEq)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum Event {
    Ready,
    Transcript {
        text: String,
        #[serde(rename = "final")]
        last: bool,
    },
    Error {
        code: Failure,
    },
}
