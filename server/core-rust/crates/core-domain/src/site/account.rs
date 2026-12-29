use super::config::ISSUER;
use crate::{
    CoreError, Result,
    domains::identity::{hex, sha},
};
use ring::constant_time::verify_slices_are_equal;
use std::ffi::OsStr;
use uuid::Uuid;

const CANARY_SLOT_ENV: &str = "CORE_CANARY_SLOT";
const CANARY_EMAIL_SHA256_ENV: &str = "CORE_CANARY_EMAIL_SHA256";
const CANARY_WORKSPACE_KEY_ENV: &str = "CORE_CANARY_WORKSPACE_KEY";
const FORWARD_WORKSPACE_KEY_ENV: &str = "CORE_FORWARD_WORKSPACE_KEY";

pub const FORWARD_EDGE_PORT_MIN: u16 = 25101;
pub const FORWARD_EDGE_PORT_MAX: u16 = 25999;

/// Exact 4-digit decimal signup slot in `"0001"..="0999"`.
pub fn valid_signup_slot(slot: &str) -> bool {
    let bytes = slot.as_bytes();
    bytes.len() == 4
        && bytes[0] == b'0'
        && bytes[1..].iter().all(u8::is_ascii_digit)
        && slot != "0000"
}

/// Exact 64-char lowercase hex workspace key (`sha256(JSON.stringify([issuer, subject]))`).
pub fn valid_workspace_key(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
}

pub fn is_forward_edge_port(port: u16) -> bool {
    (FORWARD_EDGE_PORT_MIN..=FORWARD_EDGE_PORT_MAX).contains(&port)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RouteMode {
    /// Standard build and unified Edge. Historical labels are credential
    /// bytes in this mode and must be included in the lookup digest.
    Plain,
    /// Legacy single-account canary (`nxc1_`, `NXC1-`, `0<ts>`, UUID v8).
    Canary,
    /// Invite-only signup slot (`nxc2_<slot>_`, `NXC2-<slot>-`, `02<slot><ts>`, UUID `b<ddd>`).
    SignupSlot(String),
    /// Formal single-account forward migration (`nxf1_`, `NXF1-`, `03<ts>`, UUID `c<xxx>`).
    ForwardMigrated(String),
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

pub fn route_mode_from(
    canary: bool,
    forward_key: Option<&OsStr>,
    slot: Option<&OsStr>,
    canary_email: Option<&OsStr>,
    canary_workspace_key: Option<&OsStr>,
) -> Result<RouteMode> {
    if !canary {
        return if forward_key.is_some()
            || slot.is_some()
            || canary_email.is_some()
            || canary_workspace_key.is_some()
        {
            Err(CoreError::Forbidden)
        } else {
            Ok(RouteMode::Plain)
        };
    }
    if let Some(raw) = forward_key {
        if slot.is_some() || canary_email.is_some() || canary_workspace_key.is_some() {
            return Err(CoreError::Forbidden);
        }
        let key = raw.to_str().ok_or(CoreError::Invalid)?;
        if !valid_workspace_key(key) {
            return Err(CoreError::Invalid);
        }
        return Ok(RouteMode::ForwardMigrated(key.to_owned()));
    }
    if let Some(slot) = signup_slot_from(slot, true)? {
        if canary_workspace_key.is_some() {
            return Err(CoreError::Forbidden);
        }
        return Ok(RouteMode::SignupSlot(slot));
    }
    if canary_email.is_some() {
        return Err(CoreError::Forbidden);
    }
    Ok(RouteMode::Canary)
}

pub fn route_mode() -> Result<RouteMode> {
    let forward = std::env::var_os(FORWARD_WORKSPACE_KEY_ENV);
    let slot = std::env::var_os(CANARY_SLOT_ENV);
    let email = std::env::var_os(CANARY_EMAIL_SHA256_ENV);
    let canary_key = std::env::var_os(CANARY_WORKSPACE_KEY_ENV);
    route_mode_from(
        cfg!(feature = "account-canary"),
        forward.as_deref(),
        slot.as_deref(),
        email.as_deref(),
        canary_key.as_deref(),
    )
}

pub fn forward_workspace_key() -> Result<Option<String>> {
    match route_mode()? {
        RouteMode::ForwardMigrated(key) => Ok(Some(key)),
        RouteMode::Plain | RouteMode::Canary | RouteMode::SignupSlot(_) => Ok(None),
    }
}

pub fn signup_slot() -> Result<Option<String>> {
    match route_mode()? {
        RouteMode::SignupSlot(slot) => Ok(Some(slot)),
        RouteMode::Plain | RouteMode::Canary | RouteMode::ForwardMigrated(_) => Ok(None),
    }
}

/// Unified G issues a full 256-bit token even in a canary-capable binary.
pub fn unified_session_token() -> Result<String> {
    crate::domains::identity::token()
}

/// Resolve the exact presented bytes, including any historical routing label.
pub fn unified_session_digest(token: &str) -> Result<String> {
    if token.is_empty() || token.encode_utf16().count() > 200 {
        return Err(CoreError::Unauthorized);
    }
    Ok(hex(&sha(token.as_bytes())))
}

pub fn routed_for_mode(value: String, mode: &RouteMode) -> Result<String> {
    match mode {
        RouteMode::Plain => Ok(value),
        RouteMode::Canary => Ok(format!("nxc1_{value}")),
        RouteMode::SignupSlot(slot) => {
            if !valid_signup_slot(slot) {
                return Err(CoreError::Invalid);
            }
            Ok(format!("nxc2_{slot}_{value}"))
        }
        RouteMode::ForwardMigrated(key) => {
            if !valid_workspace_key(key) {
                return Err(CoreError::Invalid);
            }
            Ok(format!("nxf1_{value}"))
        }
    }
}

pub fn routed_for(value: String, canary: bool, slot: Option<&str>) -> Result<String> {
    if !canary {
        return if slot.is_some() {
            Err(CoreError::Forbidden)
        } else {
            Ok(value)
        };
    }
    let mode = match slot {
        Some(slot) => RouteMode::SignupSlot(slot.to_owned()),
        None => RouteMode::Canary,
    };
    routed_for_mode(value, &mode)
}

// A routing label is not a credential. Preserve every byte of the random value;
// the selected Core still verifies the full token, scope, lifetime and revocation.
pub fn try_routed(value: String) -> Result<String> {
    let mode = route_mode()?;
    routed_for_mode(value, &mode)
}

pub fn routed(value: String) -> String {
    try_routed(value).expect(
        "routing mode env must be valid (CORE_CANARY_SLOT or mutually exclusive CORE_FORWARD_WORKSPACE_KEY in account-canary)",
    )
}

pub fn strip_routed_for_mode<'a>(value: &'a str, mode: &RouteMode) -> Option<&'a str> {
    match mode {
        RouteMode::Plain => Some(value),
        RouteMode::Canary => value.strip_prefix("nxc1_"),
        RouteMode::SignupSlot(slot) => valid_signup_slot(slot)
            .then(|| {
                value
                    .strip_prefix("nxc2_")
                    .and_then(|rest| rest.strip_prefix(slot.as_str()))
                    .and_then(|rest| rest.strip_prefix('_'))
            })
            .flatten(),
        RouteMode::ForwardMigrated(key) => valid_workspace_key(key)
            .then(|| value.strip_prefix("nxf1_"))
            .flatten(),
    }
}

pub fn strip_routed_for<'a>(value: &'a str, canary: bool, slot: Option<&str>) -> Option<&'a str> {
    if !canary {
        return slot.is_none().then_some(value);
    }
    let mode = match slot {
        Some(slot) => RouteMode::SignupSlot(slot.to_owned()),
        None => RouteMode::Canary,
    };
    strip_routed_for_mode(value, &mode)
}

pub fn strip_routed(value: &str) -> Option<&str> {
    let Ok(mode) = route_mode() else {
        return None;
    };
    strip_routed_for_mode(value, &mode)
}

pub fn unrouted_resource_for_mode<'a>(value: &'a str, mode: &RouteMode) -> Option<&'a str> {
    match mode {
        RouteMode::Plain => Some(value),
        RouteMode::Canary => Some(value.strip_prefix("nxc1_").unwrap_or(value)),
        RouteMode::SignupSlot(_) | RouteMode::ForwardMigrated(_) => {
            strip_routed_for_mode(value, mode)
        }
    }
}

pub fn unrouted_resource_for<'a>(
    value: &'a str,
    canary: bool,
    slot: Option<&str>,
) -> Option<&'a str> {
    if !canary {
        return slot.is_none().then_some(value);
    }
    let mode = match slot {
        Some(slot) => RouteMode::SignupSlot(slot.to_owned()),
        None => RouteMode::Canary,
    };
    unrouted_resource_for_mode(value, &mode)
}

pub fn unrouted_resource(value: &str) -> Option<&str> {
    let Ok(mode) = route_mode() else {
        return None;
    };
    unrouted_resource_for_mode(value, &mode)
}

pub fn unrouted(value: &str) -> &str {
    if !cfg!(feature = "account-canary") {
        return value;
    }
    let Ok(mode) = route_mode() else {
        return value;
    };
    match &mode {
        RouteMode::Plain => value,
        RouteMode::Canary => value.strip_prefix("nxc1_").unwrap_or(value),
        RouteMode::SignupSlot(_) | RouteMode::ForwardMigrated(_) => {
            strip_routed_for_mode(value, &mode).unwrap_or(value)
        }
    }
}

pub fn image_ticket_expiry_for_mode(expires: i64, mode: &RouteMode) -> Result<String> {
    match mode {
        RouteMode::Plain => Ok(expires.to_string()),
        RouteMode::Canary => Ok(format!("0{expires}")),
        RouteMode::SignupSlot(slot) => {
            if !valid_signup_slot(slot) {
                return Err(CoreError::Invalid);
            }
            Ok(format!("02{slot}{expires}"))
        }
        RouteMode::ForwardMigrated(key) => {
            if !valid_workspace_key(key) {
                return Err(CoreError::Invalid);
            }
            Ok(format!("03{expires}"))
        }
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
    let mode = match slot {
        Some(slot) => RouteMode::SignupSlot(slot.to_owned()),
        None => RouteMode::Canary,
    };
    image_ticket_expiry_for_mode(expires, &mode)
}

pub fn try_image_ticket_expiry(expires: i64) -> Result<String> {
    let mode = route_mode()?;
    image_ticket_expiry_for_mode(expires, &mode)
}

pub fn image_ticket_expiry(expires: i64) -> String {
    try_image_ticket_expiry(expires).expect(
        "routing mode env must be valid (CORE_CANARY_SLOT or mutually exclusive CORE_FORWARD_WORKSPACE_KEY in account-canary)",
    )
}

pub fn parse_image_ticket_expiry_for_mode(raw: &str, mode: &RouteMode) -> Option<i64> {
    let digits = match mode {
        RouteMode::Plain => raw,
        RouteMode::Canary => raw.strip_prefix('0').unwrap_or(raw),
        RouteMode::SignupSlot(slot) => {
            if !valid_signup_slot(slot) {
                return None;
            }
            raw.strip_prefix("02")
                .and_then(|rest| rest.strip_prefix(slot.as_str()))?
        }
        RouteMode::ForwardMigrated(key) => {
            if !valid_workspace_key(key) {
                return None;
            }
            raw.strip_prefix("03")?
        }
    };
    if digits.len() != 13 || digits.starts_with('0') || !digits.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    digits.parse().ok()
}

pub fn parse_image_ticket_expiry_for(raw: &str, canary: bool, slot: Option<&str>) -> Option<i64> {
    if !canary {
        if slot.is_some() {
            return None;
        }
        return parse_image_ticket_expiry_for_mode(raw, &RouteMode::Plain);
    }
    let mode = match slot {
        Some(slot) => RouteMode::SignupSlot(slot.to_owned()),
        None => RouteMode::Canary,
    };
    parse_image_ticket_expiry_for_mode(raw, &mode)
}

pub fn parse_image_ticket_expiry(raw: &str) -> Option<i64> {
    let Ok(mode) = route_mode() else {
        return None;
    };
    parse_image_ticket_expiry_for_mode(raw, &mode)
}

pub fn pairing_for_mode(value: String, mode: &RouteMode) -> Result<String> {
    match mode {
        RouteMode::Plain => Ok(value),
        RouteMode::Canary => Ok(format!("NXC1-{value}")),
        RouteMode::SignupSlot(slot) => {
            if !valid_signup_slot(slot) {
                return Err(CoreError::Invalid);
            }
            Ok(format!("NXC2-{slot}-{value}"))
        }
        RouteMode::ForwardMigrated(key) => {
            if !valid_workspace_key(key) {
                return Err(CoreError::Invalid);
            }
            Ok(format!("NXF1-{value}"))
        }
    }
}

pub fn pairing_for(value: String, canary: bool, slot: Option<&str>) -> Result<String> {
    if !canary {
        return if slot.is_some() {
            Err(CoreError::Forbidden)
        } else {
            Ok(value)
        };
    }
    let mode = match slot {
        Some(slot) => RouteMode::SignupSlot(slot.to_owned()),
        None => RouteMode::Canary,
    };
    pairing_for_mode(value, &mode)
}

pub fn try_pairing(value: String) -> Result<String> {
    let mode = route_mode()?;
    pairing_for_mode(value, &mode)
}

pub fn pairing(value: String) -> String {
    try_pairing(value).expect(
        "routing mode env must be valid (CORE_CANARY_SLOT or mutually exclusive CORE_FORWARD_WORKSPACE_KEY in account-canary)",
    )
}

pub fn monitor_id_from_uuid_for_mode(uuid: Uuid, mode: &RouteMode) -> Result<String> {
    match mode {
        RouteMode::Plain => Ok(uuid.to_string()),
        RouteMode::Canary => Ok(uuid::Builder::from_custom_bytes(*uuid.as_bytes())
            .into_uuid()
            .to_string()),
        RouteMode::SignupSlot(slot) => {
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
        RouteMode::ForwardMigrated(key) => {
            if !valid_workspace_key(key) {
                return Err(CoreError::Invalid);
            }
            let mut bytes = *uuid.as_bytes();
            // Encode group-3 `c` routing nibble while preserving all 122 random bits and RFC4122 variant.
            bytes[6] = 0xc0 | (bytes[6] & 0x0f);
            bytes[8] = (bytes[8] & 0x3f) | 0x80;
            Ok(Uuid::from_bytes(bytes).to_string())
        }
    }
}

pub fn monitor_id_from_uuid(uuid: Uuid, canary: bool, slot: Option<&str>) -> Result<String> {
    if !canary {
        return if slot.is_some() {
            Err(CoreError::Forbidden)
        } else {
            Ok(uuid.to_string())
        };
    }
    let mode = match slot {
        Some(slot) => RouteMode::SignupSlot(slot.to_owned()),
        None => RouteMode::Canary,
    };
    monitor_id_from_uuid_for_mode(uuid, &mode)
}

pub fn try_monitor_id() -> Result<String> {
    let mode = route_mode()?;
    monitor_id_from_uuid_for_mode(Uuid::new_v4(), &mode)
}

pub fn monitor_id() -> String {
    try_monitor_id().expect(
        "routing mode env must be valid (CORE_CANARY_SLOT or mutually exclusive CORE_FORWARD_WORKSPACE_KEY in account-canary)",
    )
}

/// Returns true iff `monitor_id` is a lowercase/hex hyphenated RFC4122 UUID
/// carrying the forward-migration `c` group-3 routing marker (`c[0-9a-f]{3}`).
pub fn is_forward_monitor_id(monitor_id: &str) -> bool {
    let raw = monitor_id.as_bytes();
    if raw.len() != 36 || raw[8] != b'-' || raw[13] != b'-' || raw[18] != b'-' || raw[23] != b'-' {
        return false;
    }
    let Ok(uuid) = Uuid::parse_str(monitor_id) else {
        return false;
    };
    uuid.get_variant() == uuid::Variant::RFC4122 && (uuid.as_bytes()[6] >> 4) == 0xc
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

pub fn workspace_key_for_identity(issuer: &str, subject: &str) -> Result<String> {
    Ok(hex(&identity(issuer, subject)?))
}

/// Pin for a single formal forward-migrated account (`nxf1`).
/// Binds real imported `(issuer, subject)` -> `workspace_key` plus the exact
/// business `(edge_wid, app_wid, cut_id, cut_epoch)` with zero fallback to `N`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ForwardOwner {
    digest: [u8; 32],
    edge: Uuid,
    workspace: Uuid,
    cut_id: Uuid,
    cut_epoch: u64,
}

impl ForwardOwner {
    pub fn bind(
        edge: Uuid,
        workspace: Uuid,
        cut_id: Uuid,
        cut_epoch: u64,
        issuer: &str,
        subject: &str,
        expected_key: &str,
    ) -> Result<Self> {
        if edge.is_nil()
            || workspace.is_nil()
            || cut_id.is_nil()
            || cut_epoch == 0
            || edge == workspace
            || edge == cut_id
            || workspace == cut_id
            || !valid_workspace_key(expected_key)
        {
            return Err(CoreError::Forbidden);
        }
        let digest = identity(issuer, subject)?;
        let actual_key = hex(&digest);
        if verify_slices_are_equal(actual_key.as_bytes(), expected_key.as_bytes()).is_err() {
            return Err(CoreError::Forbidden);
        }
        Ok(Self {
            digest,
            edge,
            workspace,
            cut_id,
            cut_epoch,
        })
    }

    pub fn edge(&self) -> Uuid {
        self.edge
    }

    pub fn workspace(&self) -> Uuid {
        self.workspace
    }

    pub fn cut_id(&self) -> Uuid {
        self.cut_id
    }

    pub fn cut_epoch(&self) -> u64 {
        self.cut_epoch
    }

    pub fn matches_key(&self, key: &str) -> bool {
        let actual = hex(&self.digest);
        valid_workspace_key(key)
            && verify_slices_are_equal(actual.as_bytes(), key.as_bytes()).is_ok()
    }

    pub fn selected(&self, issuer: &str, subject: &str) -> Result<bool> {
        let actual = identity(issuer, subject)?;
        Ok(verify_slices_are_equal(&actual, &self.digest).is_ok())
    }

    /// Forward-migrated single-account G/W strictly serves only the bound
    /// owner on the bound primary `app_wid`; fallback to `N` is always refused.
    pub fn check_primary(&self, issuer: &str, subject: &str, target: Uuid) -> Result<()> {
        if target.is_nil()
            || target == self.edge
            || target != self.workspace
            || !self.selected(issuer, subject)?
        {
            return Err(CoreError::Forbidden);
        }
        Ok(())
    }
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

    #[test]
    fn forward_route_mode_enforces_mutual_exclusion_and_nxf1_markers() {
        let wk = workspace_key_for_identity(ISSUER, "migrated-subject").unwrap();
        assert!(valid_workspace_key(&wk));

        // Feature gate: non-canary builds reject CORE_FORWARD_WORKSPACE_KEY.
        assert_eq!(
            route_mode_from(false, Some(OsStr::new(&wk)), None, None, None),
            Err(CoreError::Forbidden)
        );
        assert_eq!(
            route_mode_from(false, None, None, None, None).unwrap(),
            RouteMode::Plain
        );

        // Under account-canary: mutual exclusion with CORE_CANARY_SLOT,
        // CORE_CANARY_EMAIL_SHA256, and CORE_CANARY_WORKSPACE_KEY.
        assert_eq!(
            route_mode_from(true, Some(OsStr::new(&wk)), None, None, None).unwrap(),
            RouteMode::ForwardMigrated(wk.clone())
        );
        assert_eq!(
            route_mode_from(
                true,
                Some(OsStr::new(&wk)),
                Some(OsStr::new("0001")),
                None,
                None,
            ),
            Err(CoreError::Forbidden)
        );
        assert_eq!(
            route_mode_from(
                true,
                Some(OsStr::new(&wk)),
                None,
                Some(OsStr::new(&"b".repeat(64))),
                None,
            ),
            Err(CoreError::Forbidden)
        );
        assert_eq!(
            route_mode_from(
                true,
                Some(OsStr::new(&wk)),
                None,
                None,
                Some(OsStr::new(&"c".repeat(64))),
            ),
            Err(CoreError::Forbidden)
        );
        for bad in [
            "",
            "short",
            &"A".repeat(64),
            &"g".repeat(64),
            &format!("{wk}0"),
        ] {
            assert_eq!(
                route_mode_from(true, Some(OsStr::new(bad)), None, None, None),
                Err(CoreError::Invalid),
                "{bad:?}"
            );
        }

        // nxf1_ tokens preserve full entropy and reject nxc1_/nxc2_/unprefixed tokens.
        let mode = RouteMode::ForwardMigrated(wk.clone());
        let raw43 = "0123456789abcdefABCDEF0123456789abcdefABCDE";
        let nxf1 = routed_for_mode(raw43.into(), &mode).unwrap();
        assert_eq!(nxf1, format!("nxf1_{raw43}"));
        assert_eq!(nxf1.len(), 5 + 43);
        assert_eq!(strip_routed_for_mode(&nxf1, &mode), Some(raw43));
        assert_eq!(unrouted_resource_for_mode(&nxf1, &mode), Some(raw43));
        assert_eq!(strip_routed_for_mode(raw43, &mode), None);
        assert_eq!(unrouted_resource_for_mode(raw43, &mode), None);
        assert_eq!(strip_routed_for_mode(&format!("nxc1_{raw43}"), &mode), None);
        assert_eq!(
            strip_routed_for_mode(&format!("nxc2_0001_{raw43}"), &mode),
            None
        );
        assert_eq!(strip_routed_for_mode(&nxf1, &RouteMode::Canary), None);
        assert_eq!(
            strip_routed_for_mode(&nxf1, &RouteMode::SignupSlot("0001".into())),
            None
        );

        // NXF1- pairing codes preserve full code width.
        assert_eq!(
            pairing_for_mode("ABCD-EFGH".into(), &mode).unwrap(),
            "NXF1-ABCD-EFGH"
        );
        assert_eq!(
            pairing_for_mode("ABCD-EFGH-JKLM".into(), &mode).unwrap(),
            "NXF1-ABCD-EFGH-JKLM"
        );

        // 03<13-digit-ms> image ticket timestamps strictly isolated from plain/nxc1/nxc2.
        let exp = 1_700_000_000_000_i64;
        let ts = image_ticket_expiry_for_mode(exp, &mode).unwrap();
        assert_eq!(ts, "031700000000000");
        assert_eq!(parse_image_ticket_expiry_for_mode(&ts, &mode), Some(exp));
        assert_eq!(
            parse_image_ticket_expiry_for_mode("1700000000000", &mode),
            None
        );
        assert_eq!(
            parse_image_ticket_expiry_for_mode("01700000000000", &mode),
            None
        );
        assert_eq!(
            parse_image_ticket_expiry_for_mode("0200011700000000000", &mode),
            None
        );
        assert_eq!(
            parse_image_ticket_expiry_for_mode(&ts, &RouteMode::Canary),
            None
        );
        assert_eq!(
            parse_image_ticket_expiry_for_mode(&ts, &RouteMode::Plain),
            None
        );

        // GitHub monitor UUID encodes group-3 `c` nibble without reducing random bits.
        let base = Uuid::parse_str("12345678-9abc-4def-9123-456789abcdef").unwrap();
        let mid = monitor_id_from_uuid_for_mode(base, &mode).unwrap();
        assert_eq!(mid, "12345678-9abc-cdef-9123-456789abcdef");
        assert!(is_forward_monitor_id(&mid));
        assert_eq!(monitor_slot(&mid), None);
        assert!(!is_forward_monitor_id(
            &monitor_id_from_uuid(base, true, None).unwrap()
        ));
        assert!(!is_forward_monitor_id(
            &monitor_id_from_uuid(base, true, Some("0001")).unwrap()
        ));
        assert!(!is_forward_monitor_id(
            "12345678-9abc-cdef-0123-456789abcdef"
        ));

        // ForwardOwner binds distinct non-nil UUIDs + exact workspace_key and forbids N fallback.
        let edge = Uuid::new_v4();
        let app = Uuid::new_v4();
        let cut = Uuid::new_v4();
        let other = Uuid::new_v4();
        let owner = ForwardOwner::bind(edge, app, cut, 1, ISSUER, "migrated-subject", &wk).unwrap();
        assert!(owner.matches_key(&wk));
        assert!(owner.check_primary(ISSUER, "migrated-subject", app).is_ok());
        assert!(
            owner
                .check_primary(ISSUER, "migrated-subject", other)
                .is_err()
        );
        assert!(
            owner
                .check_primary(ISSUER, "migrated-subject", edge)
                .is_err()
        );
        assert!(owner.check_primary(ISSUER, "other-subject", app).is_err());
        assert!(
            owner
                .check_primary("http://localhost", "migrated-subject", app)
                .is_err()
        );
        assert!(ForwardOwner::bind(edge, edge, cut, 1, ISSUER, "migrated-subject", &wk).is_err());
        assert!(ForwardOwner::bind(edge, app, cut, 0, ISSUER, "migrated-subject", &wk).is_err());
        assert!(ForwardOwner::bind(edge, app, cut, 1, ISSUER, "wrong-subject", &wk).is_err());
    }
}
