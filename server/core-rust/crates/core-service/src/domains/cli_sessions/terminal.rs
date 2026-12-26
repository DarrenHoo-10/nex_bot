use super::*;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

#[derive(Default)]
pub(super) struct Terminals {
    next: u32,
    streams: HashMap<u32, Terminal>,
}
pub(super) struct Packet(pub Message, pub Option<OwnedSemaphorePermit>);
struct Terminal {
    owner: Uuid,
    device: String,
    socket: Uuid,
    req: String,
    sid: u32,
    observe: bool,
    opened: bool,
    outstanding: usize,
    send: mpsc::Sender<Packet>,
    bytes: Arc<Semaphore>,
}
impl Terminal {
    fn packet(&self, m: Message) -> Result<()> {
        let permit = if let Message::Binary(b) = &m {
            Some(
                self.bytes
                    .clone()
                    .try_acquire_many_owned(b.len() as u32)
                    .map_err(|_| CoreError::Busy)?,
            )
        } else {
            None
        };
        self.send
            .try_send(Packet(m, permit))
            .map_err(|_| CoreError::Busy)
    }
    fn text(&self, v: Value) -> Result<()> {
        self.packet(Message::Text(v.to_string().into()))
    }
}
fn decode(frame: &[u8], kind: u8) -> Result<u32> {
    if frame.first() != Some(&kind) || !(5..=65541).contains(&frame.len()) {
        return Err(CoreError::Invalid);
    }
    Ok(u32::from_le_bytes(
        frame[1..5].try_into().map_err(|_| CoreError::Invalid)?,
    ))
}
fn remap(bytes: &[u8], sid: u32) -> Message {
    let mut b = bytes.to_vec();
    b[1..5].copy_from_slice(&sid.to_le_bytes());
    Message::Binary(b.into())
}
fn size(v: &Value) -> Result<()> {
    if v["cols"].as_u64().is_some_and(|n| (20..=500).contains(&n))
        && v["rows"].as_u64().is_some_and(|n| (5..=200).contains(&n))
    {
        Ok(())
    } else {
        Err(CoreError::Invalid)
    }
}
fn sid(v: &Value) -> Result<u32> {
    v["sid"]
        .as_u64()
        .and_then(|n| u32::try_from(n).ok())
        .ok_or(CoreError::Invalid)
}
impl Hub {
    fn terms(&self) -> Result<std::sync::MutexGuard<'_, Terminals>> {
        self.0.terms.lock().map_err(|_| CoreError::Internal)
    }
    pub(super) fn binary(&self, d: &str, socket: Uuid, bytes: &[u8]) -> Result<()> {
        let Ok(id) = decode(bytes, 1) else {
            return Ok(());
        };
        let mut terms = self.terms()?;
        if let Some(t) = terms
            .streams
            .get_mut(&id)
            .filter(|t| t.device == d && t.socket == socket)
        {
            if t.packet(remap(bytes, t.sid)).is_err() {
                let _ = t.text(json!({"type":"term.closed","sid":t.sid,"reason":"overflow"}));
                terms.streams.remove(&id);
                let _ = self.frame(d, socket, json!({"type":"cli.term.close","sid":id}));
            } else {
                t.outstanding = t.outstanding.saturating_add(bytes.len() - 5)
            }
        }
        Ok(())
    }
    pub(super) fn terminal(&self, d: &str, socket: Uuid, v: Value) -> Result<()> {
        let id = sid(&v)?;
        let mut terms = self.terms()?;
        let Some(t) = terms
            .streams
            .get_mut(&id)
            .filter(|t| t.device == d && t.socket == socket)
        else {
            return Ok(());
        };
        let mut remove = false;
        let frame = match string(&v, "type")? {
            "cli.term.opened" if !t.opened => {
                size(&v)?;
                t.opened = true;
                t.observe |= v["observe"] != false;
                json!({"type":"term.opened","sid":t.sid,"req":t.req,"cols":v["cols"],"rows":v["rows"],"observe":t.observe})
            }
            "cli.term.size" => {
                size(&v)?;
                json!({"type":"term.size","sid":t.sid,"cols":v["cols"],"rows":v["rows"]})
            }
            "cli.term.closed" => {
                remove = true;
                json!({"type":"term.closed","sid":t.sid,"reason":v["reason"]})
            }
            "cli.term.error" => {
                remove = !t.opened;
                if remove {
                    json!({"type":"error","req":t.req,"code":v["code"]})
                } else {
                    json!({"type":"error","code":v["code"],"message":format!("sid {}",t.sid)})
                }
            }
            _ => return Ok(()),
        };
        if t.text(frame).is_err() || remove {
            terms.streams.remove(&id);
        }
        Ok(())
    }
    pub(super) fn open(&self, owner: Uuid, send: &mpsc::Sender<Packet>, v: &Value) -> Result<()> {
        let key = string(v, "key")?;
        let (d, r) = split(key)?;
        let req = string(v, "req")?;
        if req.encode_utf16().count() > 64 {
            return Err(CoreError::Invalid);
        }
        let observe = v["observe"].as_bool().ok_or(CoreError::Invalid)?;
        size(v)?;
        let socket = {
            let links = self.links()?;
            let link = links.get(d).ok_or(err(CliErrorCode::DeviceOffline))?;
            if !link.ready && !observe {
                return Err(CoreError::Busy);
            }
            link.socket
        };
        let mut terms = self.terms()?;
        if terms.streams.values().filter(|s| s.owner == owner).count() >= 8 {
            return Err(CoreError::Busy);
        }
        let id = terms.next.checked_add(1).ok_or(CoreError::Busy)?;
        terms.next = id;
        let sid = id;
        self.frame(d,socket,json!({"type":"cli.term.open","ref":r,"sid":id,"cols":v["cols"],"rows":v["rows"],"observe":observe}))?;
        terms.streams.insert(
            id,
            Terminal {
                owner,
                device: d.into(),
                socket,
                req: req.into(),
                sid,
                observe,
                opened: false,
                outstanding: 0,
                send: send.clone(),
                bytes: Arc::new(Semaphore::new(1024 * 1024)),
            },
        );
        let h = self.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(15)).await;
            if let Ok(mut terms) = h.terms()
                && terms.streams.get(&id).is_some_and(|t| !t.opened)
                && let Some(t) = terms.streams.remove(&id)
            {
                let _ = h.frame(
                    &t.device,
                    t.socket,
                    json!({"type":"cli.term.close","sid":id}),
                );
                let _=t.text(json!({"type":"error","code":"unknown","req":t.req,"message":"terminal open timed out"}));
            }
        });
        Ok(())
    }
    pub(super) fn control(&self, owner: Uuid, v: &Value, input: Option<&[u8]>) -> Result<()> {
        let id = match input {
            Some(b) => decode(b, 2)?,
            None => sid(v)?,
        };
        let mut terms = self.terms()?;
        let Some(t) = terms.streams.get_mut(&id).filter(|t| t.owner == owner) else {
            return Ok(());
        };
        if !self.current(&t.device, t.socket) {
            return Err(err(CliErrorCode::DeviceOffline));
        }
        if let Some(b) = input {
            if !t.opened {
                return Ok(());
            }
            if t.observe {
                return Err(err(CliErrorCode::ReadOnly));
            }
            if !self.links()?.get(&t.device).is_some_and(|l| l.ready) {
                return Err(CoreError::Busy);
            }
            return self.gateway()?.cli_send(&t.device, t.socket, remap(b, id));
        }
        let msg = match string(v, "type")? {
            "term.close" => {
                let _ = self.frame(
                    &t.device,
                    t.socket,
                    json!({"type":"cli.term.close","sid":id}),
                );
                terms.streams.remove(&id);
                return Ok(());
            }
            "term.resize" if !t.observe && t.opened => {
                size(v)?;
                json!({"type":"cli.term.resize","sid":id,"cols":v["cols"],"rows":v["rows"]})
            }
            "term.credit" => {
                let n = v["bytes"]
                    .as_u64()
                    .filter(|n| (1..=1048576).contains(n))
                    .ok_or(CoreError::Invalid)?;
                let n = (n as usize).min(t.outstanding);
                if n == 0 {
                    return Ok(());
                }
                t.outstanding -= n;
                json!({"type":"cli.term.credit","sid":id,"bytes":n})
            }
            _ => return Err(CoreError::Invalid),
        };
        self.frame(&t.device, t.socket, msg)
    }
    pub(super) fn close_terms(&self, id: Uuid) {
        if let Ok(mut terms) = self.terms() {
            terms.streams.retain(|sid, t| {
                if t.owner == id {
                    let _ = self.frame(
                        &t.device,
                        t.socket,
                        json!({"type":"cli.term.close","sid":sid}),
                    );
                    false
                } else if t.socket == id {
                    let _ =
                        t.text(json!({"type":"term.closed","sid":t.sid,"reason":"device_offline"}));
                    false
                } else {
                    true
                }
            })
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn little_endian_and_limits() {
        let mut b = vec![1, 1, 2, 3, 4, 9];
        assert_eq!(decode(&b, 1), Ok(0x04030201));
        assert!(decode(&b, 2).is_err());
        assert!(decode(&b[..4], 1).is_err());
        let Message::Binary(out) = remap(&b, 5) else {
            panic!()
        };
        assert_eq!(out.as_ref(), [1, 5, 0, 0, 0, 9]);
        b.resize(65541, 0);
        assert!(decode(&b, 1).is_ok());
        b.push(1);
        assert!(decode(&b, 1).is_err())
    }
}
