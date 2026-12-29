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

pub fn part_size(limit: usize) -> usize {
    PART.min(limit / 2)
}

fn parts<'a>(
    id: &'a str,
    through: u64,
    page: u32,
    last_page: bool,
    bytes: &'a [u8],
    size: usize,
) -> impl Iterator<Item = Checkpoint> + 'a {
    let hash = digest(bytes);
    bytes
        .chunks(size)
        .enumerate()
        .map(move |(index, chunk)| Checkpoint {
            checkpoint_id: id.into(),
            base_id: None,
            through,
            page,
            last_page,
            part: index as u32,
            parts: bytes.len().div_ceil(size) as u32,
            total_bytes: bytes.len() as u64,
            digest: hash.clone(),
            data: STANDARD.encode(chunk),
        })
}

// Backpressure reaches serialization even if one JSON string spans many pages.
// Large uncompressed sessions can still enter maintenance without lifting the
// per-transfer ceiling. Each page has its own byte count and digest.
pub fn encode(
    history: Snapshot,
    id: String,
    limit: usize,
) -> tokio::sync::mpsc::Receiver<Result<Checkpoint, FailureCode>> {
    use std::io::{self, Write};
    struct Encoder {
        tx: tokio::sync::mpsc::Sender<Result<Checkpoint, FailureCode>>,
        buf: Vec<u8>,
        page: u32,
        id: String,
        through: u64,
        size: usize,
    }
    impl Encoder {
        fn page(&mut self, last: bool) -> io::Result<()> {
            for part in parts(
                &self.id,
                self.through,
                self.page,
                last,
                &self.buf,
                self.size,
            ) {
                self.tx
                    .blocking_send(Ok(part))
                    .map_err(|_| io::ErrorKind::BrokenPipe)?;
            }
            self.page += 1;
            self.buf.clear();
            Ok(())
        }
    }
    impl Write for Encoder {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            if self.buf.len() == self.size * 4 {
                self.page(false)?;
            }
            let n = bytes.len().min(self.size * 4 - self.buf.len());
            self.buf.extend_from_slice(&bytes[..n]);
            Ok(n)
        }
        fn flush(&mut self) -> io::Result<()> {
            self.page(true)
        }
    }
    let (tx, rx) = tokio::sync::mpsc::channel(1);
    tokio::task::spawn_blocking(move || {
        let mut encoder = Encoder {
            tx,
            buf: Vec::new(),
            page: 0,
            id,
            through: history.checkpoint.through,
            size: part_size(limit),
        };
        if serde_json::to_writer(&mut encoder, &history).is_err() || encoder.flush().is_err() {
            let _ = encoder.tx.blocking_send(Err(InvalidFrame));
        }
    });
    rx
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
        size: usize,
    ) -> Result<Option<Snapshot>, FailureCode> {
        let data = std::mem::take(&mut part.data);
        if part.page != 0
            || !part.last_page
            || part.total_bytes == 0
            || part.total_bytes > MAX_BYTES as u64
            || part.parts as u64 != part.total_bytes.div_ceil(size as u64)
            || part.part >= part.parts
            || part.checkpoint_id.is_empty()
        {
            return Err(LimitExceeded);
        }
        let (key, head) = self
            .header
            .get_or_insert_with(|| (request.to_owned(), part.clone()));
        if key != request
            || part.part as usize * size != self.bytes.len()
            || part.checkpoint_id != head.checkpoint_id
            || part.digest != head.digest
            || part.total_bytes != head.total_bytes
            || part.base_id != head.base_id
            || part.through != head.through
        {
            return Err(SequenceGap);
        }
        let decoded = STANDARD.decode(data).map_err(|_| InvalidFrame)?;
        if decoded.len() != size.min(head.total_bytes as usize - self.bytes.len()) {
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
            "schema_version":1,"events":[{"event_id":"e","parent_id":"root","seq":1,"kind":"assistant","payload":{"content":[
                {"type":"text","text":"会话".repeat(200000)}
            ]},"schema_version":1,"conversation_id":"c","created_ms":0}],
            "checkpoint":{"schema_version":1,"conversation_id":"c","branch_head":"e","through":1,"model":"model",
                "branch_id":"b","privacy_epoch":1,"pending_call_ids":[],"pending_input_ids":[]},
            "progress_length":1,"applied_input_ids":["i"],"consumed_input_ids":[]
        })).unwrap();
        let bytes = serde_json::to_vec(&snapshot).unwrap();
        let parts: Vec<_> = parts("checkpoint", 1, 0, true, &bytes, PART).collect();
        assert_eq!(parts.len(), 3);
        assert!(matches!(
            Assembly::default().append("q", parts[1].clone(), PART),
            Err(SequenceGap)
        ));
        let mut assembly = Assembly::default();
        for part in &parts[..2] {
            assert!(assembly.append("q", part.clone(), PART).unwrap().is_none());
        }
        let result = assembly
            .append("q", parts[2].clone(), PART)
            .unwrap()
            .unwrap();
        assert_eq!(
            serde_json::to_vec(&result).unwrap(),
            serde_json::to_vec(&snapshot).unwrap()
        );
        let mut bad = parts[2].clone();
        bad.data.replace_range(..2, "AA");
        for part in &parts[..2] {
            assembly.append("q", part.clone(), PART).unwrap();
        }
        assert!(matches!(assembly.append("q", bad, PART), Err(InvalidFrame)));
    }
}
