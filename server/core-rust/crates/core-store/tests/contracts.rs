#![cfg(feature = "test-support")]

use core_domain::{CoreError, Result};
use core_store::events::*;
use core_store::test_support::{MemoryStore, workspace};
use core_store::{ReadTx, Store, WriteTx};
use uuid::Uuid;

fn input() -> InputKey {
    InputKey {
        scope: InputScope::Bot("assistant".into()),
        client_id: "m1".into(),
    }
}

fn accepted() -> InputReceipt {
    InputReceipt {
        task_id: Some("task".into()),
        conversation_id: "conversation".into(),
        message_id: Some("message".into()),
    }
}

fn effect(wid: Uuid) -> Result<Effect> {
    Ok(Effect {
        wid,
        key: EffectKey::new("dispatch", "m1", "assistant", 0)?,
        kind: "dispatch".into(),
        payload_ref: "task".into(),
        due_ms: 100,
    })
}

#[tokio::test]
async fn lost_ack_replays_original_receipt_once() -> Result<()> {
    let (ctx, fence) = workspace(Uuid::from_u128(10), 1);
    let store = MemoryStore::new(fence.clone());
    let hash = RequestHash::of(b"input");
    let mut tx = store.write(&ctx, &fence).await?;
    assert!(tx.reserve_input(input(), hash).await? == ReceiptState::Reserved);
    assert!(matches!(
        tx.reserve_input(input(), RequestHash::of(b"changed before commit"))
            .await,
        Err(CoreError::InputMismatch)
    ));
    tx.complete_input(&input(), accepted()).await?;
    assert_eq!(
        tx.append_event(Change {
            kind: "message".into(),
            created_ms: 100
        })
        .await?,
        Cursor(1)
    );
    let key = tx.enqueue(effect(ctx.wid())?).await?;
    assert!(tx.enqueue(effect(ctx.wid())?).await? == key);
    let committed = tx.commit().await?;
    assert_eq!(committed.cursor, Cursor(1));
    assert_eq!(committed.effects.len(), 1);
    drop(committed); // transport disconnected before ACK

    let mut retry = store.write(&ctx, &fence).await?;
    assert!(retry.reserve_input(input(), hash).await? == ReceiptState::Replay(accepted()));
    let duplicate = retry.commit().await?;
    assert_eq!(duplicate.cursor, Cursor(1));
    assert!(duplicate.effects.is_empty());
    let mut tx = store.write(&ctx, &fence).await?;
    assert!(matches!(
        tx.reserve_input(input(), RequestHash::of(b"different"))
            .await,
        Err(CoreError::InputMismatch)
    ));
    Ok(())
}

#[tokio::test]
async fn dropped_or_incomplete_writes_publish_nothing() -> Result<()> {
    let (ctx, fence) = workspace(Uuid::from_u128(10), 1);
    let store = MemoryStore::new(fence.clone());
    let mut tx = store.write(&ctx, &fence).await?;
    tx.append_event(Change {
        kind: "message".into(),
        created_ms: 100,
    })
    .await?;
    let key = tx.enqueue(effect(ctx.wid())?).await?;
    drop(tx);
    let mut tx = store.write(&ctx, &fence).await?;
    let hash = RequestHash::of(b"input");
    tx.reserve_input(input(), hash).await?;
    assert!(matches!(tx.commit().await, Err(CoreError::Conflict)));
    let mut read = store.read(&ctx).await?;
    assert_eq!(read.cursor().await?, Cursor(0));
    assert!(read.receipt(&input(), hash).await?.is_none());
    assert_eq!(read.effect_state(&key).await?, None);
    Ok(())
}

#[tokio::test]
async fn cross_workspace_and_stale_owner_are_denied() -> Result<()> {
    let (ctx, old) = workspace(Uuid::from_u128(10), 1);
    let (other, foreign) = workspace(Uuid::from_u128(11), 1);
    let store = MemoryStore::new(old.clone());
    assert!(matches!(
        store.read(&other).await,
        Err(CoreError::Forbidden)
    ));
    assert!(matches!(
        store.write(&ctx, &foreign).await,
        Err(CoreError::Forbidden)
    ));
    let mut tx = store.write(&ctx, &old).await?;
    assert!(matches!(
        tx.enqueue(effect(other.wid())?).await,
        Err(CoreError::Forbidden)
    ));
    drop(tx);
    let (_, new) = workspace(ctx.wid(), 2);
    store.take_over(new.clone()).await?;
    assert!(matches!(
        store.write(&ctx, &old).await,
        Err(CoreError::StaleFence)
    ));
    store.write(&ctx, &new).await?.commit().await?;
    Ok(())
}

#[tokio::test]
async fn interrupted_send_cannot_be_requeued_by_a_new_owner() -> Result<()> {
    let (ctx, old) = workspace(Uuid::from_u128(10), 1);
    let store = MemoryStore::new(old.clone());
    let mut tx = store.write(&ctx, &old).await?;
    let key = tx.enqueue(effect(ctx.wid())?).await?;
    tx.commit().await?;
    store.interrupt_sending(&key).await?;
    let (_, new) = workspace(ctx.wid(), 2);
    store.take_over(new.clone()).await?;
    let mut retry = store.write(&ctx, &new).await?;
    let intent = effect(ctx.wid())?;
    assert!(intent.key == key);
    assert!(EffectKey::from_stored(key.as_str())? == key);
    assert_eq!(retry.effect_state(&key).await?, Some(EffectState::Unknown));
    assert!(matches!(
        retry.enqueue(intent).await,
        Err(CoreError::UnknownEffect)
    ));
    assert_eq!(
        EffectState::Claimed.after_interruption(),
        EffectState::Ready
    );
    Ok(())
}
