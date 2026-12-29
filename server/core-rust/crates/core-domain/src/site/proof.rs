//! Bind each private response to the signed request and unmodified body.
//! The legacy listener's protocol derives a separate response key per scope.
use crate::{
    CoreError, Result,
    domains::identity::{Key, now},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use core_wire::{
    health::{NODE_PATH, SignedReply, WORK_PATH},
    internal::{RouteEnvelope, Target},
};
use ring::hmac;
fn bound(key: &Key, e: &RouteEnvelope, body: &str) -> Result<(hmac::Key, Vec<u8>)> {
    let purpose = match e.target {
        Target::Legacy if e.route == format!("POST {NODE_PATH}") => "legacy-health-reply",
        Target::Workspace if e.route == format!("POST {WORK_PATH}") => "workspace-health-reply",
        _ => return Err(CoreError::Forbidden),
    };
    if e.session_id.is_some() || e.session_version.is_some() || e.deadline <= now() {
        return Err(CoreError::Forbidden);
    }
    let secret = zeroize::Zeroizing::new(key.routing_digest(purpose, &e.wid.to_string()));
    let key = hmac::Key::new(hmac::HMAC_SHA256, secret.as_bytes());
    let mut bytes = format!(
        "{}\n{}\n{}\n{}\n",
        e.cut_epoch, e.request_id, e.nonce, e.deadline
    )
    .into_bytes();
    bytes.extend_from_slice(body.as_bytes());
    Ok((key, bytes))
}
pub fn sign_workspace(
    key: &Key,
    env: &RouteEnvelope,
    reply: &core_wire::health::WorkReply,
) -> Result<SignedReply> {
    if env.target != Target::Workspace {
        return Err(CoreError::Forbidden);
    }
    let body = serde_json::to_string(reply).map_err(|_| CoreError::Internal)?;
    let (key, bytes) = bound(key, env, &body)?;
    let proof = URL_SAFE_NO_PAD.encode(hmac::sign(&key, &bytes));
    Ok(SignedReply { body, proof })
}
pub fn verify<T: serde::de::DeserializeOwned>(
    key: &Key,
    env: &RouteEnvelope,
    raw: &[u8],
) -> Result<T> {
    let r: SignedReply = serde_json::from_slice(raw).map_err(|_| CoreError::Unauthorized)?;
    let proof = URL_SAFE_NO_PAD
        .decode(r.proof)
        .map_err(|_| CoreError::Unauthorized)?;
    let (key, bytes) = bound(key, env, &r.body)?;
    hmac::verify(&key, &bytes, &proof).map_err(|_| CoreError::Unauthorized)?;
    serde_json::from_str(&r.body).map_err(|_| CoreError::Invalid)
}

use crate::domains::identity::{Proof, envelope, hex, sha};
use core_wire::{
    health::{FRESH_MS, Query},
    internal::{ROUTE_VERSION, RouteTarget},
};
use uuid::Uuid;
pub fn private_request(q: &Query, target: RouteTarget) -> Result<(RouteEnvelope, Vec<u8>)> {
    if (target.target == Target::Workspace) != q.workspace.is_some()
        || target.wid.is_nil()
        || q.request_id.is_nil()
        || q.cut_id.is_nil()
        || q.cut_epoch == 0
        || q.version != 1
        || !core_wire::health::digest(&q.release)
    {
        return Err(CoreError::Invalid);
    }
    let path = match target.target {
        Target::Legacy => NODE_PATH,
        Target::Workspace => WORK_PATH,
    };
    let data = serde_json::to_vec(q).map_err(|_| CoreError::Invalid)?;
    let mut env = envelope(
        target,
        q.cut_epoch,
        q.request_id,
        None,
        format!("POST {path}"),
        path,
    )?;
    let (salt, bound) = env.nonce.split_once('.').ok_or(CoreError::Internal)?;
    env.nonce = format!("{salt}~body~{}.{bound}", hex(&sha(&data)));
    env.deadline = now() + FRESH_MS;
    Ok((env, data))
}
pub struct WorkspaceCheck<'a> {
    pub boot: Uuid,
    pub wid: Uuid,
    pub cut_id: Uuid,
    pub epoch: u64,
    pub release: &'a str,
}
impl WorkspaceCheck<'_> {
    pub fn authenticate(
        &self,
        key: &Key,
        proof: &Proof,
        body: &[u8],
    ) -> Result<(RouteEnvelope, core_wire::health::children::Round)> {
        let e: RouteEnvelope =
            serde_json::from_slice(proof.signed().raw).map_err(|_| CoreError::Unauthorized)?;
        key.verify(
            proof.signed(),
            &e,
            RouteTarget {
                target: Target::Workspace,
                wid: self.wid,
            },
            self.epoch,
            WORK_PATH,
        )?;
        let q: Query = serde_json::from_slice(body).map_err(|_| CoreError::Invalid)?;
        let (signed, _) = e.nonce.split_once('.').ok_or(CoreError::Unauthorized)?;
        let (_, binding) = signed.split_once('~').ok_or(CoreError::Unauthorized)?;
        if e.version != ROUTE_VERSION
            || e.request_id.is_nil()
            || e.route != format!("POST {WORK_PATH}")
            || e.session_id.is_some()
            || e.session_version.is_some()
            || e.deadline > now() + FRESH_MS
            || binding != format!("body~{}", hex(&sha(body)))
            || q.request_id != e.request_id
            || q.version != 1
            || q.cut_id != self.cut_id
            || q.cut_epoch != self.epoch
            || q.release != self.release
        {
            return Err(CoreError::Unauthorized);
        }
        let round = q
            .workspace
            .filter(|r| r.boot == self.boot)
            .ok_or(CoreError::Unauthorized)?;
        Ok((e, round))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use core_wire::health::{Fence, WorkReply};
    #[test]
    fn private_health_receipt_requires_the_current_request_and_exact_body() {
        let wid = Uuid::new_v4();
        let key = Key::new(&[7; 32]).unwrap();
        let q = Query {
            workspace: Some(core_wire::health::children::Round {
                boot: Uuid::new_v4(),
                request_id: Uuid::new_v4(),
                sample_id: Some(Uuid::new_v4()),
            }),
            version: 1,
            request_id: Uuid::new_v4(),
            cut_id: Uuid::new_v4(),
            cut_epoch: 2,
            release: "a".repeat(64),
        };
        let w = WorkspaceCheck {
            boot: q.workspace.unwrap().boot,
            wid,
            cut_id: q.cut_id,
            epoch: q.cut_epoch,
            release: &q.release,
        };
        let target = RouteTarget {
            wid,
            target: Target::Workspace,
        };
        let (env, mut body) = private_request(&q, target).unwrap();
        let proof = key.sign(&env).unwrap();
        assert!(w.authenticate(&key, &proof, &body).unwrap().1 == q.workspace.unwrap());
        let changed = WorkspaceCheck {
            boot: Uuid::new_v4(),
            ..w
        };
        assert!(changed.authenticate(&key, &proof, &body).is_err());
        body.push(b' ');
        assert!(w.authenticate(&key, &proof, &body).is_err());
        let reply = WorkReply {
            round: q.workspace.unwrap(),
            workspace_children: Some(core_wire::health::children::Children {
                workspace_pid: 100,
                children: vec![core_wire::health::children::Child {
                    pid: 123,
                    kind: core_wire::health::children::Kind::Pdf,
                    argv: vec![
                        "/Users/Shared/nexbot-local/node/bin/node".into(),
                        "--max-old-space-size=256".into(),
                        "/Users/Shared/nexbot-local/current/server/core-rust/pi-runner/pdf.mjs"
                            .into(),
                    ],
                }],
            }),
            version: 1,
            cut_id: q.cut_id,
            cut_epoch: q.cut_epoch,
            release: q.release.clone(),
            request_id: q.request_id,
            observed_ms: now(),
            pid: 100,
            wid,
            core_id: "primary".into(),
            fence: Fence {
                owner_boot: Uuid::new_v4(),
                epoch: 4,
            },
        };
        let signed = serde_json::to_vec(&sign_workspace(&key, &env, &reply).unwrap()).unwrap();
        let r: WorkReply = verify(&key, &env, &signed).unwrap();
        assert_eq!(r.request_id, q.request_id);
        assert_eq!(r.workspace_children, reply.workspace_children);
        assert!(r.round == q.workspace.unwrap());
        let mut tampered: core_wire::health::SignedReply = serde_json::from_slice(&signed).unwrap();
        tampered.body = tampered.body.replace("123", "222");
        assert!(verify::<WorkReply>(&key, &env, &serde_json::to_vec(&tampered).unwrap()).is_err());
        let (fresh, _) = private_request(&q, target).unwrap();
        assert!(verify::<WorkReply>(&key, &fresh, &signed).is_err());
        let (node, _) = private_request(
            &Query {
                workspace: None,
                ..q
            },
            RouteTarget {
                wid,
                target: Target::Legacy,
            },
        )
        .unwrap();
        assert!(verify::<WorkReply>(&key, &node, &signed).is_err());
        assert!(sign_workspace(&key, &node, &reply).is_err());
    }
}
