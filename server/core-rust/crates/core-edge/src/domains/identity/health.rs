//! Read the same private destinations that G uses for business traffic.
//! A failed probe never falls back to a cached account, route or count.
use super::{Backend, Gateway};
use axum::{
    body::{Body, to_bytes},
    http::Request,
    response::IntoResponse,
};
use core_domain::{
    CoreError, Result,
    access::WriteFence,
    domains::identity::now,
    site::{Mode, proof},
};
use core_store::postgres::site::LegacyStatus;
use core_wire::{
    domains::identity::{ENVELOPE, SIGNATURE},
    health::*,
    internal::{RouteTarget, Target},
};
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

async fn private<T: serde::de::DeserializeOwned>(
    backend: &Backend,
    target: RouteTarget,
    q: &Inspect,
) -> Result<(T, Uuid)> {
    let mut query = Query::new(q, Uuid::new_v4());
    if target.target == Target::Workspace {
        query.workspace = Some(q.into());
    }
    let (env, body) = proof::private_request(&query, target)?;
    let (raw, signature) = backend.key.sign(&env)?.encode();
    let path = match target.target {
        Target::Legacy => NODE_PATH,
        Target::Workspace => WORK_PATH,
    };
    let request = Request::post(path)
        .header("host", "localhost")
        .header("content-type", "application/json")
        .header(ENVELOPE, raw)
        .header(SIGNATURE, signature)
        .body(Body::from(body))
        .map_err(|_| CoreError::Internal)?;
    let response = backend.send(request).await?;
    if response.status() != 200 {
        return Err(CoreError::Busy);
    }
    let bytes = to_bytes(response.into_body(), 4 * 1024 * 1024)
        .await
        .map_err(|_| CoreError::Busy)?;
    Ok((proof::verify(&backend.key, &env, &bytes)?, query.request_id))
}

fn served(q: &Inspect, cut: Uuid, epoch: u64, release: &str, at: i64) -> bool {
    cut == q.cut_id
        && epoch == q.cut_epoch
        && release == q.release
        && at >= q.root_observation.observed_ms
        && (0..=FRESH_MS).contains(&now().saturating_sub(at))
}

pub struct Facts {
    pub reply: Health,
    pub counts: BTreeMap<Uuid, u64>,
}

fn account_states(
    rows: &BTreeMap<Uuid, LegacyStatus>,
    node: &[NodeAccount],
    frozen: &BTreeMap<Uuid, String>,
) -> Result<Vec<Account>> {
    let mut dirs = BTreeSet::new();
    if rows.len() != node.len() {
        return Err(CoreError::Conflict);
    }
    let mut accounts = Vec::with_capacity(frozen.len());
    for ((wid, row), observed) in rows.iter().zip(node) {
        if *wid != observed.wid
            || !digest(&row.directory)
            || observed.directory != row.directory
            || !dirs.insert(&row.directory)
        {
            return Err(CoreError::Conflict);
        }
        let state = match (row.retired, row.held, observed.state) {
            (true, false, NodeState::Isolated) => State::Retired,
            (false, true, NodeState::Isolated) => State::HeldDenied,
            (false, false, NodeState::Healthy) => State::Healthy,
            _ => return Err(CoreError::Conflict),
        };
        if let Some(dir) = frozen.get(wid) {
            if dir != &row.directory {
                return Err(CoreError::Conflict);
            }
            accounts.push(Account {
                wid: *wid,
                directory: dir.clone(),
                state,
            });
        } else if !row.enrolled {
            return Err(CoreError::Conflict);
        }
    }
    if accounts.len() != frozen.len() {
        return Err(CoreError::Conflict);
    }
    Ok(accounts)
}
impl Gateway {
    async fn roster(&self) -> Result<BTreeMap<Uuid, LegacyStatus>> {
        let mut tx = self.read().await?;
        let rows = tx
            .site_accounts(self.network.primary, &self.core_id)
            .await?;
        for (wid, row) in &rows {
            if !self.network.is_legacy(*wid) && !row.enrolled {
                return Err(CoreError::Forbidden);
            }
            // Only a corroborated hold may be classified as isolated. A
            // poisoned or unavailable log cannot be evidence on its own.
            if !row.retired && !row.held {
                self.bindings.protection.check(&wid.to_string())?;
            }
        }
        Ok(rows)
    }
    async fn primary(
        &self,
        q: &Inspect,
        mode: Mode,
    ) -> Result<(u16, Option<Fence>, Option<children::Children>)> {
        let root = &q.root_observation;
        match (mode, self.network.primary_service(), root.workspace_pid) {
            (Mode::Gateway, Err(CoreError::MissingService), None) => {
                let status = crate::http::ApiError(CoreError::MissingService)
                    .into_response()
                    .status()
                    .as_u16();
                if status != 503 {
                    return Err(CoreError::Conflict);
                }
                Ok((status, None, None))
            }
            (Mode::Workspace, Ok(backend), Some(pid)) => {
                let (w, id): (WorkReply, _) = private(backend, self.network.main(), q).await?;
                if w.version != 1
                    || w.request_id != id
                    || w.pid != pid
                    || w.round != q.into()
                    || w.workspace_children
                        .as_ref()
                        .is_some_and(|proof| !proof.matches(pid, None))
                    || w.wid != self.network.primary
                    || w.core_id != self.core_id
                    || !served(q, w.cut_id, w.cut_epoch, &w.release, w.observed_ms)
                {
                    return Err(CoreError::Conflict);
                }
                Ok((200, Some(w.fence), w.workspace_children))
            }
            _ => Err(CoreError::Conflict),
        }
    }
    pub async fn measure_site(
        &self,
        q: &Inspect,
        mode: Mode,
        fence: &WriteFence,
        frozen: &BTreeMap<Uuid, String>,
    ) -> Result<Facts> {
        if !q.valid()
            || q.listener_pid != std::process::id()
            || q.edge != self.ctx.wid()
            || q.wid != self.network.primary
            || q.cut_id != fence.cut_id()
            || q.cut_epoch != fence.cut_epoch()
            || q.cut_epoch != self.network.epoch
            || self.network.legacy.len() != frozen.len()
            || !frozen.keys().all(|id| self.network.legacy.contains(id))
        {
            return Err(CoreError::Forbidden);
        }
        self.store.validate(&self.ctx, fence).await?;
        if !self.wecom_readiness.is_ready() {
            return Err(CoreError::Busy);
        }
        let before = self.roster().await?;
        let node = private::<NodeReply>(
            &self.network.node,
            RouteTarget {
                wid: self.ctx.wid(),
                target: Target::Legacy,
            },
            q,
        );
        let ((n, id), (status, work, workspace_children)) =
            tokio::try_join!(node, self.primary(q, mode))?;
        let root = &q.root_observation;
        if n.version != 1
            || n.pid != root.node_pid
            || n.request_id != id
            || !served(q, n.cut_id, n.cut_epoch, &n.release, n.observed_ms)
            || self.roster().await? != before
        {
            return Err(CoreError::Conflict);
        }
        let accounts = account_states(&before, &n.accounts, frozen)?;
        let counts = before
            .into_iter()
            .filter(|(id, _)| frozen.contains_key(id))
            .map(|(id, row)| (id, row.imported))
            .collect();
        self.store.validate(&self.ctx, fence).await?;
        let wrong_routes = self
            .read()
            .await?
            .wrong_site_routes(self.network.primary)
            .await?;
        self.wecom_readiness.check()?;
        let measurement = Measurement {
            listener_pid: std::process::id(),
            traffic: Traffic::Gateway,
            public_writer: Traffic::Gateway,
            primary_writer: if work.is_some() {
                Traffic::Gateway
            } else {
                Traffic::Hold
            },
            node: Process::Healthy,
            gateway: Process::Healthy,
            workspace: if work.is_some() {
                Process::Healthy
            } else {
                Process::Disabled
            },
            postgres: Process::Healthy,
            permit_live: true,
            node_tasks: n.tasks,
            node_outbox: n.outbox,
            node_unknown: n.unknown,
            wrong_routes,
            dual_writers: root.dual_writers,
        };
        let reply = Health {
            version: 1,
            request_id: q.request_id,
            sample_id: root.sample_id,
            cut_id: fence.cut_id(),
            cut_epoch: fence.cut_epoch(),
            boot: q.boot,
            release: q.release.clone(),
            edge: self.ctx.wid(),
            wid: self.network.primary,
            observed_ms: now(),
            measurement,
            edge_fence: Fence {
                owner_boot: fence.owner_boot(),
                epoch: fence.epoch(),
            },
            workspace_fence: work,
            workspace_children,
            primary_status: status,
            accounts,
        };
        if !reply.matches(q, frozen, now()) {
            return Err(CoreError::Conflict);
        }
        Ok(Facts { reply, counts })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn site_frozen_roster_is_exact_and_new_enrollment_does_not_replace_a_frozen_member() {
        let id = Uuid::from_u128(1);
        let new = Uuid::from_u128(2);
        let row = |c: &str, enrolled| LegacyStatus {
            directory: c.repeat(64),
            enrolled,
            held: false,
            retired: false,
            imported: 3,
        };
        let mut rows = BTreeMap::from([(id, row("a", false)), (new, row("b", true))]);
        let frozen = BTreeMap::from([(id, "a".repeat(64))]);
        let mut node = vec![
            NodeAccount {
                wid: id,
                directory: "a".repeat(64),
                state: NodeState::Healthy,
            },
            NodeAccount {
                wid: new,
                directory: "b".repeat(64),
                state: NodeState::Healthy,
            },
        ];
        let answer = account_states(&rows, &node, &frozen).unwrap();
        assert_eq!(answer.len(), 1);
        assert_eq!(answer[0].wid, id);
        assert!(account_states(&rows, &node[..1], &frozen).is_err());
        rows.get_mut(&new).unwrap().enrolled = false;
        assert!(account_states(&rows, &node, &frozen).is_err());
        rows.get_mut(&new).unwrap().enrolled = true;
        node[1].wid = id;
        assert!(account_states(&rows, &node, &frozen).is_err());
        node[1].wid = new;
        node[0].state = NodeState::Isolated;
        assert!(account_states(&rows, &node, &frozen).is_err());
        rows.get_mut(&id).unwrap().held = true;
        assert_eq!(
            account_states(&rows, &node, &frozen).unwrap()[0].state,
            State::HeldDenied
        );
        let retired = rows.get_mut(&id).unwrap();
        retired.held = false;
        retired.retired = true;
        assert_eq!(
            account_states(&rows, &node, &frozen).unwrap()[0].state,
            State::Retired
        );
        rows.remove(&id);
        assert!(account_states(&rows, &node[1..], &frozen).is_err());
    }
}
