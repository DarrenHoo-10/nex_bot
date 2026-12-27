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
    // Hold one slot for a close even when data fills the stream.
    close: Option<mpsc::OwnedPermit<Packet>>,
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
    fn finish(&mut self, v: Value) {
        if let Some(permit) = self.close.take() {
            permit.send(Packet(Message::Text(v.to_string().into()), None));
        }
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
                t.finish(json!({"type":"term.closed","sid":t.sid,"reason":"overflow"}));
                terms.streams.remove(&id);
                drop(terms);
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
                t.observe |= v["observe"] == true;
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
        if remove {
            t.finish(frame);
            terms.streams.remove(&id);
        } else if t.text(frame).is_err() {
            t.finish(json!({"type":"term.closed","sid":t.sid,"reason":"overflow"}));
            terms.streams.remove(&id);
            drop(terms);
            let _ = self.frame(d, socket, json!({"type":"cli.term.close","sid":id}));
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
        let observe = match v.get("observe") {
            Some(o) => o.as_bool().ok_or(CoreError::Invalid)?,
            None => false,
        };
        size(v)?;
        let socket = {
            let links = self.links()?;
            let link = links.get(d).ok_or(err(CliErrorCode::DeviceOffline))?;
            if !link.installed || !link.ready && !observe {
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
        let close = send
            .clone()
            .try_reserve_owned()
            .map_err(|_| CoreError::Busy)?;
        let bytes = terms
            .streams
            .values()
            .find(|t| t.owner == owner)
            .map(|t| t.bytes.clone())
            .unwrap_or_else(|| Arc::new(Semaphore::new(1024 * 1024)));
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
                close: Some(close),
                bytes,
            },
        );
        drop(terms);
        if let Err(e)=self.frame(d,socket,json!({"type":"cli.term.open","ref":r,"sid":id,"cols":v["cols"],"rows":v["rows"],"observe":observe})){self.terms()?.streams.remove(&id);return Err(e);}
        let h = self.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(15)).await;
            let expired = h.terms().ok().and_then(|mut terms| {
                if terms.streams.get(&id).is_some_and(|t| !t.opened) {
                    terms.streams.remove(&id)
                } else {
                    None
                }
            });
            if let Some(mut t) = expired {
                let _ = h.frame(
                    &t.device,
                    t.socket,
                    json!({"type":"cli.term.close","sid":id}),
                );
                t.finish(json!({"type":"error","code":"unknown","req":t.req,"message":"terminal open timed out"}));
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
        let device = t.device.clone();
        let socket = t.socket;
        let opened = t.opened;
        let observe = t.observe;
        if let Some(b) = input {
            drop(terms);
            if !opened {
                return Ok(());
            }
            if observe {
                return Err(err(CliErrorCode::ReadOnly));
            }
            let ready = self
                .links()?
                .get(&device)
                .filter(|l| l.socket == socket)
                .map(|l| l.ready)
                .ok_or(err(CliErrorCode::DeviceOffline))?;
            if !ready {
                return Err(CoreError::Busy);
            }
            return self
                .gateway()?
                .cli_send(&device, socket, remap(b, id))
                .map_err(|e| {
                    if e == CoreError::Forbidden {
                        err(CliErrorCode::DeviceOffline)
                    } else {
                        e
                    }
                });
        }
        let msg = match string(v, "type")? {
            "term.close" => {
                terms.streams.remove(&id);
                drop(terms);
                let _ = self.frame(&device, socket, json!({"type":"cli.term.close","sid":id}));
                return Ok(());
            }
            "term.resize" => {
                drop(terms);
                if observe || !opened {
                    return Ok(());
                }
                let ready = self
                    .links()?
                    .get(&device)
                    .filter(|l| l.socket == socket)
                    .map(|l| l.ready)
                    .ok_or(err(CliErrorCode::DeviceOffline))?;
                if !ready {
                    return Err(CoreError::Busy);
                }
                size(v)?;
                return self.frame(
                    &device,
                    socket,
                    json!({"type":"cli.term.resize","sid":id,"cols":v["cols"],"rows":v["rows"]}),
                );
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
        drop(terms);
        self.frame(&device, socket, msg)
    }
    pub(super) fn close_terms(&self, id: Uuid) {
        let mut closes = Vec::new();
        if let Ok(mut terms) = self.terms() {
            terms.streams.retain(|sid, t| {
                if t.owner == id {
                    closes.push((t.device.clone(), t.socket, *sid));
                    false
                } else if t.socket == id {
                    t.finish(json!({"type":"term.closed","sid":t.sid,"reason":"device_offline"}));
                    false
                } else {
                    true
                }
            });
        }
        for (device, socket, sid) in closes {
            let _ = self.frame(&device, socket, json!({"type":"cli.term.close","sid":sid}));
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

#[tokio::test]
async fn reserved_close_survives_slow_reader_and_errors_match_wire() {
    let (send, mut rx) = mpsc::channel(2);
    let close = Some(send.clone().try_reserve_owned().unwrap());
    let mut t = Terminal {
        owner: Uuid::new_v4(),
        socket: Uuid::new_v4(),
        device: "d".into(),
        req: "r".into(),
        sid: 1,
        observe: false,
        opened: true,
        outstanding: 0,
        send,
        close,
        bytes: Arc::new(Semaphore::new(1024)),
    };
    t.text(json!({"type":"term.size"})).unwrap();
    assert_eq!(t.text(json!({"type":"term.size"})), Err(CoreError::Busy));
    t.finish(json!({"type":"term.closed","sid":1,"reason":"overflow"}));
    rx.recv().await.unwrap();
    let Message::Text(v) = rx.recv().await.unwrap().0 else {
        panic!()
    };
    assert_eq!(
        serde_json::from_str::<Value>(&v).unwrap()["reason"],
        "overflow"
    );
}
