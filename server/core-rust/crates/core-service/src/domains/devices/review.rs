//! Administrative requests are executed by the live workspace writer, using
//! its lease and the same D08 transaction as the owner's review.
use super::*;
use core_domain::domains::devices::review::{Channel, Endpoint, Reply, Request};
use tokio::net::{TcpListener, TcpStream};

pub(super) const JOB: jobs::Job = jobs::Job {
    name: "devices.review",
    owner: jobs::Owner::Workspace,
    schedule: jobs::Schedule::LongLived(Duration::from_secs(3600)),
    stop: jobs::Stop::Cancel,
    wake_topics: &[],
    run: |run| {
        Box::pin(async move {
            let Some(endpoint) = Endpoint::configured()? else {
                return Ok(None);
            };
            let listener = TcpListener::bind(endpoint.addr)
                .await
                .map_err(|_| CoreError::Busy)?;
            let channel = Channel {
                key: endpoint.key,
                wid: run.context.wid(),
                epoch: run.context.cut_epoch(),
            };
            loop {
                let (mut socket, _) = listener.accept().await.map_err(|_| CoreError::Busy)?;
                // One bounded connection at a time. No state lock or transaction
                // is held during either of the socket waits.
                let _ = timeout(Duration::from_secs(5), serve(&run, &channel, &mut socket)).await;
            }
        })
    },
};

pub(super) async fn serve(
    run: &jobs::Run,
    channel: &Channel,
    socket: &mut TcpStream,
) -> Result<()> {
    let (id, request) = channel.accept(socket).await?;
    let reply = match dispatch(run, request).await {
        Ok(reply) => reply,
        Err(CoreError::Conflict | CoreError::Invalid) => Reply::Conflict,
        Err(_) => Reply::Unavailable,
    };
    channel.reply(socket, id, reply).await
}

async fn dispatch(run: &jobs::Run, request: Request) -> Result<Reply> {
    let store = run.state.store()?;
    let gateway = run.state.service::<Gateway>()?;
    match request {
        Request::List { after } => {
            let mut read = store.read(&run.context).await?;
            let reviews = read
                .device_reviews_page(
                    &gateway.owner,
                    None,
                    after.as_ref().map(|(at, id)| (*at, id.as_str())),
                )
                .await?;
            Ok(Reply::Pending { reviews })
        }
        Request::Close {
            review,
            resolution,
            evidence_hash,
        } => {
            let mut tx = store.write(&run.context, &run.fence).await?;
            tx.lock_workflow().await?;
            tx.resolve_device_review_hash(
                &gateway.owner,
                &review,
                resolution,
                &evidence_hash,
                gateway.ports.runtime.as_ref(),
            )
            .await?;
            tx.commit().await?;
            gateway.forget_injection(run.context.wid(), &review.device, Some(&review.call));
            Ok(Reply::Closed)
        }
    }
}
