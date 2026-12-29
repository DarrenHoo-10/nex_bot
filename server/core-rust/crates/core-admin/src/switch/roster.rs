use super::*;
use std::collections::BTreeMap;

pub type Accounts = BTreeMap<Uuid, String>;

impl State {
    fn accounts_digest(&self) -> Result<String> {
        let bytes = serde_json::to_vec(&(self.cut_id, self.cut_epoch, &self.accounts))
            .map_err(|_| Failure::Journal)?;
        Ok(digest(&bytes))
    }

    pub(crate) fn set_prepared(&mut self, accounts: Accounts) -> Result<()> {
        if self.accounts_sha256.is_some() || self.prepared_accounts.is_some() {
            return Err(Failure::Stale);
        }
        self.accounts = accounts;
        self.accounts_sha256 = Some(self.accounts_digest()?);
        self.check_roster()
    }

    pub(crate) fn set_stopped(&mut self, dir: &Path, accounts: Accounts) -> Result<()> {
        self.check_roster()?;
        if self.accounts_sha256.is_none() || self.prepared_accounts.is_some() {
            return Err(Failure::Stale);
        }
        self.prepared_accounts = Some(std::mem::replace(&mut self.accounts, accounts));
        self.accounts_sha256 = Some(self.accounts_digest()?);
        self.check_roster()?;
        // Snapshot may be interrupted after publication but before journal commit.
        // Once published, even a retry of that step must see the very same set.
        let pin = dir.join("stopped-accounts.json");
        let record = serde_json::json!({"cut_id":self.cut_id,"cut_epoch":self.cut_epoch,
            "accounts":self.accounts,"sha256":self.accounts_sha256,"changes":self.account_summary()});
        if pin.try_exists().map_err(|_| Failure::Disk)? {
            let previous: serde_json::Value = files::json(&pin)?;
            if previous != record {
                return Err(Failure::Stale);
            }
            Ok(())
        } else {
            files::save(&pin, &record)
        }
    }

    pub(crate) fn check_roster(&self) -> Result<()> {
        if self.accounts_sha256.is_none() {
            return if self.database_oid.is_none()
                && self.accounts.is_empty()
                && self.prepared_accounts.is_none()
                && self.returned_accounts.is_none()
            {
                Ok(())
            } else {
                Err(Failure::Stale)
            };
        }
        if self.accounts_sha256.as_ref() != Some(&self.accounts_digest()?) {
            return Err(Failure::Stale);
        }
        for map in [&self.accounts, self.preflight_accounts()] {
            if map.iter().any(|(id, key)| {
                !valid_hash(key) || id.is_nil() || *id == self.wid || *id == self.edge
            }) || map.values().collect::<BTreeSet<_>>().len() != map.len()
            {
                return Err(Failure::Isolation);
            }
        }
        if self.returned_accounts.as_ref().is_some_and(|set| {
            self.rollback_id.is_none()
                || set
                    .iter()
                    .any(|(id, key)| self.accounts.get(id) != Some(key))
        }) {
            return Err(Failure::Isolation);
        }
        Ok(())
    }

    pub(crate) fn preflight_accounts(&self) -> &Accounts {
        self.prepared_accounts.as_ref().unwrap_or(&self.accounts)
    }
    pub(crate) fn expected_accounts(&self) -> &Accounts {
        self.returned_accounts.as_ref().unwrap_or(&self.accounts)
    }
    pub(crate) fn added(&self) -> Accounts {
        self.accounts
            .iter()
            .filter(|(id, _)| !self.preflight_accounts().contains_key(id))
            .map(|(id, key)| (*id, key.clone()))
            .collect()
    }
    pub(crate) fn account_summary(&self) -> serde_json::Value {
        let before = self.preflight_accounts();
        let removed: Vec<_> = before
            .keys()
            .filter(|id| !self.accounts.contains_key(id))
            .collect();
        serde_json::json!({"prepared":before.len(),"stopped":self.prepared_accounts.as_ref().map(|_|self.accounts.len()),
            "sha256":self.accounts_sha256,"skipped_unconnected":self.skipped_accounts,"added":self.added().keys().collect::<Vec<_>>(),"removed":removed,
            "expected":self.expected_accounts().len(),"additions_backup":self.additions_hash})
    }
}
