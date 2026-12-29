use serde::{Deserialize, Serialize};

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Snapshot {
    pub cursor: u64,
    pub privacy_epoch: u64,
    pub core_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workspace_core_id: Option<String>,
    pub boot_id: String,
    pub revision: u64,
    pub at: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub call_retention: Option<CallRetention>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub removed: Vec<Removal>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reset: Option<bool>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct CallRetention {
    pub since: u64,
    pub tasks: Vec<String>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Removal {
    pub epoch: u64,
    pub ids: Vec<String>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Delta {
    pub task_id: String,
    pub offset: u64,
    pub text: String,
}

pub enum StreamFrame {
    Change(Snapshot),
    Delta(Delta),
    Revoked,
    WsText(String),
    WsBinary(Vec<u8>),
}

impl StreamFrame {
    pub fn sse(&self) -> serde_json::Result<Option<String>> {
        Ok(match self {
            Self::Change(state) => Some(format!(
                "id: {}\nevent: change\ndata: {}\n\n",
                state.cursor,
                serde_json::to_string(state)?
            )),
            Self::Delta(delta) => Some(format!(
                "event: delta\ndata: {}\n\n",
                serde_json::to_string(delta)?
            )),
            Self::Revoked => Some("event: revoked\ndata: {}\n\n".into()),
            Self::WsText(_) | Self::WsBinary(_) => None,
        })
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum TerminalKind {
    Output = 1,
    Input = 2,
}

#[derive(Clone, Copy)]
pub struct TerminalFrame<'a> {
    pub kind: TerminalKind,
    pub sid: u32,
    pub payload: &'a [u8],
}

impl<'a> TerminalFrame<'a> {
    pub const HEADER: usize = 5;
    pub const MAX_PAYLOAD: usize = 64 * 1024;

    pub fn decode(bytes: &'a [u8]) -> Option<Self> {
        let (header, payload) = bytes.split_at_checked(Self::HEADER)?;
        let kind = match header[0] {
            1 => TerminalKind::Output,
            2 => TerminalKind::Input,
            _ => return None,
        };
        let sid = u32::from_le_bytes(header[1..].try_into().ok()?);
        (payload.len() <= Self::MAX_PAYLOAD).then_some(Self { kind, sid, payload })
    }

    pub fn encode(self) -> Option<Vec<u8>> {
        if self.payload.len() > Self::MAX_PAYLOAD {
            return None;
        }
        let mut bytes = Vec::with_capacity(Self::HEADER + self.payload.len());
        bytes.push(self.kind as u8);
        bytes.extend_from_slice(&self.sid.to_le_bytes());
        bytes.extend_from_slice(self.payload);
        Some(bytes)
    }
}
