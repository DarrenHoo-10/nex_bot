//! Memory model metering. Reuse the existing, idempotently settled usage receipt.
//! Provider usage already includes cache reads/writes in the input count.
use super::*;

impl PgRead {
    /// Aggregate under the workspace's own read grant. No text, account or credential joins.
    pub async fn platform_memory_usage(&mut self, start: i64, end: i64) -> Result<Vec<Value>> {
        if !matches!(self.context().principal(), Principal::Job(_)) {
            return Err(CoreError::Forbidden);
        }
        if start >= end || end.saturating_sub(start) > 30 * 86_400_000 {
            return Err(CoreError::Invalid);
        }
        Ok(vals!(self,
            "WITH samples AS (
                SELECT model,platform_profile,platform_version,status,input_tokens,output_tokens,cache_read,cache_write,
                    status IN ('succeeded','invalid') AND input_tokens IS NOT NULL AND output_tokens IS NOT NULL
                        AND input_tokens>=0 AND output_tokens>=0
                        AND coalesce(cache_read,0)>=0 AND coalesce(cache_write,0)>=0
                        AND coalesce(cache_read,0)<=input_tokens-coalesce(cache_write,0) AS measured
                FROM app.assistant_usage WHERE wid=app.current_wid() AND provider_source='platform'
                   AND call_source='memory' AND platform_profile IS NOT NULL AND created_at>=$1 AND created_at<$2
            )
            SELECT jsonb_build_object(
                'workspaceId',app.current_wid(),'model',model,'profileId',platform_profile,
                'profileVersion',platform_version,'calls',count(*),
                'inputTokens',coalesce(sum(input_tokens) FILTER(WHERE measured),0),
                'outputTokens',coalesce(sum(output_tokens) FILTER(WHERE measured),0),
                'cacheReadTokens',coalesce(sum(cache_read) FILTER(WHERE measured),0),
                'cacheWriteTokens',coalesce(sum(cache_write) FILTER(WHERE measured),0),
                'unknownCalls',count(*) FILTER(WHERE status IN ('unknown','closed_unknown') OR
                        (status IN ('succeeded','invalid') AND NOT measured)),
                'failedCalls',count(*) FILTER(WHERE status IN ('failed','invalid','aborted','interrupted','cancelled')),
                'pendingCalls',count(*) FILTER(WHERE status='running'))
            FROM samples GROUP BY model,platform_profile,platform_version ORDER BY platform_version,platform_profile,model",start,end))
    }
}

#[cfg(all(test, feature = "test-support"))]
#[tokio::test]
async fn one_metered_attempt_per_id_and_no_estimates() {
    use crate::{
        Store, WriteTx,
        domains::models::{Receipt, Reservation},
        postgres::fixture::{call, isolated},
        test_support::workspace,
    };
    use core_domain::{
        access::{Grant, GrantVerifier, SignedEnvelope, Verification},
        ports::{Authorize, Call},
    };
    use core_wire::{
        internal::{ROUTE_VERSION, RouteEnvelope, RouteTarget, Target},
        public::RouteId,
    };
    struct JobAuth(Uuid);
    impl GrantVerifier for JobAuth {
        async fn verify(&self, req: Verification<'_>, _: &Call) -> Result<Grant> {
            Ok(req.grant(
                RouteTarget {
                    wid: self.0,
                    target: Target::Workspace,
                },
                Principal::Job("workspace".into()),
                Default::default(),
                1,
                None,
            ))
        }
    }
    isolated(|db| async move {
        let store = db.store().await;
        let raw = serde_json::to_vec(&RouteEnvelope {
            version: ROUTE_VERSION,
            wid: db.wid,
            target: Target::Workspace,
            route: "POST /fixture".into(),
            session_id: None,
            session_version: None,
            cut_epoch: 1,
            request_id: Uuid::new_v4(),
            deadline: i64::MAX,
            nonce: "test".into(),
        })
        .unwrap();
        let ctx = JobAuth(db.wid)
            .check(
                SignedEnvelope {
                    raw: &raw,
                    signature: b"fixture",
                },
                "POST",
                RouteId("/fixture"),
                &call(),
            )
            .await
            .unwrap();
        let fence = ctx.claim(&store, &call()).await.unwrap();

        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let start = now() - 1000;
        for (id, source, status) in [
            ("ok", Some(("primary", 1)), "succeeded"),
            ("custom", None, "succeeded"),
            ("uncertain", Some(("primary", 1)), "unknown"),
            ("invalid", Some(("primary", 2)), "invalid"),
            ("missing", Some(("primary", 2)), "succeeded"),
            ("pending", Some(("primary", 2)), "running"),
            ("reconciled", Some(("primary", 2)), "unknown"),
        ] {
            for first in [true, false] {
                assert_eq!(
                    tx.reserve_memory_usage(
                        Reservation {
                            request: id,
                            bot: "fixture",
                            task: None,
                            conversation: None,
                            purpose: "episode",
                            model: "model",
                            tokens: 10000
                        },
                        source
                    )
                    .await
                    .unwrap(),
                    first
                );
            }
            if status == "running" {
                continue;
            }
            let known = status != "unknown" && id != "missing";
            tx.finish_usage(
                id,
                Receipt {
                    status,
                    input: known.then_some(100),
                    output: known.then_some(10),
                    read: known.then_some(30),
                    write: known.then_some(20),
                },
                None,
            )
            .await
            .unwrap();
        }
        for first in [true, false] {
            assert_eq!(
                tx.finish_usage(
                    "reconciled",
                    Receipt {
                        status: "succeeded",
                        input: Some(5),
                        output: Some(7),
                        read: None,
                        write: None
                    },
                    None
                )
                .await
                .unwrap(),
                first
            );
        }
        tx.commit().await.unwrap();
        let mut tx = store.read(&ctx).await.unwrap();
        let end = now() + 1000;
        let rows = tx.platform_memory_usage(start, end).await.unwrap();
        assert_eq!(json!(rows),json!([
          {"workspaceId":db.wid,"model":"model","profileId":"primary","profileVersion":1,
           "calls":2,"inputTokens":100,"outputTokens":10,"cacheReadTokens":30,"cacheWriteTokens":20,
           "unknownCalls":1,"failedCalls":0,"pendingCalls":0},
          {"workspaceId":db.wid,"model":"model","profileId":"primary","profileVersion":2,
           "calls":4,"inputTokens":105,"outputTokens":17,"cacheReadTokens":30,"cacheWriteTokens":20,
           "unknownCalls":1,"failedCalls":1,"pendingCalls":1}
        ]));
        assert!(
            tx.platform_memory_usage(end, end + 100)
                .await
                .unwrap()
                .is_empty()
        );
        drop(tx);
        let user = workspace(db.wid, 1).0;
        assert!(
            store
                .read(&user)
                .await
                .unwrap()
                .platform_memory_usage(start, end)
                .await
                .is_err()
        );
    })
    .await;
}
