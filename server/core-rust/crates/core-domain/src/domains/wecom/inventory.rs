//! Trusted handoff data. Never include credentials, binding codes or contacts.
use super::*;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Eq, PartialEq, Ord, PartialOrd)]
pub struct Registration {
    pub bot: String,
    pub connector: String,
    pub created_at: i64,
    pub verified: bool,
}

pub struct Inventory {
    pub cut_id: Uuid,
    pub cut_epoch: u64,
    /// An empty list is an explicit acknowledgement from a workspace.
    pub accounts: BTreeMap<Uuid, Vec<Registration>>,
}

impl Inventory {
    /// Compare against the independently supplied directory, before filtering
    /// stale claims. The fingerprint must remain stable as those claims age.
    pub fn validate(&self, expected: &BTreeSet<Uuid>) -> Result<String> {
        if expected.is_empty()
            || expected.contains(&Uuid::nil())
            || self.accounts.keys().ne(expected.iter())
        {
            return Err(CoreError::Forbidden);
        }
        let mut input = Vec::new();
        for (wid, rows) in &self.accounts {
            let mut connectors = BTreeSet::new();
            let mut bots = BTreeSet::new();
            let mut sorted = rows.iter().collect::<Vec<_>>();
            sorted.sort_unstable();
            input.push(json!([wid]));
            for row in sorted {
                if text(&json!(row.bot), 128)? != row.bot
                    || text(&json!(row.connector), 100)? != row.connector
                    || row.created_at < 0
                    || row.created_at > 9_007_199_254_740_991
                    || !connectors.insert(&row.connector)
                    || !bots.insert(&row.bot)
                {
                    return Err(CoreError::Invalid);
                }
                input.push(json!([
                    row.bot,
                    row.connector,
                    row.created_at,
                    row.verified
                ]));
            }
        }
        Ok(hash(&Value::Array(input).to_string()))
    }
}
