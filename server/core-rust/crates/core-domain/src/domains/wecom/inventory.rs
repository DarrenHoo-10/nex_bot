//! Trusted handoff data. Never include credentials, binding codes or contacts.
use super::*;
use serde::de::{self, Deserialize, DeserializeSeed, Deserializer, MapAccess, SeqAccess, Visitor};
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
};

#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub struct Registration {
    pub bot: String,
    pub connector: String,
    pub created_at: i64,
    pub verified: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Inventory {
    pub cut_id: Uuid,
    pub cut_epoch: u64,
    /// An empty list is an explicit acknowledgement from a workspace.
    pub accounts: BTreeMap<Uuid, Vec<Registration>>,
}

fn parse_canonical_uuid(raw: &str) -> std::result::Result<Uuid, ()> {
    let id = Uuid::parse_str(raw).map_err(|_| ())?;
    if id.is_nil() || id.to_string() != raw {
        return Err(());
    }
    Ok(id)
}

struct StrictRegistration(Registration);
impl<'de> Deserialize<'de> for StrictRegistration {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        struct RegistrationVisitor;
        impl<'de> Visitor<'de> for RegistrationVisitor {
            type Value = StrictRegistration;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a WeCom registration object")
            }
            fn visit_map<A: MapAccess<'de>>(
                self,
                mut map: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                let mut bot = None;
                let mut connector = None;
                let mut created_at = None;
                let mut verified = None;
                while let Some(key) = map.next_key::<String>()? {
                    match key.as_str() {
                        "bot" => {
                            if bot.is_some() {
                                return Err(de::Error::duplicate_field("bot"));
                            }
                            bot = Some(map.next_value::<String>()?);
                        }
                        "connector" => {
                            if connector.is_some() {
                                return Err(de::Error::duplicate_field("connector"));
                            }
                            connector = Some(map.next_value::<String>()?);
                        }
                        "created_at" => {
                            if created_at.is_some() {
                                return Err(de::Error::duplicate_field("created_at"));
                            }
                            created_at = Some(map.next_value::<i64>()?);
                        }
                        "verified" => {
                            if verified.is_some() {
                                return Err(de::Error::duplicate_field("verified"));
                            }
                            verified = Some(map.next_value::<bool>()?);
                        }
                        other => {
                            return Err(de::Error::unknown_field(
                                other,
                                &["bot", "connector", "created_at", "verified"],
                            ));
                        }
                    }
                }
                Ok(StrictRegistration(Registration {
                    bot: bot.ok_or_else(|| de::Error::missing_field("bot"))?,
                    connector: connector.ok_or_else(|| de::Error::missing_field("connector"))?,
                    created_at: created_at.ok_or_else(|| de::Error::missing_field("created_at"))?,
                    verified: verified.ok_or_else(|| de::Error::missing_field("verified"))?,
                }))
            }
        }
        deserializer.deserialize_map(RegistrationVisitor)
    }
}

struct StrictRegistrations;
impl<'de> DeserializeSeed<'de> for StrictRegistrations {
    type Value = Vec<Registration>;
    fn deserialize<D: Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> std::result::Result<Self::Value, D::Error> {
        struct SeqVisitor;
        impl<'de> Visitor<'de> for SeqVisitor {
            type Value = Vec<Registration>;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a WeCom registration array")
            }
            fn visit_seq<A: SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                let mut out = Vec::new();
                while let Some(StrictRegistration(row)) =
                    seq.next_element::<StrictRegistration>()?
                {
                    out.push(row);
                }
                Ok(out)
            }
        }
        deserializer.deserialize_seq(SeqVisitor)
    }
}

struct StrictAccounts;
impl<'de> DeserializeSeed<'de> for StrictAccounts {
    type Value = BTreeMap<Uuid, Vec<Registration>>;
    fn deserialize<D: Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> std::result::Result<Self::Value, D::Error> {
        struct AccountsVisitor;
        impl<'de> Visitor<'de> for AccountsVisitor {
            type Value = BTreeMap<Uuid, Vec<Registration>>;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a map of workspace UUIDs to registration arrays")
            }
            fn visit_map<A: MapAccess<'de>>(
                self,
                mut map: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                let mut out = BTreeMap::new();
                while let Some(raw_key) = map.next_key::<String>()? {
                    let wid = parse_canonical_uuid(&raw_key)
                        .map_err(|()| de::Error::custom("invalid workspace UUID"))?;
                    let rows = map.next_value_seed(StrictRegistrations)?;
                    if out.insert(wid, rows).is_some() {
                        return Err(de::Error::custom("duplicate workspace key"));
                    }
                }
                Ok(out)
            }
        }
        deserializer.deserialize_map(AccountsVisitor)
    }
}

struct StrictInventory(Inventory);
impl<'de> Deserialize<'de> for StrictInventory {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        struct InventoryVisitor;
        impl<'de> Visitor<'de> for InventoryVisitor {
            type Value = StrictInventory;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a WeCom cutover inventory object")
            }
            fn visit_map<A: MapAccess<'de>>(
                self,
                mut map: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                let mut cut_id = None;
                let mut cut_epoch = None;
                let mut accounts = None;
                while let Some(key) = map.next_key::<String>()? {
                    match key.as_str() {
                        "cut_id" => {
                            if cut_id.is_some() {
                                return Err(de::Error::duplicate_field("cut_id"));
                            }
                            let raw = map.next_value::<String>()?;
                            let id = parse_canonical_uuid(&raw)
                                .map_err(|()| de::Error::custom("invalid cut_id"))?;
                            cut_id = Some(id);
                        }
                        "cut_epoch" => {
                            if cut_epoch.is_some() {
                                return Err(de::Error::duplicate_field("cut_epoch"));
                            }
                            let epoch = map.next_value::<u64>()?;
                            if epoch == 0 {
                                return Err(de::Error::custom("cut_epoch must be non-zero"));
                            }
                            cut_epoch = Some(epoch);
                        }
                        "accounts" => {
                            if accounts.is_some() {
                                return Err(de::Error::duplicate_field("accounts"));
                            }
                            accounts = Some(map.next_value_seed(StrictAccounts)?);
                        }
                        other => {
                            return Err(de::Error::unknown_field(
                                other,
                                &["cut_id", "cut_epoch", "accounts"],
                            ));
                        }
                    }
                }
                Ok(StrictInventory(Inventory {
                    cut_id: cut_id.ok_or_else(|| de::Error::missing_field("cut_id"))?,
                    cut_epoch: cut_epoch.ok_or_else(|| de::Error::missing_field("cut_epoch"))?,
                    accounts: accounts.ok_or_else(|| de::Error::missing_field("accounts"))?,
                }))
            }
        }
        deserializer.deserialize_map(InventoryVisitor)
    }
}

impl Inventory {
    /// Strict JSON parser for `{cut_id,cut_epoch,accounts:{wid:[{bot,connector,created_at,verified}]}}`.
    /// Rejects duplicate keys at every nesting level, unknown fields, missing fields,
    /// non-canonical UUIDs, non-array account entries, and trailing data.
    pub fn parse_strict(bytes: &[u8]) -> Result<Self> {
        let mut de = serde_json::Deserializer::from_slice(bytes);
        let StrictInventory(inventory) =
            StrictInventory::deserialize(&mut de).map_err(|_| CoreError::Invalid)?;
        de.end().map_err(|_| CoreError::Invalid)?;
        Ok(inventory)
    }

    /// Compare against the independently supplied directory, before filtering
    /// stale claims. The fingerprint must remain stable as those claims age.
    /// Rejects time-independent conflicts (intra-account duplicates and
    /// cross-account verified collisions).
    pub fn validate(&self, expected: &BTreeSet<Uuid>) -> Result<String> {
        if self.cut_id.is_nil() || self.cut_epoch == 0 {
            return Err(CoreError::Invalid);
        }
        if expected.is_empty()
            || expected.contains(&Uuid::nil())
            || self.accounts.keys().ne(expected.iter())
        {
            return Err(CoreError::Forbidden);
        }
        let mut input = Vec::new();
        let mut verified_bots = BTreeSet::new();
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
                if row.verified && !verified_bots.insert(row.bot.as_str()) {
                    return Err(invalid(DUPLICATE));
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

    /// Validate structural integrity and enforce cross-account BotID uniqueness
    /// under the 15-minute (`WINDOW`) provisional claim semantics at time `at`.
    /// Rejects unverified registrations whose `created_at` is in the future
    /// (`> at`) without rewriting or recalculating timestamps.
    /// Expired provisional rows (`!verified && created_at + WINDOW <= at`) do
    /// not block takeover by a verified or live provisional registration.
    pub fn validate_live(&self, expected: &BTreeSet<Uuid>, at: i64) -> Result<String> {
        let digest = self.validate(expected)?;
        let mut live_bots = BTreeSet::new();
        for rows in self.accounts.values() {
            for row in rows {
                if !row.verified && row.created_at > at {
                    return Err(CoreError::Invalid);
                }
                let live = row.verified || row.created_at.saturating_add(WINDOW) > at;
                if live && !live_bots.insert(row.bot.as_str()) {
                    return Err(invalid(DUPLICATE));
                }
            }
        }
        Ok(digest)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_strict_rejects_duplicate_keys_extra_fields_and_bad_shapes() {
        let cut = Uuid::new_v4();
        let a = Uuid::new_v4();
        let b = Uuid::new_v4();
        let good = format!(
            r#"{{"cut_id":"{cut}","cut_epoch":1,"accounts":{{"{a}":[{{"bot":"w1","connector":"c1","created_at":100,"verified":true}}],"{b}":[]}}}}"#
        );
        let parsed = Inventory::parse_strict(good.as_bytes()).unwrap();
        assert_eq!(parsed.cut_id, cut);
        assert_eq!(parsed.cut_epoch, 1);
        assert_eq!(parsed.accounts[&a].len(), 1);
        assert!(parsed.accounts[&b].is_empty());

        let bad_cases = [
            // Duplicate top-level key
            format!(r#"{{"cut_id":"{cut}","cut_id":"{cut}","cut_epoch":1,"accounts":{{}}}}"#),
            // Duplicate accounts key
            format!(r#"{{"cut_id":"{cut}","cut_epoch":1,"accounts":{{"{a}":[],"{a}":[]}}}}"#),
            // Duplicate registration key (including unicode escape)
            format!(
                r#"{{"cut_id":"{cut}","cut_epoch":1,"accounts":{{"{a}":[{{"bot":"w1","\u0062ot":"w2","connector":"c1","created_at":1,"verified":false}}]}}}}"#
            ),
            // Extra top-level field
            format!(r#"{{"cut_id":"{cut}","cut_epoch":1,"accounts":{{"{a}":[]}},"extra":1}}"#),
            // Extra registration field
            format!(
                r#"{{"cut_id":"{cut}","cut_epoch":1,"accounts":{{"{a}":[{{"bot":"w1","connector":"c1","created_at":1,"verified":true,"secret":"x"}}]}}}}"#
            ),
            // Null instead of empty array
            format!(r#"{{"cut_id":"{cut}","cut_epoch":1,"accounts":{{"{a}":null}}}}"#),
            // Non-canonical uppercase UUID key
            format!(
                r#"{{"cut_id":"{cut}","cut_epoch":1,"accounts":{{"{}":[]}}}}"#,
                a.to_string().to_uppercase()
            ),
            // Nil cut_id or zero epoch
            format!(
                r#"{{"cut_id":"{}","cut_epoch":1,"accounts":{{"{a}":[]}}}}"#,
                Uuid::nil()
            ),
            format!(r#"{{"cut_id":"{cut}","cut_epoch":0,"accounts":{{"{a}":[]}}}}"#),
            // Trailing JSON garbage
            format!(r#"{{"cut_id":"{cut}","cut_epoch":1,"accounts":{{"{a}":[]}}}} {{}}"#),
        ];
        for case in bad_cases {
            assert_eq!(
                Inventory::parse_strict(case.as_bytes()),
                Err(CoreError::Invalid),
                "should reject: {case}"
            );
        }
    }

    #[test]
    fn cross_account_uniqueness_enforces_fifteen_minute_provisional_window() {
        let cut = Uuid::new_v4();
        let a = Uuid::new_v4();
        let b = Uuid::new_v4();
        let expected: BTreeSet<Uuid> = [a, b].into();
        let now_ms = 2_000_000_i64;
        let reg = |bot: &str, connector: &str, created_at: i64, verified: bool| Registration {
            bot: bot.into(),
            connector: connector.into(),
            created_at,
            verified,
        };
        let inv = |ra: Vec<Registration>, rb: Vec<Registration>| Inventory {
            cut_id: cut,
            cut_epoch: 1,
            accounts: BTreeMap::from([(a, ra), (b, rb)]),
        };

        // Two verified across accounts: rejected by both validate and validate_live.
        let both_verified = inv(
            vec![reg("w1", "c1", 1, true)],
            vec![reg("w1", "c2", 2, true)],
        );
        assert_eq!(both_verified.validate(&expected), Err(invalid(DUPLICATE)));
        assert_eq!(
            both_verified.validate_live(&expected, now_ms),
            Err(invalid(DUPLICATE))
        );

        // Verified + unexpired provisional across accounts: rejected by validate_live.
        let verified_and_live = inv(
            vec![reg("w1", "c1", 1, true)],
            vec![reg("w1", "c2", now_ms - WINDOW + 1, false)],
        );
        assert_eq!(
            verified_and_live.validate_live(&expected, now_ms),
            Err(invalid(DUPLICATE))
        );

        // Two unexpired provisionals across accounts: rejected by validate_live.
        let two_live = inv(
            vec![reg("w1", "c1", now_ms - 10_000, false)],
            vec![reg("w1", "c2", now_ms - 20_000, false)],
        );
        assert_eq!(
            two_live.validate_live(&expected, now_ms),
            Err(invalid(DUPLICATE))
        );

        // Verified + expired provisional across accounts: allowed, fingerprint stable.
        let verified_and_expired = inv(
            vec![reg("w1", "c1", 1, true)],
            vec![reg("w1", "c2", now_ms - WINDOW, false)],
        );
        let d1 = verified_and_expired
            .validate_live(&expected, now_ms)
            .unwrap();
        let d2 = verified_and_expired
            .validate_live(&expected, now_ms + WINDOW)
            .unwrap();
        assert_eq!(d1, d2);

        // Expired provisional + live provisional across accounts: allowed.
        let expired_and_live = inv(
            vec![reg("w1", "c1", now_ms - WINDOW, false)],
            vec![reg("w1", "c2", now_ms - 1_000, false)],
        );
        assert!(expired_and_live.validate_live(&expected, now_ms).is_ok());

        // Future unverified created_at (> at) is rejected without rewriting.
        let future_unverified = inv(vec![reg("w1", "c1", now_ms + 1, false)], vec![]);
        assert_eq!(
            future_unverified.validate_live(&expected, now_ms),
            Err(CoreError::Invalid)
        );
        // Unverified created_at == at is allowed (exact boundary).
        let at_boundary = inv(vec![reg("w1", "c1", now_ms, false)], vec![]);
        assert!(at_boundary.validate_live(&expected, now_ms).is_ok());
        // Verified entries keep original rules (not rejected by unverified window).
        let verified_future = inv(vec![reg("w1", "c1", now_ms + 10_000, true)], vec![]);
        assert!(verified_future.validate_live(&expected, now_ms).is_ok());

        // Missing or empty expected set rejected.
        assert_eq!(
            expired_and_live.validate(&BTreeSet::new()),
            Err(CoreError::Forbidden)
        );
        assert_eq!(
            expired_and_live.validate(&BTreeSet::from([a])),
            Err(CoreError::Forbidden)
        );
    }
}
