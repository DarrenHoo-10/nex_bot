use FailureCode::{InvalidFrame, LimitExceeded, SequenceGap};
use base64::{Engine, engine::general_purpose::STANDARD};
use core_domain::{access::RequestHash, session::v1::Snapshot};
use core_wire::runner::v1::{Checkpoint, FailureCode};

const PART: usize = 512 * 1024;
const MAX_BYTES: usize = 32 * 1024 * 1024;

fn digest(bytes: &[u8]) -> String {
    let mut hex = String::with_capacity(64);
    for byte in RequestHash::of(bytes).bytes() {
        use std::fmt::Write;
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}

pub fn split(id: &str, history: &Snapshot) -> Result<Vec<Checkpoint>, FailureCode> {
    let bytes = serde_json::to_vec(history).map_err(|_| InvalidFrame)?;
    if bytes.len() > MAX_BYTES {
        return Err(LimitExceeded);
    }
    let hash = digest(&bytes);
    Ok(bytes
        .chunks(PART)
        .enumerate()
        .map(|(index, chunk)| Checkpoint {
            checkpoint_id: id.to_owned(),
            base_id: None,
            through: history.checkpoint.through,
            part: index as u32,
            parts: bytes.len().div_ceil(PART) as u32,
            total_bytes: bytes.len() as u64,
            digest: hash.clone(),
            data: STANDARD.encode(chunk),
        })
        .collect())
}

#[derive(Default)]
pub struct Assembly {
    header: Option<(String, Checkpoint)>,
    bytes: Vec<u8>,
}

impl Assembly {
    pub fn active(&self) -> bool {
        self.header.is_some()
    }
    pub fn append(
        &mut self,
        request: &str,
        mut part: Checkpoint,
    ) -> Result<Option<Snapshot>, FailureCode> {
        let data = std::mem::take(&mut part.data);
        if part.total_bytes == 0
            || part.total_bytes > MAX_BYTES as u64
            || part.parts as u64 != part.total_bytes.div_ceil(PART as u64)
            || part.part >= part.parts
            || part.checkpoint_id.is_empty()
        {
            return Err(LimitExceeded);
        }
        let (key, head) = self
            .header
            .get_or_insert_with(|| (request.to_owned(), part.clone()));
        if key != request
            || part.part as usize * PART != self.bytes.len()
            || part.checkpoint_id != head.checkpoint_id
            || part.digest != head.digest
            || part.total_bytes != head.total_bytes
            || part.base_id != head.base_id
            || part.through != head.through
        {
            return Err(SequenceGap);
        }
        let decoded = STANDARD.decode(data).map_err(|_| InvalidFrame)?;
        if decoded.len() != PART.min(head.total_bytes as usize - self.bytes.len()) {
            return Err(InvalidFrame);
        }
        self.bytes.extend_from_slice(&decoded);
        if part.part + 1 < part.parts {
            return Ok(None);
        }
        if digest(&self.bytes) != head.digest {
            return Err(InvalidFrame);
        }
        let snapshot: Snapshot = serde_json::from_slice(&self.bytes).map_err(|_| InvalidFrame)?;
        if snapshot.checkpoint.through != head.through {
            return Err(SequenceGap);
        }
        *self = Self::default();
        Ok(Some(snapshot))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn unicode_large_message_requires_all_ordered_parts_and_exact_digest() {
        let snapshot:Snapshot=serde_json::from_value(json!({
            "events":[{"event_id":"e","parent_id":"root","seq":1,"kind":"assistant","payload":{"content":[
                {"type":"text","text":"会话".repeat(200000)}
            ]},"schema_version":1,"conversation_id":"c","created_ms":0}],
            "checkpoint":{"conversation_id":"c","branch_head":"e","through":1,"model":"model",
                "branch_id":"b","privacy_epoch":1,"pending_call_ids":[],"pending_input_ids":[]},
            "progress_length":1,"applied_input_ids":["i"],"consumed_input_ids":[]
        })).unwrap();
        let parts = split("checkpoint", &snapshot).unwrap();
        assert_eq!(parts.len(), 3);
        assert!(matches!(
            Assembly::default().append("q", parts[1].clone()),
            Err(SequenceGap)
        ));
        let mut assembly = Assembly::default();
        for part in &parts[..2] {
            assert!(assembly.append("q", part.clone()).unwrap().is_none());
        }
        let result = assembly.append("q", parts[2].clone()).unwrap().unwrap();
        assert_eq!(
            serde_json::to_vec(&result).unwrap(),
            serde_json::to_vec(&snapshot).unwrap()
        );
        let mut bad = parts[2].clone();
        bad.data.replace_range(..2, "AA");
        for part in &parts[..2] {
            assembly.append("q", part.clone()).unwrap();
        }
        assert!(matches!(assembly.append("q", bad), Err(InvalidFrame)));
    }
}
