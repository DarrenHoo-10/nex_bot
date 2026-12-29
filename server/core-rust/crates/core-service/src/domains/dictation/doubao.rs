use super::*;
use flate2::{Compression, read::GzDecoder, write::GzEncoder};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::io::{Read, Write};
use tokio_tungstenite::{
    connect_async_with_config,
    tungstenite::{Message as Wire, client::IntoClientRequest, protocol::WebSocketConfig},
};
use uuid::Uuid;
use zeroize::Zeroizing;
const MAX_REPLY: usize = 1024 * 1024;
const PACKET: usize = 6400;
pub struct Doubao {
    key: Zeroizing<String>,
    resource: String,
    hotwords: Vec<String>,
    endpoint: String,
}
impl Doubao {
    pub(super) fn from_environment(hotwords: Vec<String>) -> Option<Self> {
        Some(Self {
            key: Zeroizing::new(env("NEXBOT_DOUBAO_ASR_API_KEY")?),
            resource: env("NEXBOT_DOUBAO_ASR_RESOURCE_ID")
                .unwrap_or_else(|| "volc.seedasr.sauc.duration".into()),
            hotwords,
            endpoint: "wss://openspeech.bytedance.com/api/v3/sauc/bigmodel_async".into(),
        })
    }
    fn config(&self) -> Value {
        let mut request = json!({"user":{"uid":"nexbot"},"audio":{"format":"pcm","codec":"raw","rate":16000,"bits":16,"channel":1},
 "request":{"model_name":"bigmodel","result_type":"full","enable_punc":true,"enable_itn":true,"enable_nonstream":true}});
        if !self.hotwords.is_empty() {
            let words = self
                .hotwords
                .iter()
                .map(|word| json!({"word":word}))
                .collect::<Vec<_>>();
            request["request"]["corpus"] = json!({"context":json!({"hotwords":words}).to_string()})
        }
        request
    }
    async fn run(
        &self,
        mut input: mpsc::Receiver<Input>,
        events: mpsc::Sender<Event>,
    ) -> Result<()> {
        let id = Uuid::new_v4().to_string();
        let mut req = self
            .endpoint
            .as_str()
            .into_client_request()
            .map_err(|_| CoreError::Internal)?;
        for (name, value) in [
            ("X-Api-Key", self.key.as_str()),
            ("X-Api-Resource-Id", &self.resource),
            ("X-Api-Request-Id", &id),
            ("X-Api-Connect-Id", &id),
        ] {
            let mut value = value
                .parse::<axum::http::HeaderValue>()
                .map_err(|_| CoreError::Invalid)?;
            value.set_sensitive(true);
            req.headers_mut().insert(name, value);
        }
        let cfg = WebSocketConfig::default()
            .max_message_size(Some(MAX_REPLY))
            .max_frame_size(Some(MAX_REPLY))
            .write_buffer_size(0)
            .max_write_buffer_size(128000);
        let (mut ws, _) = timeout(HANDSHAKE, connect_async_with_config(req, Some(cfg), false))
            .await
            .map_err(|_| CoreError::Timeout)?
            .map_err(|_| CoreError::Busy)?;
        ws.send(packet(true, 1, self.config().to_string().as_bytes())?)
            .await
            .map_err(|_| CoreError::Busy)?;
        let mut seq = 2;
        let mut ready = false;
        let mut finishing = false;
        let mut pending = Vec::with_capacity(PACKET);
        let mut latest = String::new();
        loop {
            tokio::select! {
            data=ws.next()=>{
            let bytes=match data{
            Some(Ok(Wire::Binary(bytes)))=>bytes,Some(Ok(Wire::Ping(_)|Wire::Pong(_)))=>continue,_=>return Err(CoreError::Busy)
            };
            let (text,last)=decode(&bytes)?;
            if !ready{ready=true;emit(&events,Event::Ready).await?}
            if text.is_some()||last{
            if let Some(text)=text{latest=text}
            emit(&events,Event::Transcript{text:latest.clone(),last}).await?;
            }
            if last{return Ok(())}
            }
            action=input.recv(),if ready&&!finishing=>match action{
            Some(Input::Audio(pcm,_permit))=>{
            pending.extend_from_slice(&pcm);
            // Retain one packet so the final signed sequence always carries audio.
            while pending.len()>PACKET{
            ws.send(packet(false,seq,&pending[..PACKET])?).await.map_err(|_|CoreError::Busy)?;
            pending.drain(..PACKET);seq+=1
            }
            }
            Some(Input::Finish)=>{finishing=true;ws.send(packet(false,-seq,&pending)?).await.map_err(|_|CoreError::Busy)?;pending.clear()}
            None=>return Err(CoreError::Busy)
            }
            }
        }
    }
}
impl Provider for Doubao {
    fn recognize<'a>(
        &'a self,
        input: mpsc::Receiver<Input>,
        events: mpsc::Sender<Event>,
    ) -> Pending<'a, ()> {
        Box::pin(self.run(input, events))
    }
    fn warmup(&self) -> Pending<'_, ()> {
        Box::pin(async {
            if self.key.is_empty() {
                Err(CoreError::Invalid)
            } else {
                Ok(())
            }
        })
    }
}
fn packet(request: bool, sequence: i32, bytes: &[u8]) -> Result<Wire> {
    let mut gzip = GzEncoder::new(Vec::new(), Compression::default());
    gzip.write_all(bytes).map_err(|_| CoreError::Internal)?;
    let bytes = gzip.finish().map_err(|_| CoreError::Internal)?;
    let mut out = vec![
        0x11,
        (if request { 0x10 } else { 0x20 }) | if sequence < 0 { 3 } else { 1 },
        if request { 0x11 } else { 1 },
        0,
    ];
    out.extend(sequence.to_be_bytes());
    out.extend((bytes.len() as u32).to_be_bytes());
    out.extend(bytes);
    Ok(Wire::binary(out))
}
fn decode(frame: &[u8]) -> Result<(Option<String>, bool)> {
    if frame.len() < 8 || frame.len() > MAX_REPLY || frame[0] >> 4 != 1 || frame[1] >> 4 != 9 {
        return Err(CoreError::Invalid);
    }
    let flags = frame[1] & 15;
    let compression = frame[2] & 15;
    let header = usize::from(frame[0] & 15) * 4;
    let offset = header + if flags & 1 != 0 { 4 } else { 0 } + if flags & 4 != 0 { 4 } else { 0 };
    if header < 4 || offset + 4 > frame.len() || compression > 1 {
        return Err(CoreError::Invalid);
    }
    let length = u32::from_be_bytes(
        frame[offset..offset + 4]
            .try_into()
            .map_err(|_| CoreError::Invalid)?,
    ) as usize;
    let payload = &frame[offset + 4..];
    if payload.len() != length {
        return Err(CoreError::Invalid);
    }
    let mut raw = vec![];
    let payload = if compression == 1 && !payload.is_empty() {
        GzDecoder::new(payload)
            .take((MAX_REPLY + 1) as u64)
            .read_to_end(&mut raw)
            .map_err(|_| CoreError::Invalid)?;
        if raw.len() > MAX_REPLY {
            return Err(CoreError::TooLarge);
        }
        &raw[..]
    } else {
        payload
    };
    let reply: Value = if payload.is_empty() {
        json!({})
    } else {
        serde_json::from_slice(payload).map_err(|_| CoreError::Invalid)?
    };
    if !reply.is_object()
        || reply
            .get("code")
            .is_some_and(|c| !c.is_null() && c != 0 && c != 1000 && c != 20000000)
    {
        return Err(CoreError::Invalid);
    }
    let text = reply["result"]
        .get("text")
        .map(|v| v.as_str().map(str::to_owned).ok_or(CoreError::Invalid))
        .transpose()?;
    Ok((text, flags & 2 != 0))
}
#[cfg(test)]
mod tests {
    use super::*;
    fn reply(last: bool, text: &str) -> Wire {
        let raw = json!({"result":{"text":text},"code":1000}).to_string();
        let mut bytes = vec![0x11, if last { 0x92 } else { 0x90 }, 0x10, 0];
        bytes.extend((raw.len() as u32).to_be_bytes());
        bytes.extend(raw.as_bytes());
        Wire::binary(bytes)
    }
    #[tokio::test]
    async fn loopback_signed_packets() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let adapter = Doubao {
            key: Zeroizing::new("fixture".into()),
            resource: "fixture".into(),
            hotwords: vec!["测试".into()],
            endpoint: format!("ws://{addr}"),
        };
        let (tx, rx) = mpsc::channel(4);
        let (ev, mut events) = mpsc::channel(4);
        let fake = async {
            let mut ws = tokio_tungstenite::accept_async(listener.accept().await.unwrap().0)
                .await
                .unwrap();
            let config = ws.next().await.unwrap().unwrap().into_data();
            assert_eq!(&config[..8], &[17, 17, 17, 0, 0, 0, 0, 1]);
            ws.send(reply(false, "预览")).await.unwrap();
            for seq in [2i32, -3] {
                let data = ws.next().await.unwrap().unwrap().into_data();
                assert_eq!(data[1], if seq < 0 { 35 } else { 33 });
                assert_eq!(&data[4..8], &seq.to_be_bytes());
                let mut pcm = vec![];
                GzDecoder::new(&data[12..]).read_to_end(&mut pcm).unwrap();
                assert_eq!(pcm.len(), PACKET);
            }
            ws.send(reply(true, "最终")).await.unwrap();
        };
        let client = async {
            assert_eq!(events.recv().await, Some(Event::Ready));
            assert_eq!(
                events.recv().await,
                Some(Event::Transcript {
                    text: "预览".into(),
                    last: false
                })
            );
            let capacity = Arc::new(tokio::sync::Semaphore::new(MAX_QUEUE));
            tx.send(queued(vec![0; PACKET * 2], &capacity).unwrap())
                .await
                .unwrap();
            tx.send(Input::Finish).await.unwrap();
            assert_eq!(
                events.recv().await,
                Some(Event::Transcript {
                    text: "最终".into(),
                    last: true
                })
            );
        };
        let (result, _, _) = tokio::join!(adapter.run(rx, ev), fake, client);
        result.unwrap();
        assert!(decode(&[0x11, 0x90, 0x11, 0, 0, 0, 0, 1, 0]).is_err());
    }
}
