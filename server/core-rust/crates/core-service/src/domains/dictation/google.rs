//! Only the fields used by google.cloud.speech.v2.StreamingRecognize.
//! Tags correspond to cloud_speech.proto, including the two request oneof arms.
use super::{
    Arc, CoreError, Duration, Event, HANDSHAKE, Input, Instant, Pending, Provider, Result, emit,
    env, mpsc,
};
use futures_util::stream;
use tokio::sync::{Mutex, OnceCell};
use tonic::{
    client::Grpc,
    codegen::http::uri::PathAndQuery,
    transport::{Channel, ClientTlsConfig, Endpoint},
};

#[derive(Clone, PartialEq, prost::Message)]
struct Recognize {
    #[prost(string, tag = "3")]
    recognizer: String,
    #[prost(message, optional, tag = "6")]
    streaming_config: Option<StreamingConfig>,
    #[prost(bytes, tag = "5")]
    audio: Vec<u8>,
}
#[derive(Clone, PartialEq, prost::Message)]
struct StreamingConfig {
    #[prost(message, optional, tag = "1")]
    config: Option<Config>,
    #[prost(message, optional, tag = "2")]
    streaming_features: Option<StreamingFeatures>,
}
#[derive(Clone, PartialEq, prost::Message)]
struct StreamingFeatures {
    #[prost(bool, tag = "2")]
    interim_results: bool,
}
#[derive(Clone, PartialEq, prost::Message)]
struct Config {
    #[prost(message, optional, tag = "8")]
    explicit_decoding_config: Option<Decoding>,
    #[prost(string, tag = "9")]
    model: String,
    #[prost(string, repeated, tag = "10")]
    language_codes: Vec<String>,
    #[prost(message, optional, tag = "2")]
    features: Option<Features>,
    #[prost(message, optional, tag = "6")]
    adaptation: Option<Adaptation>,
}
#[derive(Clone, PartialEq, prost::Message)]
struct Decoding {
    #[prost(int32, tag = "1")]
    encoding: i32,
    #[prost(int32, tag = "2")]
    sample_rate_hertz: i32,
    #[prost(int32, tag = "3")]
    audio_channel_count: i32,
}
#[derive(Clone, PartialEq, prost::Message)]
struct Features {
    #[prost(bool, tag = "4")]
    enable_automatic_punctuation: bool,
}
#[derive(Clone, PartialEq, prost::Message)]
struct Adaptation {
    #[prost(message, repeated, tag = "1")]
    phrase_sets: Vec<AdaptationSet>,
}
#[derive(Clone, PartialEq, prost::Message)]
struct AdaptationSet {
    #[prost(message, optional, tag = "2")]
    inline_phrase_set: Option<PhraseSet>,
}
#[derive(Clone, PartialEq, prost::Message)]
struct PhraseSet {
    #[prost(message, repeated, tag = "3")]
    phrases: Vec<Phrase>,
}
#[derive(Clone, PartialEq, prost::Message)]
struct Phrase {
    #[prost(string, tag = "1")]
    value: String,
}
#[derive(Clone, PartialEq, prost::Message)]
struct Response {
    #[prost(message, repeated, tag = "6")]
    results: Vec<Segment>,
}
#[derive(Clone, PartialEq, prost::Message)]
struct Segment {
    #[prost(message, repeated, tag = "1")]
    alternatives: Vec<Alternative>,
    #[prost(bool, tag = "2")]
    is_final: bool,
}
#[derive(Clone, PartialEq, prost::Message)]
struct Alternative {
    #[prost(string, tag = "1")]
    transcript: String,
}

const PACKET: usize = 12 * 1024;
const CUTOFF: Duration = Duration::from_secs(295);
pub struct Google {
    endpoint: Endpoint,
    initial: Recognize,
    channel: Mutex<Option<Arc<Channel>>>,
    auth: OnceCell<Arc<dyn gcp_auth::TokenProvider>>,
}
fn config(
    project: &str,
    location: &str,
    model: String,
    language: String,
    hotwords: Vec<String>,
) -> Recognize {
    let adaptation = (!hotwords.is_empty()).then(|| Adaptation {
        phrase_sets: vec![AdaptationSet {
            inline_phrase_set: Some(PhraseSet {
                phrases: hotwords.into_iter().map(|value| Phrase { value }).collect(),
            }),
        }],
    });
    Recognize {
        recognizer: format!("projects/{project}/locations/{location}/recognizers/_"),
        streaming_config: Some(StreamingConfig {
            config: Some(Config {
                explicit_decoding_config: Some(Decoding {
                    encoding: 1,
                    sample_rate_hertz: 16000,
                    audio_channel_count: 1,
                }),
                model,
                language_codes: vec![language],
                features: Some(Features {
                    enable_automatic_punctuation: true,
                }),
                adaptation,
            }),
            streaming_features: Some(StreamingFeatures {
                interim_results: true,
            }),
        }),
        audio: vec![],
    }
}
impl Google {
    pub(super) fn from_environment(hotwords: Vec<String>) -> Option<Self> {
        let project =
            env("NEXBOT_GOOGLE_STT_PROJECT_ID").or_else(|| env("GOOGLE_CLOUD_PROJECT"))?;
        let location = env("NEXBOT_GOOGLE_STT_LOCATION").unwrap_or_else(|| "us".into());
        if !project.starts_with(|c: char| c.is_ascii_alphanumeric())
            || !project
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b".:-".contains(&b))
            || !location.starts_with(|c: char| c.is_ascii_lowercase())
            || !location
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        {
            return None;
        }
        let host = if location == "global" {
            "speech.googleapis.com".into()
        } else {
            format!("{location}-speech.googleapis.com")
        };
        let endpoint = Endpoint::from_shared(format!("https://{host}"))
            .ok()?
            .tls_config(ClientTlsConfig::new().with_webpki_roots())
            .ok()?
            .connect_timeout(HANDSHAKE)
            .http2_keep_alive_interval(Duration::from_secs(60))
            .keep_alive_while_idle(true);
        let model = env("NEXBOT_GOOGLE_STT_MODEL").unwrap_or_else(|| "chirp_3".into());
        let language = env("NEXBOT_GOOGLE_STT_LANGUAGE").unwrap_or_else(|| "cmn-Hans-CN".into());
        Some(Self {
            endpoint,
            initial: config(&project, &location, model, language, hotwords),
            channel: Mutex::default(),
            auth: OnceCell::new(),
        })
    }
    async fn connection(&self) -> Result<Arc<Channel>> {
        let mut slot = self.channel.lock().await;
        if let Some(shared) = slot.as_ref() {
            return Ok(shared.clone());
        }
        let channel = Arc::new(self.endpoint.connect().await.map_err(|_| CoreError::Busy)?);
        *slot = Some(channel.clone());
        Ok(channel)
    }
    async fn run(&self, rx: mpsc::Receiver<Input>, events: mpsc::Sender<Event>) -> Result<()> {
        let provider = self
            .auth
            .get_or_try_init(gcp_auth::provider)
            .await
            .map_err(|_| CoreError::Unauthorized)?;
        let token = provider
            .token(&["https://www.googleapis.com/auth/cloud-platform"])
            .await
            .map_err(|_| CoreError::Unauthorized)?;
        let channel = self.connection().await?;
        let result = self
            .stream((*channel).clone(), rx, events, token.as_str())
            .await;
        if result.is_err() {
            let mut slot = self.channel.lock().await;
            if slot.as_ref().is_some_and(|c| Arc::ptr_eq(c, &channel)) {
                *slot = None
            }
        }
        result
    }
    async fn stream(
        &self,
        channel: Channel,
        rx: mpsc::Receiver<Input>,
        events: mpsc::Sender<Event>,
        token: &str,
    ) -> Result<()> {
        let mut client = Grpc::new(channel).max_decoding_message_size(1024 * 1024);
        client.ready().await.map_err(|_| CoreError::Busy)?;
        let mut request = tonic::Request::new(packets(self.initial.clone(), rx, events.clone()));
        let mut auth = tonic::metadata::MetadataValue::try_from(format!("Bearer {token}"))
            .map_err(|_| CoreError::Invalid)?;
        auth.set_sensitive(true);
        request.metadata_mut().insert("authorization", auth);
        let recognizer = format!(
            "recognizer={}",
            self.initial
                .recognizer
                .replace('/', "%2F")
                .replace(':', "%3A")
        );
        request.metadata_mut().insert(
            "x-goog-request-params",
            recognizer.parse().map_err(|_| CoreError::Invalid)?,
        );
        let codec = tonic_prost::ProstCodec::<Recognize, Response>::default();
        let path = PathAndQuery::from_static("/google.cloud.speech.v2.Speech/StreamingRecognize");
        let mut responses = client
            .streaming(request, path, codec)
            .await
            .map_err(|_| CoreError::Busy)?
            .into_inner();
        let mut committed = String::new();
        while let Some(response) = responses.message().await.map_err(|_| CoreError::Busy)? {
            if let Some(text) = merge(&mut committed, response) {
                emit(&events, Event::Transcript { text, last: false }).await?
            }
        }
        // A successful end of tonic's message stream has checked grpc-status.
        emit(
            &events,
            Event::Transcript {
                text: committed,
                last: true,
            },
        )
        .await
    }
}
fn packets(
    initial: Recognize,
    rx: mpsc::Receiver<Input>,
    events: mpsc::Sender<Event>,
) -> impl futures_util::Stream<Item = Recognize> + Send + 'static {
    let mut first = Some((initial, events));
    let deadline = Instant::now() + CUTOFF;
    stream::unfold((rx, Vec::new()), move |(mut rx, mut pending)| {
        let init = first.take();
        async move {
            if let Some((initial, events)) = init {
                events.send(Event::Ready).await.ok()?;
                return Some((initial, (rx, pending)));
            }
            if pending.is_empty() {
                match tokio::time::timeout_at(deadline, rx.recv()).await.ok()?? {
                    Input::Audio(pcm, _permit) => pending = pcm,
                    Input::Finish => return None,
                }
            }
            let n = pending.len().min(PACKET);
            let audio = pending.drain(..n).collect();
            Some((
                Recognize {
                    audio,
                    ..Default::default()
                },
                (rx, pending),
            ))
        }
    })
}
fn merge(committed: &mut String, response: Response) -> Option<String> {
    let mut interim = String::new();
    let mut text = false;
    for segment in response.results {
        if let Some(choice) = segment
            .alternatives
            .first()
            .filter(|a| !a.transcript.is_empty())
        {
            text = true;
            if segment.is_final {
                committed.push_str(&choice.transcript)
            } else {
                interim.push_str(&choice.transcript)
            }
        }
    }
    text.then(|| format!("{committed}{interim}"))
}
impl Provider for Google {
    fn half_close_after(&self) -> Option<Duration> {
        Some(CUTOFF)
    }
    fn recognize<'a>(
        &'a self,
        rx: mpsc::Receiver<Input>,
        events: mpsc::Sender<Event>,
    ) -> Pending<'a, ()> {
        Box::pin(self.run(rx, events))
    }
    fn warmup(&self) -> Pending<'_, ()> {
        Box::pin(async move { self.connection().await.map(|_| ()) })
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::StreamExt;
    #[tokio::test]
    async fn config_first_then_audio_and_clean_half_close() {
        let initial = config(
            "test",
            "us",
            "chirp_3".into(),
            "cmn-Hans-CN".into(),
            vec!["NexBot".into()],
        );
        let (tx, rx) = mpsc::channel(3);
        let (events, mut outputs) = mpsc::channel(4);
        let mut requests = Box::pin(packets(initial.clone(), rx, events));
        assert_eq!(requests.next().await, Some(initial));
        assert_eq!(outputs.recv().await, Some(Event::Ready));
        let capacity = Arc::new(tokio::sync::Semaphore::new(128000));
        tx.send(core_domain::domains::dictation::queued(vec![1; PACKET + 2], &capacity).unwrap())
            .await
            .unwrap();
        tx.send(Input::Finish).await.unwrap();
        for n in [PACKET, 2] {
            let frame = requests.next().await.unwrap();
            assert!(frame.recognizer.is_empty() && frame.streaming_config.is_none());
            assert_eq!(frame.audio.len(), n)
        }
        assert!(requests.next().await.is_none());
        let segment = |s: &str, is_final| Segment {
            alternatives: vec![Alternative {
                transcript: s.into(),
            }],
            is_final,
        };
        let mut committed = String::new();
        let line = merge(
            &mut committed,
            Response {
                results: vec![segment("听", true), segment("写中", false)],
            },
        );
        assert_eq!(line.as_deref(), Some("听写中"));
        let line = merge(
            &mut committed,
            Response {
                results: vec![segment("写。 ", true), segment("A", false)],
            },
        );
        assert_eq!(line.as_deref(), Some("听写。 A"));
        assert_eq!(committed, "听写。 ");
    }
}
