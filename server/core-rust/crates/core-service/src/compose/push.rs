//! W can enable APNs only with the authoritative alert and activity reader.
use super::*;
use crate::domains::sync_push::{Push, apns};
use core_domain::domains::{
    devices::Identity,
    sync_push::{Delivery, Notifications, Payload, Pending, ProviderResult, now_ms},
};
use core_wire::domains::sync_push::{Channel, PushRef};

/// Look up the current event by reference, recheck unread/reminder state and
/// apply the workspace masks. None means the event has definitively ended.
pub trait Payloads: Send + Sync {
    fn current<'a>(
        &'a self,
        job: &'a WorkspaceContext,
        event: &'a PushRef,
        session: &'a str,
        sounds: &'a apns::Sounds,
        call: &'a Call,
    ) -> Pending<'a, Option<Payload>>;
}

pub struct Apple {
    pub source: Arc<dyn Payloads>,
    pub cipher: WorkspaceCipher,
    pub provider: apns::Apns,
}
pub(super) fn from_environment(
    store: PgStore,
    cipher: WorkspaceCipher,
    payload_cipher: WorkspaceCipher,
    vault: VaultKey,
) -> Option<Apple> {
    apns::Apns::from_environment().map(|provider| Apple {
        source: Arc::new(super::push_payloads::Authoritative::new(
            store,
            payload_cipher,
            vault,
        )),
        cipher,
        provider,
    })
}
impl Apple {
    pub(super) fn install(
        self,
        auth: Arc<WorkspaceAuth>,
        identity: Arc<dyn Identity>,
        job: WorkspaceContext,
    ) -> Push {
        Push {
            topic: Some(self.provider.topic.clone()),
            cipher: self.cipher,
            directory: auth,
            provider: Arc::new(Sender {
                content: Content {
                    identity,
                    job,
                    source: self.source,
                    sounds: Default::default(),
                },
                provider: self.provider,
            }),
        }
    }
}

struct Sender {
    content: Content,
    provider: apns::Apns,
}
pub(super) struct Content {
    identity: Arc<dyn Identity>,
    job: WorkspaceContext,
    source: Arc<dyn Payloads>,
    sounds: apns::Sounds,
}

impl Content {
    #[cfg(test)]
    pub(super) fn new(
        job: WorkspaceContext,
        identity: Arc<dyn Identity>,
        source: Arc<dyn Payloads>,
    ) -> Self {
        Self {
            identity,
            job,
            source,
            sounds: Default::default(),
        }
    }
    pub(super) fn prepare<'a>(
        &'a self,
        wid: Uuid,
        reference: &'a PushRef,
        session: Option<&'a str>,
        call: &'a Call,
    ) -> Pending<'a, Option<Payload>> {
        Box::pin(async move {
            call.check()?;
            if wid != self.job.wid() {
                return Err(CoreError::Forbidden);
            }
            if !matches!(reference.channel, Channel::Apns | Channel::Activity) {
                return super::push_channels::prepare(reference.channel);
            }
            let session = session
                .filter(|s| !s.is_empty())
                .ok_or(CoreError::Forbidden)?;
            if reference.expires_ms <= now_ms()
                || !self.identity.phone_active(&self.job, session, call).await?
            {
                return Ok(None);
            }
            self.source
                .current(&self.job, reference, session, &self.sounds, call)
                .await
        })
    }
}

impl Notifications for Sender {
    fn prepare<'a>(
        &'a self,
        wid: Uuid,
        reference: &'a PushRef,
        session: Option<&'a str>,
        call: &'a Call,
    ) -> Pending<'a, Option<Payload>> {
        self.content.prepare(wid, reference, session, call)
    }

    fn deliver<'a>(&'a self, request: Delivery, call: &'a Call) -> Pending<'a, ProviderResult> {
        Box::pin(async move {
            if !matches!(request.reference.channel, Channel::Apns | Channel::Activity) {
                return super::push_channels::deliver(request.reference.channel);
            }
            if call.check().is_err() || request.reference.expires_ms <= now_ms() {
                return Ok(ProviderResult::NotExecuted);
            }
            // The dispatcher owns the delivery timeout and receipt. A lost
            // response after send is unknown and must not cause a second send.
            self.provider.send(request).await
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core_domain::domains::devices::Login;
    use core_store::{postgres::fixture::call, test_support::workspace};
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Reader(AtomicUsize);
    impl Identity for Reader {
        fn owner<'a>(&'a self, _: &'a WorkspaceContext, _: &'a Call) -> Pending<'a, Login> {
            unreachable!()
        }
        fn phone_active<'a>(
            &'a self,
            _: &'a WorkspaceContext,
            id: &'a str,
            _: &'a Call,
        ) -> Pending<'a, bool> {
            Box::pin(async move {
                match id {
                    "live" => Ok(true),
                    "revoked" => Ok(false),
                    _ => Err(CoreError::Busy),
                }
            })
        }
    }
    impl Payloads for Reader {
        fn current<'a>(
            &'a self,
            _: &'a WorkspaceContext,
            _: &'a PushRef,
            session: &'a str,
            _: &'a apns::Sounds,
            _: &'a Call,
        ) -> Pending<'a, Option<Payload>> {
            Box::pin(async move {
                assert_eq!(session, "live");
                self.0.fetch_add(1, Ordering::SeqCst);
                Ok(Some(Payload {
                    body: "{}".into(),
                    collapse_id: "event".into(),
                }))
            })
        }
    }

    #[tokio::test]
    async fn only_live_local_apple_sessions_reach_the_payload_reader() {
        let wid = Uuid::new_v4();
        let reader = Arc::new(Reader(AtomicUsize::new(0)));
        let content = Content {
            job: workspace(wid, 1).0,
            source: reader.clone(),
            identity: reader.clone(),
            sounds: Default::default(),
        };
        let mut event = PushRef {
            channel: Channel::Apns,
            version: Uuid::new_v4(),
            digest: "fixture".into(),
            event: "notice".into(),
            expires_ms: now_ms() + 60_000,
        };
        assert_eq!(
            content
                .prepare(Uuid::new_v4(), &event, Some("live"), &call())
                .await
                .err(),
            Some(CoreError::Forbidden)
        );
        assert_eq!(
            content.prepare(wid, &event, None, &call()).await.err(),
            Some(CoreError::Forbidden)
        );
        assert_eq!(
            content
                .prepare(wid, &event, Some("busy"), &call())
                .await
                .err(),
            Some(CoreError::Busy)
        );
        assert!(
            content
                .prepare(wid, &event, Some("revoked"), &call())
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(reader.0.load(Ordering::SeqCst), 0);
        for channel in [Channel::Apns, Channel::Activity] {
            event.channel = channel;
            assert!(
                content
                    .prepare(wid, &event, Some("live"), &call())
                    .await
                    .unwrap()
                    .is_some()
            );
        }
        event.expires_ms = now_ms();
        assert!(
            content
                .prepare(wid, &event, Some("live"), &call())
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(reader.0.load(Ordering::SeqCst), 2);
    }
}
