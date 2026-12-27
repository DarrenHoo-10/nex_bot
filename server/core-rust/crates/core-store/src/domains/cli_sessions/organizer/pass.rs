//! A request owns this buffer. The SQL phase only collects ciphertext.
//! Plaintext is used on the next pass only after the same caller has
//! obtained the identical authorized window again, including its generation.
use super::*;
use std::{future::Future, sync::Mutex};

#[derive(Default)]
struct Pages {
    pending: Vec<(Arc<WorkspaceCipher>, Window)>,
    ready: Vec<(Window, Option<Batch>)>,
}

tokio::task_local! {
    static PAGES: Arc<Mutex<Pages>>;
}

/// Scope one authenticated preflight or one organizer job. Never keep this
/// in AppState or share it across caller requests.
#[derive(Default)]
pub struct TurnPass(Arc<Mutex<Pages>>);

impl TurnPass {
    pub async fn scope<F: Future>(&self, work: F) -> F::Output {
        PAGES.scope(self.0.clone(), work).await
    }

    /// Call only once the collecting transaction has ended.
    pub async fn finish(&self) -> Result<bool> {
        let pending = std::mem::take(&mut self.0.lock().map_err(|_| CoreError::Internal)?.pending);
        if pending.is_empty() {
            return Ok(false);
        }
        let decoded = tokio::task::spawn_blocking(move || {
            pending
                .into_iter()
                .map(|(cipher, window)| {
                    let result = OrganizerTurns { cipher }.decode(&window)?;
                    Ok((window, result))
                })
                .collect::<Result<Vec<_>>>()
        })
        .await
        .map_err(|_| CoreError::Internal)??;
        self.0
            .lock()
            .map_err(|_| CoreError::Internal)?
            .ready
            .extend(decoded);
        Ok(true)
    }

    /// A read preflight is side-effect free. End the borrowed snapshot,
    /// decode once, then repeat its authority checks in a fresh snapshot.
    pub async fn read<F, Fut, T>(mut read: F) -> Result<T>
    where
        F: FnMut() -> Fut,
        Fut: Future<Output = Result<T>>,
    {
        let pass = Self::default();
        let first = pass.scope(read()).await?;
        if !pass.finish().await? {
            return Ok(first);
        }
        drop(first);
        let result = pass.scope(read()).await?;
        if !pass
            .0
            .lock()
            .map_err(|_| CoreError::Internal)?
            .pending
            .is_empty()
        {
            return Err(CoreError::Busy);
        }
        Ok(result)
    }

    pub(super) fn select(
        cipher: &Arc<WorkspaceCipher>,
        window: Window,
        read: bool,
    ) -> Result<Option<Batch>> {
        PAGES
            .try_with(|pages| {
                let mut pages = pages.lock().map_err(|_| CoreError::Internal)?;
                if let Some((_, batch)) = pages.ready.iter().find(|(key, _)| key == &window) {
                    return Ok(batch.clone());
                }
                if pages.pending.len() + pages.ready.len() >= 32 {
                    return Err(CoreError::Busy);
                }
                pages.pending.push((cipher.clone(), window));
                if read {
                    // The first read result is never published by read().
                    Ok(None)
                } else {
                    Err(CoreError::Legacy {
                        status: 503,
                        code: Some("cli_turn_preparation"),
                        message: "正在准备会话材料".into(),
                    })
                }
            })
            .map_err(|_| CoreError::MissingService)?
    }
}
