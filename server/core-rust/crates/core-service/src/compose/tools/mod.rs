//! The registry is built and checked before taking the workspace lease.
//! A local handler receives the caller's locked transaction. An external
//! handler receives only the approved operation after the outbox commit.
use super::*;
use ToolGate::{Direct, Missing};
use ToolScope::{Private, Task};
use core_domain::domains::{
    conversations::Pending,
    runtime::{Dispatch, Operation, Outbound, catalog},
};
use core_store::{
    domains::runtime::bridge::{
        ToolBindings, ToolContext, ToolGate, ToolRule, ToolScope, Workspace,
    },
    postgres::PgWrite,
};
use core_wire::runner::v1::{ToolOutcome, ToolResult};
use serde_json::{Value, json};

type Local = for<'a> fn(&'a Workspace, &'a mut PgWrite, ToolContext<'a>) -> Pending<'a, Value>;
type Remote = for<'a> fn(&'a Operation, &'a Call) -> Pending<'a, Dispatch>;
#[derive(Clone, Copy)]
pub enum Handler {
    Catalog,
    Local(Local),
    Remote(Remote),
    Prepared(for<'a> fn(&'a Workspace, &'a mut PgWrite, &'a Operation) -> Pending<'a, Outbound>),
    Unavailable(&'static str),
}
#[derive(Clone, Copy)]
struct Entry {
    name: &'static str,
    scope: ToolScope,
    gate: ToolGate,
    handler: Handler,
}
const fn local(name: &'static str, scope: ToolScope, gate: ToolGate, f: Local) -> Entry {
    Entry {
        name,
        scope,
        gate,
        handler: Handler::Local(f),
    }
}
const fn pending(name: &'static str, owner: &'static str) -> Entry {
    Entry {
        name,
        scope: Task,
        gate: Missing(owner),
        handler: Handler::Unavailable(owner),
    }
}
macro_rules! domains {
    ($($domain:ident),*)=>{
        $(mod $domain;)*
        const TABLES:&[&[Entry]]=&[$($domain::ENTRIES,)*];
    }
}
domains!(
    tool, ask, plan, todo, job, routine, group, agent, user, skill, html, sticker, web, memory,
    cli, device, connector, secret, image, attachment
);
pub(super) struct Registry(HashMap<&'static str, Entry>);
impl Registry {
    pub(super) fn new() -> Result<Self> {
        let mut entries = HashMap::new();
        for &e in TABLES.iter().flat_map(|t| t.iter()) {
            if let Handler::Unavailable(owner) = e.handler
                && (owner.trim().is_empty() || e.gate != Missing(owner))
            {
                return Err(CoreError::Invalid);
            }
            if entries.insert(e.name, e).is_some() {
                eprintln!("D08 duplicate tool {}", e.name);
                return Err(CoreError::Conflict);
            }
        }
        for name in catalog::actions()? {
            if core_domain::domains::runtime::source::sources(name).is_none() {
                eprintln!("D08 missing source policy for {name}");
                return Err(CoreError::MissingService);
            }
            if !entries.contains_key(name) {
                eprintln!("D08 unregistered tool {name}");
                return Err(CoreError::MissingService);
            }
        }
        if entries.len() != catalog::actions()?.count() {
            return Err(CoreError::Invalid);
        }
        Ok(Self(entries))
    }
}
impl ToolBindings for Registry {
    fn rule(&self, name: &str) -> Option<ToolRule> {
        self.0.get(name).map(|e| ToolRule {
            scope: e.scope,
            gate: e.gate,
        })
    }
    fn local<'a>(
        &'a self,
        w: &'a Workspace,
        tx: &'a mut PgWrite,
        c: ToolContext<'a>,
    ) -> Pending<'a, Option<ToolResult>> {
        Box::pin(async move {
            let op = c.operation;
            let entry = self.0.get(op.action.as_str()).ok_or(CoreError::Forbidden)?;
            let result = match entry.handler {
                Handler::Local(run) => run(w, tx, c).await?,
                Handler::Unavailable(owner) => return Err(missing(owner)),
                Handler::Catalog => return Err(CoreError::Conflict),
                Handler::Remote(_) | Handler::Prepared(_) => return Ok(None),
            };
            Ok(Some(ToolResult {
                call_id: op.call_id.clone(),
                outcome: ToolOutcome::Succeeded,
                result,
                media: vec![],
            }))
        })
    }
    fn outbound<'a>(
        &'a self,
        w: &'a Workspace,
        tx: &'a mut PgWrite,
        op: &'a Operation,
    ) -> Pending<'a, Option<Outbound>> {
        Box::pin(async move {
            match self.0.get(op.action.as_str()).map(|e| e.handler) {
                Some(Handler::Prepared(prepare)) => prepare(w, tx, op).await.map(Some),
                _ => Ok(None),
            }
        })
    }
    fn dispatch<'a>(&'a self, op: &'a Operation, call: &'a Call) -> Pending<'a, Dispatch> {
        Box::pin(async move {
            call.check()?;
            match self.0.get(op.action.as_str()).map(|e| e.handler) {
                Some(Handler::Remote(run)) => run(op, call).await,
                _ => Err(CoreError::Forbidden),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn every_catalog_action_has_one_handler_or_a_named_owner() {
        let reg = Registry::new().unwrap();
        let mut backlog = std::collections::BTreeMap::new();
        for name in catalog::actions().unwrap() {
            let rule = reg.rule(name).unwrap();
            if let Missing(owner) = rule.gate {
                assert!(!owner.trim().is_empty());
                assert!(matches!(reg.0[name].handler,Handler::Unavailable(who) if who==owner));
                backlog.entry(owner).or_insert_with(Vec::new).push(name);
            }
        }
        for (owner, names) in backlog {
            eprintln!("UNIMPLEMENTED {owner} {}", names.join(","))
        }
        assert_eq!(reg.0.len(), catalog::actions().unwrap().count());
        assert!(reg.rule("arbitrary").is_none());
    }
}
