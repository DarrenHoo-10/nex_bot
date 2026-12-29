use super::*;
use std::sync::Weak;
use tokio::sync::OnceCell;

type Slot<T> = Weak<OnceCell<Result<T>>>;
/// Share only concurrent work. A completed verification is not a cache
/// entry, and cancellation of the leader lets another waiter take over.
#[derive(Default)]
pub struct Flights<T>(Mutex<HashMap<String, Slot<T>>>);
impl<T: Clone> Flights<T> {
    pub(super) async fn join(&self, key: String, f: impl AsyncFnOnce() -> Result<T>) -> Result<T> {
        let slot = {
            let mut map = self.0.lock().await;
            map.retain(|_, v| v.strong_count() > 0);
            if let Some(slot) = map
                .get(&key)
                .and_then(Weak::upgrade)
                .filter(|v| !v.initialized())
            {
                slot
            } else {
                let slot = Arc::new(OnceCell::new());
                map.insert(key, Arc::downgrade(&slot));
                slot
            }
        };
        slot.get_or_init(|| f()).await.clone()
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn stock_waiters_keep_their_own_cancel_and_deadline_without_cancelling_the_leader() {
        use core_domain::ports::Call;
        use std::sync::atomic::{AtomicUsize, Ordering};
        let shared = Flights::<()>::default();
        let entered = tokio::sync::Notify::new();
        let release = tokio::sync::Notify::new();
        let count = AtomicUsize::new(0);
        let leader = shared.join("same".into(), async || {
            count.fetch_add(1, Ordering::SeqCst);
            entered.notify_one();
            release.notified().await;
            Ok(())
        });
        let follow = async {
            entered.notified().await;
            for cancel in [true, false] {
                let call = Call {
                    cancel: Default::default(),
                    deadline: Instant::now()
                        + if cancel {
                            Duration::from_secs(1)
                        } else {
                            Duration::from_millis(50)
                        },
                };
                let wait = delegation::bounded(
                    &call,
                    shared.join("same".into(), async || {
                        count.fetch_add(1, Ordering::SeqCst);
                        Ok(())
                    }),
                );
                let stop = async {
                    if cancel {
                        tokio::task::yield_now().await;
                        call.cancel.cancel();
                    }
                };
                let (out, ()) = tokio::join!(wait, stop);
                assert_eq!(
                    out,
                    Err(if cancel {
                        CoreError::Busy
                    } else {
                        CoreError::Timeout
                    })
                );
            }
            assert_eq!(count.load(Ordering::SeqCst), 1);
            release.notify_one();
        };
        let (out, ()) = tokio::time::timeout(Duration::from_secs(2), async {
            tokio::join!(leader, follow)
        })
        .await
        .unwrap();
        assert!(out.is_ok());
    }
    #[tokio::test]
    async fn joins_matching_scope_only_and_never_caches_failure() {
        let shared = Flights::<bool>::default();
        let (a, b, c) = tokio::join!(
            shared.join("one".into(), async || {
                tokio::task::yield_now().await;
                Err(CoreError::Timeout)
            }),
            shared.join("one".into(), async || Ok(true)),
            shared.join("two".into(), async || Ok(false)),
        );
        assert_eq!(a, Err(CoreError::Timeout));
        assert_eq!(b, a);
        assert_eq!(c, Ok(false));
        assert_eq!(shared.join("one".into(), async || Ok(true)).await, Ok(true));
    }
}
