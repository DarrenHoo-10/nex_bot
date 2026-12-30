use super::*;

#[test]
fn checkpoint_retries_only_uncommitted_busy_writes() {
    assert_eq!(
        checkpoint_retry(&CoreError::Busy, 0),
        Some(Duration::from_millis(50))
    );
    assert_eq!(
        checkpoint_retry(&CoreError::Busy, 1),
        Some(Duration::from_millis(100))
    );
    assert_eq!(checkpoint_retry(&CoreError::Busy, 2), None);
    for error in [
        CoreError::ServiceStopping,
        CoreError::StaleFence,
        CoreError::Conflict,
        CoreError::InputMismatch,
        CoreError::Forbidden,
        CoreError::Timeout,
        CoreError::UnknownEffect,
        CoreError::Internal,
    ] {
        assert_eq!(checkpoint_retry(&error, 0), None);
    }
}

#[tokio::test]
async fn prompt_refresh_disables_speculation_without_hiding_authority_errors() {
    for error in [CoreError::Busy, CoreError::Timeout, CoreError::Internal] {
        PromptCache::scope(async {
            assert!(PromptCache::needs_refresh());
            assert_eq!(finish_prompt_refresh(Err(error)), Ok(()));
            assert!(!PromptCache::needs_refresh());
        })
        .await;
    }
    for error in [
        CoreError::StaleFence,
        CoreError::Forbidden,
        CoreError::Unauthorized,
    ] {
        PromptCache::scope(async {
            assert_eq!(finish_prompt_refresh(Err(error.clone())), Err(error));
            assert!(!PromptCache::needs_refresh());
        })
        .await;
    }
}
