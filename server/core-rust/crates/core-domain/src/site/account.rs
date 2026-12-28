use super::config::ISSUER;
use crate::{
    CoreError, Result,
    domains::identity::{hex, sha},
};
use std::ffi::OsStr;
use uuid::Uuid;

const CANARY_SLOT_ENV: &str = "CORE_CANARY_SLOT";

/// Exact 4-digit decimal signup slot in `"0001"..="0999"`.
pub fn valid_signup_slot(slot: &str) -> bool {
    let bytes = slot.as_bytes();
    bytes.len() == 4
        && bytes[0] == b'0'
        && bytes[1..].iter().all(u8::is_ascii_digit)
        && slot != "0000"
}

fn signup_slot_from(raw: Option<&OsStr>, canary: bool) -> Result<Option<String>> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    if !canary {
        return Err(CoreError::Forbidden);
    }
    let slot = raw.to_str().ok_or(CoreError::Invalid)?;
    if !valid_signup_slot(slot) {
        return Err(CoreError::Invalid);
    }
    Ok(Some(slot.to_owned()))
}

pub fn signup_slot() -> Result<Option<String>> {
    let raw = std::env::var_os(CANARY_SLOT_ENV);
    signup_slot_from(raw.as_deref(), cfg!(feature = "account-canary"))
}

pub fn routed_for(value: String, canary: bool, slot: Option<&str>) -> Result<String> {
    if !canary {
        return if slot.is_some() {
            Err(CoreError::Forbidden)
        } else {
            Ok(value)
        };
    }
    match slot {
        Some(slot) => {
            if !valid_signup_slot(slot) {
                return Err(CoreError::Invalid);
            }
            Ok(format!("nxc2_{slot}_{value}"))
        }
        None => Ok(format!("nxc1_{value}")),
    }
}

// A routing label is not a credential. Preserve every byte of the random value;
// the selected Core still verifies the full token, scope, lifetime and revocation.
pub fn try_routed(value: String) -> Result<String> {
    let slot = signup_slot()?;
    routed_for(value, cfg!(feature = "account-canary"), slot.as_deref())
}

pub fn routed(value: String) -> String {
    try_routed(value).expect("CORE_CANARY_SLOT must be unset or 0001..=0999 in account-canary")
}

pub fn strip_routed_for<'a>(value: &'a str, canary: bool, slot: Option<&str>) -> Option<&'a str> {
    if !canary {
        return slot.is_none().then_some(value);
    }
    match slot {
        Some(slot) => valid_signup_slot(slot)
            .then(|| {
                value
                    .strip_prefix("nxc2_")
                    .and_then(|rest| rest.strip_prefix(slot))
                    .and_then(|rest| rest.strip_prefix('_'))
            })
            .flatten(),
        None => value.strip_prefix("nxc1_"),
    }
}

pub fn strip_routed(value: &str) -> Option<&str> {
    let Ok(slot) = signup_slot() else {
        return None;
    };
    strip_routed_for(value, cfg!(feature = "account-canary"), slot.as_deref())
}

pub fn unrouted_resource_for<'a>(
    value: &'a str,
    canary: bool,
    slot: Option<&str>,
) -> Option<&'a str> {
    if !canary {
        return slot.is_none().then_some(value);
    }
    match slot {
        Some(slot) => strip_routed_for(value, true, Some(slot)),
        None => Some(value.strip_prefix("nxc1_").unwrap_or(value)),
    }
}

pub fn unrouted_resource(value: &str) -> Option<&str> {
    let Ok(slot) = signup_slot() else {
        return None;
    };
    unrouted_resource_for(value, cfg!(feature = "account-canary"), slot.as_deref())
}

pub fn unrouted(value: &str) -> &str {
    if !cfg!(feature = "account-canary") {
        return value;
    }
    let Ok(slot) = signup_slot() else {
        return value;
    };
    match slot.as_deref() {
        Some(slot) => strip_routed_for(value, true, Some(slot)).unwrap_or(value),
        None => value.strip_prefix("nxc1_").unwrap_or(value),
    }
}

pub fn image_ticket_expiry_for(expires: i64, canary: bool, slot: Option<&str>) -> Result<String> {
    if !canary {
        return if slot.is_some() {
            Err(CoreError::Forbidden)
        } else {
            Ok(expires.to_string())
        };
    }
    match slot {
        Some(slot) => {
            if !valid_signup_slot(slot) {
                return Err(CoreError::Invalid);
            }
            Ok(format!("02{slot}{expires}"))
        }
        None => Ok(format!("0{expires}")),
    }
}

pub fn try_image_ticket_expiry(expires: i64) -> Result<String> {
    let slot = signup_slot()?;
    image_ticket_expiry_for(expires, cfg!(feature = "account-canary"), slot.as_deref())
}

pub fn image_ticket_expiry(expires: i64) -> String {
    try_image_ticket_expiry(expires)
        .expect("CORE_CANARY_SLOT must be unset or 0001..=0999 in account-canary")
}

pub fn parse_image_ticket_expiry_for(raw: &str, canary: bool, slot: Option<&str>) -> Option<i64> {
    let digits = if !canary {
        if slot.is_some() {
            return None;
        }
        raw
    } else {
        match slot {
            Some(slot) => {
                if !valid_signup_slot(slot) {
                    return None;
                }
                raw.strip_prefix("02")
                    .and_then(|rest| rest.strip_prefix(slot))?
            }
            None => raw.strip_prefix('0').unwrap_or(raw),
        }
    };
    if digits.len() != 13 || digits.starts_with('0') || !digits.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    digits.parse().ok()
}

pub fn parse_image_ticket_expiry(raw: &str) -> Option<i64> {
    let Ok(slot) = signup_slot() else {
        return None;
    };
    parse_image_ticket_expiry_for(raw, cfg!(feature = "account-canary"), slot.as_deref())
}

pub fn pairing_for(value: String, canary: bool, slot: Option<&str>) -> Result<String> {
    if !canary {
        return if slot.is_some() {
            Err(CoreError::Forbidden)
        } else {
            Ok(value)
        };
    }
    match slot {
        Some(slot) => {
            if !valid_signup_slot(slot) {
                return Err(CoreError::Invalid);
            }
            Ok(format!("NXC2-{slot}-{value}"))
        }
        None => Ok(format!("NXC1-{value}")),
    }
}

pub fn try_pairing(value: String) -> Result<String> {
    let slot = signup_slot()?;
    pairing_for(value, cfg!(feature = "account-canary"), slot.as_deref())
}

pub fn pairing(value: String) -> String {
    try_pairing(value).expect("CORE_CANARY_SLOT must be unset or 0001..=0999 in account-canary")
}

pub fn monitor_id_from_uuid(uuid: Uuid, canary: bool, slot: Option<&str>) -> Result<String> {
    if !canary {
        return if slot.is_some() {
            Err(CoreError::Forbidden)
        } else {
            Ok(uuid.to_string())
        };
    }
    match slot {
        Some(slot) => {
            if !valid_signup_slot(slot) {
                return Err(CoreError::Invalid);
            }
            let mut bytes = *uuid.as_bytes();
            let s = slot.as_bytes();
            let d1 = s[1] - b'0';
            let d2 = s[2] - b'0';
            let d3 = s[3] - b'0';
            bytes[6] = 0xb0 | d1;
            bytes[7] = (d2 << 4) | d3;
            bytes[8] = (bytes[8] & 0x3f) | 0x80;
            Ok(Uuid::from_bytes(bytes).to_string())
        }
        None => Ok(uuid::Builder::from_custom_bytes(*uuid.as_bytes())
            .into_uuid()
            .to_string()),
    }
}

pub fn try_monitor_id() -> Result<String> {
    let slot = signup_slot()?;
    monitor_id_from_uuid(
        Uuid::new_v4(),
        cfg!(feature = "account-canary"),
        slot.as_deref(),
    )
}

pub fn monitor_id() -> String {
    try_monitor_id().expect("CORE_CANARY_SLOT must be unset or 0001..=0999 in account-canary")
}

/// Extract the signup slot from a `b<ddd>` monitor UUID routing label.
/// Routing labels never authorize webhook delivery; signature verification still applies.
pub fn monitor_slot(monitor_id: &str) -> Option<String> {
    let raw = monitor_id.as_bytes();
    if raw.len() != 36 || raw[8] != b'-' || raw[13] != b'-' || raw[18] != b'-' || raw[23] != b'-' {
        return None;
    }
    let uuid = Uuid::parse_str(monitor_id).ok()?;
    if uuid.get_variant() != uuid::Variant::RFC4122 {
        return None;
    }
    let bytes = uuid.as_bytes();
    if bytes[6] >> 4 != 0xb {
        return None;
    }
    let d1 = bytes[6] & 0x0f;
    let d2 = bytes[7] >> 4;
    let d3 = bytes[7] & 0x0f;
    if d1 > 9 || d2 > 9 || d3 > 9 || (d1 == 0 && d2 == 0 && d3 == 0) {
        return None;
    }
    Some(format!("0{d1}{d2}{d3}"))
}

pub fn first_cut_id(tag: &str, value: &str) -> Uuid {
    let bytes = sha(format!("first-cut/{tag}/{value}").as_bytes());
    let mut id = [0; 16];
    id.copy_from_slice(&bytes[..16]);
    uuid::Builder::from_custom_bytes(id).into_uuid()
}

// Node indexes account-workspaces by JSON.stringify([issuer, subject]), not email.
fn identity(issuer: &str, subject: &str) -> Result<[u8; 32]> {
    if issuer != ISSUER || subject.is_empty() {
        return Err(CoreError::Forbidden);
    }
    Ok(sha(
        &serde_json::to_vec(&(issuer, subject)).map_err(|_| CoreError::Invalid)?
    ))
}

#[derive(Clone, Copy)]
pub struct SiteOwner {
    digest: [u8; 32],
    workspace: Uuid,
    edge: Uuid,
}

impl SiteOwner {
    pub fn bind(edge: Uuid, workspace: Uuid, issuer: &str, subject: &str) -> Result<Self> {
        let digest = identity(issuer, subject)?;
        let key = hex(&digest);
        if first_cut_id("edge", &key) != edge || first_cut_id("primary", &key) != workspace {
            return Err(CoreError::Forbidden);
        }
        Ok(Self {
            digest,
            workspace,
            edge,
        })
    }

    pub fn matches_key(&self, key: &str) -> bool {
        hex(&self.digest) == key
    }

    pub fn selected(&self, issuer: &str, subject: &str) -> Result<bool> {
        Ok(identity(issuer, subject)? == self.digest)
    }

    pub fn check(&self, issuer: &str, subject: &str, target: Uuid, rust: bool) -> Result<()> {
        if target.is_nil()
            || target == self.edge
            || (target == self.workspace) != rust
            || self.selected(issuer, subject)? != rust
        {
            return Err(CoreError::Forbidden);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_verified_site_owner_can_use_the_rust_workspace() {
        let key = hex(&sha(br#"["https://user.nexorai.com.cn","chosen"]"#));
        let edge = first_cut_id("edge", &key);
        let work = first_cut_id("primary", &key);
        let legacy = first_cut_id("legacy", &key);
        let pin = SiteOwner::bind(edge, work, ISSUER, "chosen").unwrap();
        assert!(SiteOwner::bind(edge, legacy, ISSUER, "chosen").is_err());
        assert!(SiteOwner::bind(legacy, work, ISSUER, "chosen").is_err());
        assert!(SiteOwner::bind(edge, work, ISSUER, "root").is_err());
        assert!(pin.matches_key(&key));
        assert!(pin.check(ISSUER, "chosen", work, true).is_ok());
        assert!(pin.check(ISSUER, "root", legacy, false).is_ok());
        assert!(pin.check(ISSUER, "chosen", legacy, false).is_err());
        assert!(pin.check(ISSUER, "root", work, true).is_err());
        assert!(pin.check(ISSUER, "root", work, false).is_err());
        assert!(pin.check(ISSUER, "root", edge, false).is_err());
        assert!(
            pin.check("http://localhost", "chosen", legacy, false)
                .is_err()
        );
    }

    #[test]
    fn resource_clues_only_activate_under_account_canary() {
        let token = routed("0123456789abcdefABCDEF".into());
        assert_eq!(token.starts_with("nxc1_"), cfg!(feature = "account-canary"));
        assert_eq!(unrouted(&token), "0123456789abcdefABCDEF");
        assert_eq!(
            unrouted("nxc1_0123456789abcdefABCDEF"),
            if cfg!(feature = "account-canary") {
                "0123456789abcdefABCDEF"
            } else {
                "nxc1_0123456789abcdefABCDEF"
            }
        );

        let exp = image_ticket_expiry(1_700_000_000_000);
        assert_eq!(exp.starts_with('0'), cfg!(feature = "account-canary"));
        assert_eq!(parse_image_ticket_expiry(&exp), Some(1_700_000_000_000));
        assert_eq!(
            parse_image_ticket_expiry("1700000000000"),
            Some(1_700_000_000_000)
        );
        assert_eq!(
            parse_image_ticket_expiry("01700000000000"),
            cfg!(feature = "account-canary").then_some(1_700_000_000_000)
        );
        assert_eq!(parse_image_ticket_expiry("00170000000000"), None);
        assert_eq!(parse_image_ticket_expiry("0000000000000"), None);
    }

    #[test]
    fn signup_slot_validates_strict_four_digit_range_and_feature_gate() {
        assert_eq!(signup_slot_from(None, false).unwrap(), None);
        assert_eq!(signup_slot_from(None, true).unwrap(), None);
        assert_eq!(
            signup_slot_from(Some(OsStr::new("0001")), false),
            Err(CoreError::Forbidden)
        );
        assert_eq!(
            signup_slot_from(Some(OsStr::new("")), false),
            Err(CoreError::Forbidden)
        );
        assert_eq!(
            signup_slot_from(Some(OsStr::new("0001")), true).unwrap(),
            Some("0001".into())
        );
        assert_eq!(
            signup_slot_from(Some(OsStr::new("0999")), true).unwrap(),
            Some("0999".into())
        );
        for bad in [
            "", "0", "001", "0000", "1000", "00001", " 0001", "0001 ", "+001", "000a", "00a1",
            "000\n",
        ] {
            assert!(!valid_signup_slot(bad), "{bad:?}");
            assert_eq!(
                signup_slot_from(Some(OsStr::new(bad)), true),
                Err(CoreError::Invalid),
                "{bad:?}"
            );
        }
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            let raw = OsStr::from_bytes(&[0xff]);
            assert_eq!(
                signup_slot_from(Some(raw), false),
                Err(CoreError::Forbidden)
            );
            assert_eq!(signup_slot_from(Some(raw), true), Err(CoreError::Invalid));
        }
        #[cfg(windows)]
        {
            use std::os::windows::ffi::OsStringExt;
            let raw = std::ffi::OsString::from_wide(&[0xd800]);
            assert_eq!(
                signup_slot_from(Some(raw.as_os_str()), false),
                Err(CoreError::Forbidden)
            );
            assert_eq!(
                signup_slot_from(Some(raw.as_os_str()), true),
                Err(CoreError::Invalid)
            );
        }
    }

    #[test]
    fn signup_slot_resource_labels_preserve_entropy_and_isolate_slots() {
        let raw43 = "0123456789abcdefABCDEF0123456789abcdefABCDE";
        assert_eq!(raw43.len(), 43);

        // Non-canary leaves values unprefixed and rejects slot configuration.
        assert_eq!(routed_for(raw43.into(), false, None).unwrap(), raw43);
        assert_eq!(
            routed_for(raw43.into(), false, Some("0001")),
            Err(CoreError::Forbidden)
        );
        assert_eq!(strip_routed_for(raw43, false, None), Some(raw43));
        assert_eq!(strip_routed_for(raw43, false, Some("0001")), None);

        // Legacy single-account canary (nxc1) remains unchanged.
        let nxc1 = routed_for(raw43.into(), true, None).unwrap();
        assert_eq!(nxc1, format!("nxc1_{raw43}"));
        assert_eq!(strip_routed_for(&nxc1, true, None), Some(raw43));
        assert_eq!(strip_routed_for(raw43, true, None), None);
        assert_eq!(unrouted_resource_for(&nxc1, true, None), Some(raw43));
        assert_eq!(unrouted_resource_for(raw43, true, None), Some(raw43));

        // Signup slot (nxc2_<slot>_<full_raw>) preserves all random bytes and isolates slots.
        let nxc2 = routed_for(raw43.into(), true, Some("0001")).unwrap();
        assert_eq!(nxc2, format!("nxc2_0001_{raw43}"));
        assert_eq!(nxc2.len(), 10 + 43);
        assert_eq!(strip_routed_for(&nxc2, true, Some("0001")), Some(raw43));
        assert_eq!(strip_routed_for(&nxc2, true, Some("0002")), None);
        assert_eq!(strip_routed_for(&nxc2, true, None), None);
        assert_eq!(strip_routed_for(&nxc1, true, Some("0001")), None);
        assert_eq!(strip_routed_for(raw43, true, Some("0001")), None);
        assert_eq!(
            unrouted_resource_for(&nxc2, true, Some("0001")),
            Some(raw43)
        );
        assert_eq!(unrouted_resource_for(&nxc2, true, Some("0002")), None);
        assert_eq!(unrouted_resource_for(&nxc1, true, Some("0001")), None);
        assert_eq!(unrouted_resource_for(raw43, true, Some("0001")), None);
        assert_eq!(
            unrouted_resource_for(&nxc2, true, None),
            Some(nxc2.as_str())
        );
        assert_eq!(
            routed_for(raw43.into(), true, Some("0000")),
            Err(CoreError::Invalid)
        );

        // Pairing codes preserve full random code width.
        assert_eq!(
            pairing_for("ABCD-EFGH".into(), false, None).unwrap(),
            "ABCD-EFGH"
        );
        assert_eq!(
            pairing_for("ABCD-EFGH".into(), true, None).unwrap(),
            "NXC1-ABCD-EFGH"
        );
        assert_eq!(
            pairing_for("ABCD-EFGH".into(), true, Some("0001")).unwrap(),
            "NXC2-0001-ABCD-EFGH"
        );
        assert_eq!(
            pairing_for("ABCD-EFGH-JKLM".into(), true, Some("0999")).unwrap(),
            "NXC2-0999-ABCD-EFGH-JKLM"
        );
        assert_eq!(
            pairing_for("ABCD-EFGH".into(), true, Some("1000")),
            Err(CoreError::Invalid)
        );

        // Signed image expiry field: 02<slot><13-digit-ms>.
        let exp = 1_700_000_000_000_i64;
        let tagged = image_ticket_expiry_for(exp, true, Some("0001")).unwrap();
        assert_eq!(tagged, "0200011700000000000");
        assert_eq!(tagged.len(), 19);
        assert_eq!(
            parse_image_ticket_expiry_for(&tagged, true, Some("0001")),
            Some(exp)
        );
        assert_eq!(
            parse_image_ticket_expiry_for("0209992000000000000", true, Some("0999")),
            Some(2_000_000_000_000)
        );
        assert_eq!(
            parse_image_ticket_expiry_for(&tagged, true, Some("0002")),
            None
        );
        assert_eq!(parse_image_ticket_expiry_for(&tagged, true, None), None);
        assert_eq!(parse_image_ticket_expiry_for(&tagged, false, None), None);
        assert_eq!(
            parse_image_ticket_expiry_for("01700000000000", true, Some("0001")),
            None
        );
        assert_eq!(
            parse_image_ticket_expiry_for("1700000000000", true, Some("0001")),
            None
        );
        assert_eq!(
            parse_image_ticket_expiry_for("0200010000000000000", true, Some("0001")),
            None
        );
        assert_eq!(
            parse_image_ticket_expiry_for("02000101700000000000", true, Some("0001")),
            None
        );
        assert_eq!(
            parse_image_ticket_expiry_for("0200001700000000000", true, Some("0000")),
            None
        );
    }

    #[test]
    fn signup_slot_monitor_uuid_encodes_group3_b_slot_and_preserves_variant_and_random_bytes() {
        let base = Uuid::parse_str("12345678-9abc-4def-9123-456789abcdef").unwrap();

        let plain = monitor_id_from_uuid(base, false, None).unwrap();
        assert_eq!(plain, base.to_string());
        assert_eq!(monitor_slot(&plain), None);

        let nxc1 = monitor_id_from_uuid(base, true, None).unwrap();
        let nxc1_uuid = Uuid::parse_str(&nxc1).unwrap();
        assert_eq!(nxc1_uuid.get_version_num(), 8);
        assert_eq!(nxc1_uuid.get_variant(), uuid::Variant::RFC4122);
        assert_eq!(monitor_slot(&nxc1), None);

        for (slot, group3) in [("0001", "b001"), ("0042", "b042"), ("0999", "b999")] {
            let mid = monitor_id_from_uuid(base, true, Some(slot)).unwrap();
            assert_eq!(mid.len(), 36);
            assert_eq!(mid, format!("12345678-9abc-{group3}-9123-456789abcdef"));
            let parsed = Uuid::parse_str(&mid).unwrap();
            assert_eq!(parsed.get_version_num(), 0xb);
            assert_eq!(parsed.get_variant(), uuid::Variant::RFC4122);
            // All other random bytes remain intact.
            assert_eq!(&parsed.as_bytes()[..6], &base.as_bytes()[..6]);
            assert_eq!(&parsed.as_bytes()[8..], &base.as_bytes()[8..]);
            assert_eq!(monitor_slot(&mid), Some(slot.into()));
        }

        // Reject invalid decimal digits, slot 0000, non-RFC4122 variant, or wrong format.
        assert_eq!(
            monitor_id_from_uuid(base, true, Some("0000")),
            Err(CoreError::Invalid)
        );
        assert_eq!(
            monitor_id_from_uuid(base, true, Some("1000")),
            Err(CoreError::Invalid)
        );
        assert_eq!(monitor_slot("12345678-9abc-b000-9123-456789abcdef"), None);
        assert_eq!(monitor_slot("12345678-9abc-b00a-9123-456789abcdef"), None);
        assert_eq!(monitor_slot("12345678-9abc-b001-0123-456789abcdef"), None);
        assert_eq!(monitor_slot("{12345678-9abc-b001-9123-456789abcdef}"), None);
    }
}
