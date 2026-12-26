//! A job principal and minimal D07 callbacks. Input, task, topic and message
//! writes all run through the production conversation store.
use super::*;
use crate::postgres::PgRead;
use core_domain::{
    access::{Grant, GrantVerifier, Principal, SignedEnvelope, Verification, WorkspaceContext},
    domains::conversations::{BotModel, Change, Hooks, Pending},
    ports::{Authorize, Call},
};
use core_wire::{
    domains::conversations::Selection,
    internal::{ROUTE_VERSION, RouteEnvelope, RouteTarget, Target},
    public::RouteId,
};

pub(super) struct Chat;

impl GrantVerifier for Chat {
    async fn verify(&self, v: Verification<'_>, _: &Call) -> Result<Grant> {
        let wid = v.envelope.wid;
        Ok(v.grant(
            RouteTarget {
                wid,
                target: Target::Workspace,
            },
            Principal::Job("wecom.channels".into()),
            Default::default(),
            1,
            None,
        ))
    }
}

pub(super) async fn context(wid: Uuid) -> WorkspaceContext {
    let raw = serde_json::to_vec(&RouteEnvelope {
        version: ROUTE_VERSION,
        wid,
        target: Target::Workspace,
        route: "JOB /wecom.channels".into(),
        session_id: None,
        session_version: None,
        cut_epoch: 1,
        request_id: Uuid::new_v4(),
        deadline: i64::MAX,
        nonce: "fixture".into(),
    })
    .unwrap();
    Chat.check(
        SignedEnvelope {
            raw: &raw,
            signature: b"fixture",
        },
        "JOB",
        RouteId("/wecom.channels"),
        &call(),
    )
    .await
    .unwrap()
}

impl Hooks<PgRead, PgWrite> for Chat {
    fn selection<'a>(&'a self, _: &'a mut PgWrite, _: &'a str) -> Pending<'a, Value> {
        Box::pin(async { Ok(json!({"model":"loopback","botDefault":true})) })
    }
    fn model<'a>(&'a self, _: &'a mut PgRead, _: &'a str) -> Pending<'a, Option<BotModel>> {
        unreachable!("unexpected D07 callback")
    }
    fn sync<'a>(&'a self, _: &'a mut PgRead) -> Pending<'a, Value> {
        unreachable!("unexpected D07 callback")
    }
    fn references<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a str,
        _: &'a [String],
    ) -> Pending<'a, String> {
        unreachable!("unexpected D07 callback")
    }
    fn change<'a>(&'a self, _: &'a mut PgWrite, _: Change<'a>) -> Pending<'a, ()> {
        unreachable!("unexpected D07 callback")
    }
    fn destinations<'a>(&'a self, _: &'a mut PgRead) -> Pending<'a, Vec<Value>> {
        unreachable!("unexpected D07 callback")
    }
    fn episode<'a>(
        &'a self,
        _: &'a mut PgRead,
        _: &'a str,
        _: &'a str,
    ) -> Pending<'a, Option<Value>> {
        unreachable!("unexpected D07 callback")
    }
    fn mark_topic<'a>(&'a self, _: &'a mut PgWrite, _: &'a str) -> Pending<'a, bool> {
        unreachable!("unexpected D07 callback")
    }
    fn remove_topic<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a str,
        _: &'a str,
    ) -> Pending<'a, Value> {
        unreachable!("unexpected D07 callback")
    }
    fn remove_image<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a str,
        _: &'a str,
        _: &'a str,
    ) -> Pending<'a, Value> {
        unreachable!("unexpected D07 callback")
    }
    fn group_execution<'a>(&'a self, _: &'a mut PgRead, _: &'a str) -> Pending<'a, bool> {
        unreachable!("unexpected D07 callback")
    }
    fn external<'a>(&'a self, _: &'a mut PgWrite, _: &'a str) -> Pending<'a, bool> {
        Box::pin(async { Ok(false) })
    }
    fn external_input<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a str,
        _: &'a str,
        _: &'a str,
    ) -> Pending<'a, core_wire::domains::conversations::Sent> {
        unreachable!("unexpected D07 callback")
    }
    fn groups<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a str,
        _: &'a Selection,
    ) -> Pending<'a, Value> {
        unreachable!("unexpected D07 callback")
    }
    fn export_group<'a>(&'a self, _: &'a mut PgRead, _: &'a Selection) -> Pending<'a, Value> {
        Box::pin(async { Err(core_domain::CoreError::MissingService) })
    }
    fn copy_files<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a str,
        _: &'a mut [(String, String)],
    ) -> Pending<'a, ()> {
        Box::pin(async { Err(core_domain::CoreError::MissingService) })
    }
}
