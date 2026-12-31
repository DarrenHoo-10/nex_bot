use super::*;
use crate::http::BoundedBody;
use axum::http::Uri;
use core_domain::access::WriteFence;
use core_store::domains::sync_push::{PushBindingResult, PushResult};
use core_store::postgres::Outcome;
use core_wire::domains::sync_push::{Binding, Channel, PushRef};
use tokio::time::{Instant, timeout_at};
use uuid::Uuid;

pub(super) async fn register(
    State(app): State<AppState>,
    Required(ctx): Required<WorkspaceContext>,
    Required(fence): Required<WriteFence>,
    Required(call): Required<Call>,
    uri: Uri,
    body: BoundedBody,
) -> Result<Response, ApiError> {
    let id = session(&ctx)?;
    // Only D02's verified G proof can attest the client credential.
    if !ctx.capabilities().contains("native-bearer") {
        return Err(error(403, "仅限本人登录的客户端").into());
    }
    let sync = app.service::<Sync>()?;
    let client = sync.access.verify(&ctx, "", "", &call).await?;
    if !client.owner || client.device_id.is_none() {
        return Err(error(403, "仅限本人登录的客户端").into());
    }
    let Some((push, topic)) = sync
        .push
        .as_ref()
        .and_then(|p| p.topic.as_deref().map(|t| (p, t)))
    else {
        return Ok(ok(json!({"enabled":false})));
    };
    // A slow request body may span an explicit unregister. Do not take a
    // fresh baseline for that request once the body has finally arrived.
    let unregister = uri.path().ends_with("/unregister");
    let store = app.store()?;
    let admitted = if unregister {
        None
    } else {
        Some(store.read(&ctx).await?.push_session_revision(id).await?)
    };
    let data: Value =
        serde_json::from_slice(&body.read().await?).map_err(|_| CoreError::MalformedBody)?;
    if !data.is_object() {
        return Err(CoreError::MalformedBody.into());
    }
    let verify = async || {
        let client = sync.access.verify(&ctx, "", "", &call).await.map_err(|e| {
            if e == CoreError::Unauthorized {
                error(401, "登录已失效")
            } else {
                e
            }
        })?;
        if !client.owner || client.device_id.is_none() {
            return Err(CoreError::Forbidden);
        }
        Ok(client)
    };
    let client = verify().await?;
    if let Some(admitted) = admitted {
        let r = Registration::parse(&data, topic)?;
        let mut hashes = vec![hash(&r.token)];
        for extra in [r.activity.as_deref(), r.start_token.as_deref()]
            .into_iter()
            .flatten()
        {
            let h = hash(extra);
            if !hashes.contains(&h) {
                hashes.push(h);
            }
        }
        let binding = Binding {
            target: ctx.wid(),
            version: Uuid::new_v4(),
            hashes,
        };
        // Transfer first, so even a failed local commit disables the old owner.
        let record = PushBindingResult::prepare(
            &mut store.read(&ctx).await?,
            id,
            &client,
            &r,
            &push.cipher,
            binding.version,
        )
        .await?;
        if record.session_revision() != admitted {
            return Err(CoreError::Conflict.into());
        }
        push.directory.bind(&binding, &call).await?;
        // Only the local receipt is retryable. Both checks after the
        // transfer are read-only and run outside any database transaction.
        let current = verify().await?;
        if current.device_id != client.device_id
            || current.user_id != client.user_id
            || current.workspace_id != client.workspace_id
        {
            return Err(CoreError::Forbidden.into());
        }
        if !push.directory.current(&binding, &call).await? {
            return Err(CoreError::Conflict.into());
        }
        store.register_result(&ctx, &fence, &record).await?;
    } else {
        let mut tx = store.write(&ctx, &fence).await?;
        tx.unregister_push(id).await?;
        tx.commit().await?;
    }
    Ok(ok(json!({"enabled":true})))
}
enum Preflight {
    Skip,
    Transferred,
    Send(Delivery),
}
async fn preflight(
    run: &jobs::Run,
    sync: &Sync,
    push: &Push,
    p: &PushRef,
    call: &Call,
) -> core_domain::Result<Preflight> {
    if p.expires_ms <= now_ms() {
        return Ok(Preflight::Skip);
    }
    let store = run.state.store()?;
    let address = if matches!(p.channel, Channel::Apns | Channel::Activity) {
        let Some(address) = store.read(&run.context).await?.push_address(p).await? else {
            return Ok(Preflight::Skip);
        };
        Some(address)
    } else {
        None
    };
    let wid = run.context.wid();
    if p.channel == Channel::Activity
        && let Some(addr) = address.as_ref()
        && sync.streams.has_active_session(wid, &addr.session)
    {
        return Ok(Preflight::Skip);
    }
    let binding = Binding {
        target: wid,
        version: p.version,
        hashes: vec![p.digest.clone()],
    };
    if !push.directory.current(&binding, call).await? {
        return Ok(Preflight::Transferred);
    }
    // Payload preparation may consume the per-session sound window.
    let payload = push
        .provider
        .prepare(wid, p, address.as_ref().map(|a| a.session.as_str()), call)
        .await?;
    let Some(payload) = payload else {
        return Ok(Preflight::Skip);
    };
    let (token, sandbox) = if let Some(a) = address {
        (Some(push.cipher.decrypt(&a.ciphertext)?), a.sandbox)
    } else {
        (None, false)
    };
    Ok(Preflight::Send(Delivery {
        reference: p.clone(),
        payload,
        token,
        sandbox,
    }))
}
pub(super) async fn dispatch(run: jobs::Run) -> core_domain::Result<Option<Instant>> {
    let sync = run.state.service::<Sync>()?;
    let Some(push) = &sync.push else {
        return Ok(Some(Instant::now() + Duration::from_secs(15)));
    };
    if let Some(topic) = push.topic.as_deref()
        && !run.stop.is_cancelled()
    {
        let call = Call {
            deadline: Instant::now() + Duration::from_secs(5),
            cancel: run.stop.child_token(),
        };
        let foreground = sync.streams.active_sessions(run.context.wid());
        let _ = timeout_at(
            call.deadline,
            push.provider.refresh_activity_with_foreground(
                run.context.wid(),
                &run.fence,
                topic,
                &foreground,
                &call,
            ),
        )
        .await;
    }
    let store = run.state.store()?;
    for index in 0..16 {
        if run.stop.is_cancelled() {
            break;
        }
        let mut tx = store.write(&run.context, &run.fence).await?;
        let full = tx
            .recover_delivery_page(core_store::domains::sync_push::DeliveryQueue::Push)
            .await?;
        if index == 0 {
            tx.retire_expired_pushes(now_ms()).await?;
            if let Some(topic) = push.topic.as_deref() {
                tx.schedule_due_withdraws(topic, now_ms()).await?;
            }
        }
        let Some(attempt) = tx.claim_due("push", 1).await?.pop() else {
            let delay = if full { 0 } else { tx.push_delay().await? };
            tx.commit().await?;
            return Ok(Some(Instant::now() + Duration::from_millis(delay)));
        };
        let Ok(p) = serde_json::from_str::<PushRef>(&attempt.payload_ref) else {
            tx.end_preflight(&attempt, false).await?;
            tx.commit().await?;
            continue;
        };
        tx.commit().await?;
        let call = Call {
            deadline: Instant::now() + Duration::from_secs(12),
            cancel: run.stop.child_token(),
        };
        let checked = timeout_at(call.deadline, preflight(&run, &sync, push, &p, &call)).await;
        let mut tx = store.write(&run.context, &run.fence).await?;
        let delivery = match checked {
            Ok(Ok(Preflight::Send(d)))
                if p.expires_ms > now_ms()
                    && call.check().is_ok()
                    && (d.token.is_none() || tx.push_address(&p).await?.is_some()) =>
            {
                d
            }
            result => {
                if matches!(result, Ok(Ok(Preflight::Transferred))) {
                    tx.remove_transferred(&p).await?;
                }
                let retry = matches!(result, Err(_) | Ok(Err(_))) || call.check().is_err();
                tx.end_preflight(&attempt, retry).await?;
                tx.commit().await?;
                continue;
            }
        };
        tx.sending_for(&attempt, Duration::from_secs(30)).await?;
        tx.commit().await?;
        let call = Call {
            deadline: Instant::now() + Duration::from_secs(12),
            cancel: run.stop.child_token(),
        };
        if call.check().is_err() || p.expires_ms <= now_ms() {
            // The provider has not been polled. Release the unsent attempt
            // as an ordinary transaction, outside receipt registration.
            let mut tx = store.write(&run.context, &run.fence).await?;
            tx.finish(&attempt, Outcome::RetryNotExecuted).await?;
            tx.commit().await?;
            continue;
        }
        let result = match timeout_at(call.deadline, push.provider.deliver(delivery, &call)).await {
            Ok(Ok(result)) => result,
            _ => ProviderResult::Unknown,
        };
        store
            .register_result(&run.context, &run.fence, &PushResult(&attempt, result))
            .await?;
    }
    Ok(Some(Instant::now()))
}
