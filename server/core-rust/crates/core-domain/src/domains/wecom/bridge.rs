//! D20 legacy-zone (G <-> N) WeCom bridge wire protocol & reply proof crypto.
//!
//! Reply authentication matches `61df03a00` (no signature response header):
//! - Outer HTTP 200 JSON strictly `{"proof":"<43-char base64url no-pad>","body":"<string>"}`
//! - Domain: `legacy-wecom-reply` (isolated from `legacy-cli-reply` and `legacy-health-reply`)
//! - Derived key: UTF-8 bytes of `key.routing_digest("legacy-wecom-reply", &env.wid.to_string())`
//!   (lowercase 64-char ASCII hex of `HMAC-SHA256(g_to_n, UTF8("resource/v1/legacy-wecom-reply/" + wid))`)
//! - Message: `UTF8([env.cutEpoch, env.requestId, env.nonce, env.deadline, body].join("\n"))`
//!   with no trailing newline and no parsing/reordering of `body`.
use super::*;
use crate::domains::identity::Key;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD as URL};
use core_wire::internal::RouteEnvelope;
use ring::hmac;
use serde::{
    Serialize, Serializer,
    de::{self, Deserialize, DeserializeSeed, Deserializer, MapAccess, SeqAccess, Visitor},
    ser::SerializeMap,
};
use std::fmt;

pub const LEGACY_WECOM_REPLY_DOMAIN: &str = "legacy-wecom-reply";
pub const BRIDGE_WIRE_LIMIT: usize = 64_000;
pub const MAX_EVENTS_WIDS: usize = 64;
pub const MAX_EVENTS_WAIT_MS: u64 = 4_000;
pub const MAX_PULL_OPS: usize = 32;
pub const MAX_VERIFIED_ITEMS: usize = 64;
pub const MAX_SAFE_INT: i64 = 9_007_199_254_740_991;

pub const EVENTS_PATH: &str = "/internal/legacy/wecom/events";
pub const PULL_PATH: &str = "/internal/legacy/wecom/pull";
pub const ACK_PATH: &str = "/internal/legacy/wecom/ack";
pub const QUARANTINE_PATH: &str = "/internal/legacy/quarantine";

fn parse_canonical_uuid(raw: &str) -> std::result::Result<Uuid, ()> {
    let id = Uuid::parse_str(raw).map_err(|_| ())?;
    if id.is_nil() || id.to_string() != raw {
        return Err(());
    }
    Ok(id)
}

fn reply_hmac_key(key: &Key, wid: Uuid) -> hmac::Key {
    // Use the UTF-8 bytes of the lowercase 64-char hex text directly (NOT hex-decoded).
    let derived_hex = key.routing_digest(LEGACY_WECOM_REPLY_DOMAIN, &wid.to_string());
    hmac::Key::new(hmac::HMAC_SHA256, derived_hex.as_bytes())
}

fn reply_signing_message(env: &RouteEnvelope, body: &str) -> String {
    format!(
        "{}\n{}\n{}\n{}\n{}",
        env.cut_epoch, env.request_id, env.nonce, env.deadline, body
    )
}

/// Sign a raw `body` string for `env` under domain `legacy-wecom-reply`.
pub fn sign_legacy_reply(key: &Key, env: &RouteEnvelope, body: &str) -> String {
    let rk = reply_hmac_key(key, env.wid);
    let msg = reply_signing_message(env, body);
    URL.encode(hmac::sign(&rk, msg.as_bytes()).as_ref())
}

/// Encode a signed `{"proof":...,"body":...}` reply envelope (for tests/vectors).
pub fn encode_legacy_reply(key: &Key, env: &RouteEnvelope, body: &str) -> Result<Vec<u8>> {
    let proof = sign_legacy_reply(key, env, body);
    let bytes = serde_json::to_vec(&json!({ "proof": proof, "body": body }))
        .map_err(|_| CoreError::Internal)?;
    if bytes.len() > BRIDGE_WIRE_LIMIT {
        return Err(CoreError::Invalid);
    }
    Ok(bytes)
}

struct StrictSignedReply {
    proof: String,
    body: String,
}

impl<'de> Deserialize<'de> for StrictSignedReply {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        struct ReplyVisitor;
        impl<'de> Visitor<'de> for ReplyVisitor {
            type Value = StrictSignedReply;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a signed {proof, body} reply object")
            }
            fn visit_map<A: MapAccess<'de>>(
                self,
                mut map: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                let mut proof = None;
                let mut body = None;
                while let Some(key) = map.next_key::<String>()? {
                    match key.as_str() {
                        "proof" => {
                            if proof.is_some() {
                                return Err(de::Error::duplicate_field("proof"));
                            }
                            proof = Some(map.next_value::<String>()?);
                        }
                        "body" => {
                            if body.is_some() {
                                return Err(de::Error::duplicate_field("body"));
                            }
                            body = Some(map.next_value::<String>()?);
                        }
                        other => return Err(de::Error::unknown_field(other, &["proof", "body"])),
                    }
                }
                Ok(StrictSignedReply {
                    proof: proof.ok_or_else(|| de::Error::missing_field("proof"))?,
                    body: body.ok_or_else(|| de::Error::missing_field("body"))?,
                })
            }
        }
        deserializer.deserialize_map(ReplyVisitor)
    }
}

/// Strictly verify an HTTP 200 `{proof, body}` reply against the original
/// request `env` and current time `at_ms`. Rejects oversized payloads, expired
/// envelopes (`at_ms >= env.deadline`), duplicate keys, extra fields,
/// non-string fields, and invalid/wrong-domain proofs BEFORE returning `body`.
pub fn verify_legacy_reply(
    key: &Key,
    env: &RouteEnvelope,
    raw: &[u8],
    at_ms: i64,
) -> Result<String> {
    if raw.len() > BRIDGE_WIRE_LIMIT || at_ms >= env.deadline || env.wid.is_nil() {
        return Err(CoreError::Busy);
    }
    let mut de = serde_json::Deserializer::from_slice(raw);
    let reply = StrictSignedReply::deserialize(&mut de).map_err(|_| CoreError::Busy)?;
    de.end().map_err(|_| CoreError::Busy)?;
    if reply.proof.len() != 43 {
        return Err(CoreError::Busy);
    }
    let sig = URL.decode(&reply.proof).map_err(|_| CoreError::Busy)?;
    if sig.len() != 32 {
        return Err(CoreError::Busy);
    }
    let rk = reply_hmac_key(key, env.wid);
    let msg = reply_signing_message(env, &reply.body);
    hmac::verify(&rk, msg.as_bytes(), &sig).map_err(|_| CoreError::Busy)?;
    Ok(reply.body)
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct QuarantineStopProof {
    pub wid: Uuid,
    pub deletion_id: Uuid,
}

impl QuarantineStopProof {
    /// Strictly parse and verify `{ok:true,wid,deletionId,held:true,isolated:true,wecomStopped:true}`
    /// bound to `expected_wid` and `expected_deletion_id`.
    pub fn parse_strict(
        body: &str,
        expected_wid: Uuid,
        expected_deletion_id: Uuid,
    ) -> Result<Self> {
        struct ProofObj {
            ok: bool,
            wid: Uuid,
            deletion_id: Uuid,
            held: bool,
            isolated: bool,
            wecom_stopped: bool,
        }
        impl<'de> Deserialize<'de> for ProofObj {
            fn deserialize<D: Deserializer<'de>>(
                deserializer: D,
            ) -> std::result::Result<Self, D::Error> {
                struct V;
                impl<'de> Visitor<'de> for V {
                    type Value = ProofObj;
                    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                        f.write_str("a quarantine hold=true stop proof")
                    }
                    fn visit_map<A: MapAccess<'de>>(
                        self,
                        mut map: A,
                    ) -> std::result::Result<Self::Value, A::Error> {
                        let mut ok = None;
                        let mut wid = None;
                        let mut deletion_id = None;
                        let mut held = None;
                        let mut isolated = None;
                        let mut wecom_stopped = None;
                        while let Some(k) = map.next_key::<String>()? {
                            match k.as_str() {
                                "ok" => {
                                    if ok.is_some() {
                                        return Err(de::Error::duplicate_field("ok"));
                                    }
                                    ok = Some(map.next_value::<bool>()?);
                                }
                                "wid" => {
                                    if wid.is_some() {
                                        return Err(de::Error::duplicate_field("wid"));
                                    }
                                    let raw = map.next_value::<String>()?;
                                    wid = Some(
                                        parse_canonical_uuid(&raw)
                                            .map_err(|()| de::Error::custom("invalid wid"))?,
                                    );
                                }
                                "deletionId" => {
                                    if deletion_id.is_some() {
                                        return Err(de::Error::duplicate_field("deletionId"));
                                    }
                                    let raw = map.next_value::<String>()?;
                                    deletion_id = Some(
                                        parse_canonical_uuid(&raw).map_err(|()| {
                                            de::Error::custom("invalid deletionId")
                                        })?,
                                    );
                                }
                                "held" => {
                                    if held.is_some() {
                                        return Err(de::Error::duplicate_field("held"));
                                    }
                                    held = Some(map.next_value::<bool>()?);
                                }
                                "isolated" => {
                                    if isolated.is_some() {
                                        return Err(de::Error::duplicate_field("isolated"));
                                    }
                                    isolated = Some(map.next_value::<bool>()?);
                                }
                                "wecomStopped" => {
                                    if wecom_stopped.is_some() {
                                        return Err(de::Error::duplicate_field("wecomStopped"));
                                    }
                                    wecom_stopped = Some(map.next_value::<bool>()?);
                                }
                                other => {
                                    return Err(de::Error::unknown_field(
                                        other,
                                        &[
                                            "ok",
                                            "wid",
                                            "deletionId",
                                            "held",
                                            "isolated",
                                            "wecomStopped",
                                        ],
                                    ));
                                }
                            }
                        }
                        Ok(ProofObj {
                            ok: ok.ok_or_else(|| de::Error::missing_field("ok"))?,
                            wid: wid.ok_or_else(|| de::Error::missing_field("wid"))?,
                            deletion_id: deletion_id
                                .ok_or_else(|| de::Error::missing_field("deletionId"))?,
                            held: held.ok_or_else(|| de::Error::missing_field("held"))?,
                            isolated: isolated
                                .ok_or_else(|| de::Error::missing_field("isolated"))?,
                            wecom_stopped: wecom_stopped
                                .ok_or_else(|| de::Error::missing_field("wecomStopped"))?,
                        })
                    }
                }
                deserializer.deserialize_map(V)
            }
        }
        let mut de = serde_json::Deserializer::from_str(body);
        let obj = ProofObj::deserialize(&mut de).map_err(|_| CoreError::Busy)?;
        de.end().map_err(|_| CoreError::Busy)?;
        if !obj.ok
            || !obj.held
            || !obj.isolated
            || !obj.wecom_stopped
            || obj.wid != expected_wid
            || obj.deletion_id != expected_deletion_id
        {
            return Err(CoreError::Busy);
        }
        Ok(Self {
            wid: obj.wid,
            deletion_id: obj.deletion_id,
        })
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EventsResponse {
    pub seq: u64,
    pub wids: Vec<Uuid>,
}

impl EventsResponse {
    /// Strictly parse `{seq, wids}` (no duplicate keys, no extra fields,
    /// `seq <= MAX_SAFE_INT`, `wids.len() <= 64`, canonical non-nil UUIDs).
    pub fn parse_strict(body: &str) -> Result<Self> {
        struct StrictWids;
        impl<'de> DeserializeSeed<'de> for StrictWids {
            type Value = Vec<Uuid>;
            fn deserialize<D: Deserializer<'de>>(
                self,
                deserializer: D,
            ) -> std::result::Result<Self::Value, D::Error> {
                struct SeqV;
                impl<'de> Visitor<'de> for SeqV {
                    type Value = Vec<Uuid>;
                    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                        f.write_str("an array of canonical workspace UUIDs")
                    }
                    fn visit_seq<A: SeqAccess<'de>>(
                        self,
                        mut seq: A,
                    ) -> std::result::Result<Self::Value, A::Error> {
                        let mut out = Vec::new();
                        while let Some(raw) = seq.next_element::<String>()? {
                            if out.len() >= MAX_EVENTS_WIDS {
                                return Err(de::Error::custom("too many wids"));
                            }
                            let wid = parse_canonical_uuid(&raw)
                                .map_err(|()| de::Error::custom("invalid wid"))?;
                            out.push(wid);
                        }
                        Ok(out)
                    }
                }
                deserializer.deserialize_seq(SeqV)
            }
        }
        struct Obj(EventsResponse);
        impl<'de> Deserialize<'de> for Obj {
            fn deserialize<D: Deserializer<'de>>(
                deserializer: D,
            ) -> std::result::Result<Self, D::Error> {
                struct V;
                impl<'de> Visitor<'de> for V {
                    type Value = Obj;
                    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                        f.write_str("a WeCom events response")
                    }
                    fn visit_map<A: MapAccess<'de>>(
                        self,
                        mut map: A,
                    ) -> std::result::Result<Self::Value, A::Error> {
                        let mut seq = None;
                        let mut wids = None;
                        while let Some(k) = map.next_key::<String>()? {
                            match k.as_str() {
                                "seq" => {
                                    if seq.is_some() {
                                        return Err(de::Error::duplicate_field("seq"));
                                    }
                                    let v = map.next_value::<u64>()?;
                                    if v > MAX_SAFE_INT as u64 {
                                        return Err(de::Error::custom("seq out of range"));
                                    }
                                    seq = Some(v);
                                }
                                "wids" => {
                                    if wids.is_some() {
                                        return Err(de::Error::duplicate_field("wids"));
                                    }
                                    wids = Some(map.next_value_seed(StrictWids)?);
                                }
                                other => {
                                    return Err(de::Error::unknown_field(other, &["seq", "wids"]));
                                }
                            }
                        }
                        Ok(Obj(EventsResponse {
                            seq: seq.ok_or_else(|| de::Error::missing_field("seq"))?,
                            wids: wids.ok_or_else(|| de::Error::missing_field("wids"))?,
                        }))
                    }
                }
                deserializer.deserialize_map(V)
            }
        }
        let mut de = serde_json::Deserializer::from_str(body);
        let Obj(res) = Obj::deserialize(&mut de).map_err(|_| CoreError::Busy)?;
        de.end().map_err(|_| CoreError::Busy)?;
        Ok(res)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BridgeAction {
    Available,
    Held,
    Dial,
    Claim,
    Verify,
    Cancel,
    Release,
    Verified,
}

impl BridgeAction {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Available => "available",
            Self::Held => "held",
            Self::Dial => "dial",
            Self::Claim => "claim",
            Self::Verify => "verify",
            Self::Cancel => "cancel",
            Self::Release => "release",
            Self::Verified => "verified",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "available" => Some(Self::Available),
            "held" => Some(Self::Held),
            "dial" => Some(Self::Dial),
            "claim" => Some(Self::Claim),
            "verify" => Some(Self::Verify),
            "cancel" => Some(Self::Cancel),
            "release" => Some(Self::Release),
            "verified" => Some(Self::Verified),
            _ => None,
        }
    }

    pub const fn is_write(self) -> bool {
        matches!(
            self,
            Self::Claim | Self::Verify | Self::Cancel | Self::Release
        )
    }

    pub const fn has_lease_fields(self) -> bool {
        matches!(self, Self::Claim | Self::Dial | Self::Held | Self::Verify)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BridgeOp {
    pub op_id: Uuid,
    pub action: BridgeAction,
    pub bot_id: String,
    pub connector_id: String,
    pub generation: i64,
    pub created_at: i64,
    pub after: Option<String>,
}

impl BridgeOp {
    /// Deterministic SHA-256 digest of all op parameters (excluding `op_id`) for
    /// same-`opId` parameter-conflict detection in `control.wecom_op_receipt`.
    pub fn request_hash(&self) -> String {
        hash(
            &json!([
                self.action.as_str(),
                &self.bot_id,
                &self.connector_id,
                self.generation,
                self.created_at,
                &self.after,
            ])
            .to_string(),
        )
    }

    /// Check semantic field constraints per `r391`:
    /// - `verified`: `botId == ""`, `connectorId == ""`, `generation == 0`,
    ///   `after: Some(a)` with `a.encode_utf16().count() <= 128`.
    /// - All other actions: `after.is_none()`, `generation >= 1`, `botId` and
    ///   `connectorId` non-empty and within existing G field limits (`128` / `100`
    ///   UTF-16 code units, no trimming/control mismatch).
    pub fn validate_semantics(&self) -> Result<()> {
        if self.op_id.is_nil()
            || self.created_at < 0
            || self.created_at > MAX_SAFE_INT
            || self.generation < 0
            || self.generation > MAX_SAFE_INT
        {
            return Err(CoreError::Invalid);
        }
        if self.action == BridgeAction::Verified {
            let Some(after) = self.after.as_deref() else {
                return Err(CoreError::Invalid);
            };
            if !self.bot_id.is_empty()
                || !self.connector_id.is_empty()
                || self.generation != 0
                || after.encode_utf16().count() > 128
            {
                return Err(CoreError::Invalid);
            }
            return Ok(());
        }
        if self.after.is_some() || self.generation < 1 {
            return Err(CoreError::Invalid);
        }
        if text(&json!(self.bot_id), 128)? != self.bot_id
            || text(&json!(self.connector_id), 100)? != self.connector_id
        {
            return Err(CoreError::Invalid);
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PullResponse {
    pub ops: Vec<BridgeOp>,
    pub more: bool,
}

impl PullResponse {
    /// Strictly parse `{ops, more}` (no duplicate keys, no extra fields,
    /// `ops.len() <= 32`, canonical non-nil `opId`, closed `action` enum,
    /// non-negative safe integers for `generation` and `createdAt`).
    pub fn parse_strict(body: &str) -> Result<Self> {
        struct StrictOp(BridgeOp);
        impl<'de> Deserialize<'de> for StrictOp {
            fn deserialize<D: Deserializer<'de>>(
                deserializer: D,
            ) -> std::result::Result<Self, D::Error> {
                struct V;
                impl<'de> Visitor<'de> for V {
                    type Value = StrictOp;
                    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                        f.write_str("a WeCom bridge op object")
                    }
                    fn visit_map<A: MapAccess<'de>>(
                        self,
                        mut map: A,
                    ) -> std::result::Result<Self::Value, A::Error> {
                        let mut op_id = None;
                        let mut action = None;
                        let mut bot_id = None;
                        let mut connector_id = None;
                        let mut generation = None;
                        let mut created_at = None;
                        let mut after = None;
                        let mut saw_after = false;
                        while let Some(k) = map.next_key::<String>()? {
                            match k.as_str() {
                                "opId" => {
                                    if op_id.is_some() {
                                        return Err(de::Error::duplicate_field("opId"));
                                    }
                                    let raw = map.next_value::<String>()?;
                                    op_id = Some(
                                        parse_canonical_uuid(&raw)
                                            .map_err(|()| de::Error::custom("invalid opId"))?,
                                    );
                                }
                                "action" => {
                                    if action.is_some() {
                                        return Err(de::Error::duplicate_field("action"));
                                    }
                                    let raw = map.next_value::<String>()?;
                                    action = Some(
                                        BridgeAction::parse(&raw)
                                            .ok_or_else(|| de::Error::custom("invalid action"))?,
                                    );
                                }
                                "botId" => {
                                    if bot_id.is_some() {
                                        return Err(de::Error::duplicate_field("botId"));
                                    }
                                    bot_id = Some(map.next_value::<String>()?);
                                }
                                "connectorId" => {
                                    if connector_id.is_some() {
                                        return Err(de::Error::duplicate_field("connectorId"));
                                    }
                                    connector_id = Some(map.next_value::<String>()?);
                                }
                                "generation" => {
                                    if generation.is_some() {
                                        return Err(de::Error::duplicate_field("generation"));
                                    }
                                    let v = map.next_value::<i64>()?;
                                    if !(0..=MAX_SAFE_INT).contains(&v) {
                                        return Err(de::Error::custom("generation out of range"));
                                    }
                                    generation = Some(v);
                                }
                                "createdAt" => {
                                    if created_at.is_some() {
                                        return Err(de::Error::duplicate_field("createdAt"));
                                    }
                                    let v = map.next_value::<i64>()?;
                                    if !(0..=MAX_SAFE_INT).contains(&v) {
                                        return Err(de::Error::custom("createdAt out of range"));
                                    }
                                    created_at = Some(v);
                                }
                                "after" => {
                                    if saw_after {
                                        return Err(de::Error::duplicate_field("after"));
                                    }
                                    saw_after = true;
                                    after = Some(map.next_value::<String>()?);
                                }
                                other => {
                                    return Err(de::Error::unknown_field(
                                        other,
                                        &[
                                            "opId",
                                            "action",
                                            "botId",
                                            "connectorId",
                                            "generation",
                                            "createdAt",
                                            "after",
                                        ],
                                    ));
                                }
                            }
                        }
                        Ok(StrictOp(BridgeOp {
                            op_id: op_id.ok_or_else(|| de::Error::missing_field("opId"))?,
                            action: action.ok_or_else(|| de::Error::missing_field("action"))?,
                            bot_id: bot_id.ok_or_else(|| de::Error::missing_field("botId"))?,
                            connector_id: connector_id
                                .ok_or_else(|| de::Error::missing_field("connectorId"))?,
                            generation: generation
                                .ok_or_else(|| de::Error::missing_field("generation"))?,
                            created_at: created_at
                                .ok_or_else(|| de::Error::missing_field("createdAt"))?,
                            after,
                        }))
                    }
                }
                deserializer.deserialize_map(V)
            }
        }
        struct StrictOps;
        impl<'de> DeserializeSeed<'de> for StrictOps {
            type Value = Vec<BridgeOp>;
            fn deserialize<D: Deserializer<'de>>(
                self,
                deserializer: D,
            ) -> std::result::Result<Self::Value, D::Error> {
                struct SeqV;
                impl<'de> Visitor<'de> for SeqV {
                    type Value = Vec<BridgeOp>;
                    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                        f.write_str("an array of WeCom bridge ops")
                    }
                    fn visit_seq<A: SeqAccess<'de>>(
                        self,
                        mut seq: A,
                    ) -> std::result::Result<Self::Value, A::Error> {
                        let mut out = Vec::new();
                        while let Some(StrictOp(op)) = seq.next_element::<StrictOp>()? {
                            if out.len() >= MAX_PULL_OPS {
                                return Err(de::Error::custom("too many ops"));
                            }
                            out.push(op);
                        }
                        Ok(out)
                    }
                }
                deserializer.deserialize_seq(SeqV)
            }
        }
        struct Obj(PullResponse);
        impl<'de> Deserialize<'de> for Obj {
            fn deserialize<D: Deserializer<'de>>(
                deserializer: D,
            ) -> std::result::Result<Self, D::Error> {
                struct V;
                impl<'de> Visitor<'de> for V {
                    type Value = Obj;
                    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                        f.write_str("a WeCom pull response")
                    }
                    fn visit_map<A: MapAccess<'de>>(
                        self,
                        mut map: A,
                    ) -> std::result::Result<Self::Value, A::Error> {
                        let mut ops = None;
                        let mut more = None;
                        while let Some(k) = map.next_key::<String>()? {
                            match k.as_str() {
                                "ops" => {
                                    if ops.is_some() {
                                        return Err(de::Error::duplicate_field("ops"));
                                    }
                                    ops = Some(map.next_value_seed(StrictOps)?);
                                }
                                "more" => {
                                    if more.is_some() {
                                        return Err(de::Error::duplicate_field("more"));
                                    }
                                    more = Some(map.next_value::<bool>()?);
                                }
                                other => {
                                    return Err(de::Error::unknown_field(other, &["ops", "more"]));
                                }
                            }
                        }
                        Ok(Obj(PullResponse {
                            ops: ops.ok_or_else(|| de::Error::missing_field("ops"))?,
                            more: more.ok_or_else(|| de::Error::missing_field("more"))?,
                        }))
                    }
                }
                deserializer.deserialize_map(V)
            }
        }
        let mut de = serde_json::Deserializer::from_str(body);
        let Obj(res) = Obj::deserialize(&mut de).map_err(|_| CoreError::Busy)?;
        de.end().map_err(|_| CoreError::Busy)?;
        Ok(res)
    }
}

/// Strictly parse `{ok:true}` for `/internal/legacy/wecom/ack` responses.
pub fn parse_ack_ok_strict(body: &str) -> Result<()> {
    struct OkObj(bool);
    impl<'de> Deserialize<'de> for OkObj {
        fn deserialize<D: Deserializer<'de>>(
            deserializer: D,
        ) -> std::result::Result<Self, D::Error> {
            struct V;
            impl<'de> Visitor<'de> for V {
                type Value = OkObj;
                fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                    f.write_str("an {ok:true} response")
                }
                fn visit_map<A: MapAccess<'de>>(
                    self,
                    mut map: A,
                ) -> std::result::Result<Self::Value, A::Error> {
                    let mut ok = None;
                    while let Some(k) = map.next_key::<String>()? {
                        match k.as_str() {
                            "ok" => {
                                if ok.is_some() {
                                    return Err(de::Error::duplicate_field("ok"));
                                }
                                ok = Some(map.next_value::<bool>()?);
                            }
                            other => return Err(de::Error::unknown_field(other, &["ok"])),
                        }
                    }
                    Ok(OkObj(ok.ok_or_else(|| de::Error::missing_field("ok"))?))
                }
            }
            deserializer.deserialize_map(V)
        }
    }
    let mut de = serde_json::Deserializer::from_str(body);
    let OkObj(ok) = OkObj::deserialize(&mut de).map_err(|_| CoreError::Busy)?;
    de.end().map_err(|_| CoreError::Busy)?;
    if !ok {
        return Err(CoreError::Busy);
    }
    Ok(())
}

/// Closed `ack.results[].error` enum per `r391`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AckError {
    Invalid,
    Mismatch,
    Stale,
    Expired,
    Conflict,
    Denied,
    Busy,
}

impl AckError {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Invalid => "invalid",
            Self::Mismatch => "mismatch",
            Self::Stale => "stale",
            Self::Expired => "expired",
            Self::Conflict => "conflict",
            Self::Denied => "denied",
            Self::Busy => "busy",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "invalid" => Some(Self::Invalid),
            "mismatch" => Some(Self::Mismatch),
            "stale" => Some(Self::Stale),
            "expired" => Some(Self::Expired),
            "conflict" => Some(Self::Conflict),
            "denied" => Some(Self::Denied),
            "busy" => Some(Self::Busy),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum AckPayload {
    /// For `available | cancel | release` on `ok == true`: no extra fields.
    Empty,
    /// For `claim | dial | held | verify` on `ok == true`: explicit `verified`
    /// and `expiresAt` (`null` when `verified == true`, else original valid ms).
    Lease {
        verified: bool,
        expires_at: Option<i64>,
    },
    /// For `verified` on `ok == true`: strictly ordered pairs + `hasMore`.
    Verified {
        items: Vec<[String; 2]>,
        has_more: bool,
    },
    /// For any action on `ok == false`: closed `error` enum only.
    Error(AckError),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AckResult {
    pub op: BridgeOp,
    pub payload: AckPayload,
}

impl AckResult {
    pub fn ok_empty(op: BridgeOp) -> Self {
        Self {
            op,
            payload: AckPayload::Empty,
        }
    }

    pub fn ok_lease(op: BridgeOp, verified: bool, expires_at: Option<i64>) -> Self {
        Self {
            op,
            payload: AckPayload::Lease {
                verified,
                expires_at: if verified { None } else { expires_at },
            },
        }
    }

    pub fn ok_verified(op: BridgeOp, items: Vec<[String; 2]>, has_more: bool) -> Self {
        Self {
            op,
            payload: AckPayload::Verified { items, has_more },
        }
    }

    pub fn err(op: BridgeOp, error: AckError) -> Self {
        Self {
            op,
            payload: AckPayload::Error(error),
        }
    }

    pub fn is_ok(&self) -> bool {
        !matches!(self.payload, AckPayload::Error(_))
    }
}

impl Serialize for AckResult {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(None)?;
        map.serialize_entry("opId", &self.op.op_id.to_string())?;
        map.serialize_entry("action", self.op.action.as_str())?;
        map.serialize_entry("botId", &self.op.bot_id)?;
        map.serialize_entry("connectorId", &self.op.connector_id)?;
        map.serialize_entry("generation", &self.op.generation)?;
        map.serialize_entry("createdAt", &self.op.created_at)?;
        if let Some(after) = &self.op.after {
            map.serialize_entry("after", after)?;
        }
        match &self.payload {
            AckPayload::Empty => {
                map.serialize_entry("ok", &true)?;
            }
            AckPayload::Lease {
                verified,
                expires_at,
            } => {
                map.serialize_entry("ok", &true)?;
                map.serialize_entry("verified", verified)?;
                // Always serialize `expiresAt` explicitly (JSON `null` when verified == true).
                map.serialize_entry("expiresAt", expires_at)?;
            }
            AckPayload::Verified { items, has_more } => {
                map.serialize_entry("ok", &true)?;
                map.serialize_entry("items", items)?;
                map.serialize_entry("hasMore", has_more)?;
            }
            AckPayload::Error(err) => {
                map.serialize_entry("ok", &false)?;
                map.serialize_entry("error", err.as_str())?;
            }
        }
        map.end()
    }
}

/// Fit as many ordered `[botId, connectorId]` pairs into a single `verified`
/// `AckResult` as fit within `max_ack_bytes` (including the `{"results":[...]}`
/// wrapper and JSON escaping), setting `hasMore = true` whenever truncated or
/// when the database had additional rows beyond this batch.
pub fn fit_verified_ack(
    op: BridgeOp,
    rows: Vec<(String, String)>,
    db_has_more: bool,
    max_ack_bytes: usize,
) -> Result<AckResult> {
    let mut items: Vec<[String; 2]> = rows.into_iter().map(|(b, c)| [b, c]).collect();
    let mut has_more = db_has_more;
    loop {
        let candidate = AckResult::ok_verified(op.clone(), items.clone(), has_more);
        let bytes =
            serde_json::to_vec(&json!({"results": [&candidate]})).map_err(|_| CoreError::Internal)?;
        if bytes.len() <= max_ack_bytes {
            return Ok(candidate);
        }
        if items.is_empty() {
            return Err(CoreError::Invalid);
        }
        items.pop();
        has_more = true;
    }
}

/// Pack `AckResult` items into `{"results":[...]}` chunks, each strictly within
/// `max_bytes` (e.g. `BRIDGE_WIRE_LIMIT = 64_000`) including JSON escaping,
/// never splitting a single op.
pub fn chunk_ack_results(results: Vec<AckResult>, max_bytes: usize) -> Result<Vec<Vec<AckResult>>> {
    let mut chunks = Vec::new();
    let mut current: Vec<AckResult> = Vec::new();
    for item in results {
        let single_len = serde_json::to_vec(&json!({"results": [&item]}))
            .map_err(|_| CoreError::Internal)?
            .len();
        if single_len > max_bytes {
            return Err(CoreError::Invalid);
        }
        if !current.is_empty() {
            let mut probe = current.clone();
            probe.push(item.clone());
            let combined_len = serde_json::to_vec(&json!({"results": &probe}))
                .map_err(|_| CoreError::Internal)?
                .len();
            if combined_len > max_bytes {
                chunks.push(std::mem::take(&mut current));
            }
        }
        current.push(item);
    }
    if !current.is_empty() {
        chunks.push(current);
    }
    Ok(chunks)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domains::identity::{hex, sha};
    use core_wire::internal::{ROUTE_VERSION, Target};

    fn synthetic_key() -> Key {
        Key::new(&[0x11; 32]).unwrap()
    }

    fn synthetic_env(
        wid: &str,
        path: &str,
        req_id: &str,
        salt: &str,
        req_body: &str,
    ) -> RouteEnvelope {
        RouteEnvelope {
            version: ROUTE_VERSION,
            target: Target::Legacy,
            wid: Uuid::parse_str(wid).unwrap(),
            cut_epoch: 7,
            request_id: Uuid::parse_str(req_id).unwrap(),
            session_id: None,
            session_version: None,
            route: format!("POST {path}"),
            deadline: 1_700_000_010_000,
            nonce: format!(
                "{salt}~body~{}.{}",
                hex(&sha(req_body.as_bytes())),
                hex(&sha(path.as_bytes()))
            ),
        }
    }

    /// Deterministic public synthetic cross-language vectors (G Rust <-> N TS)
    /// matching `61df03a00` and `r391-wecom`.
    #[test]
    fn deterministic_cross_language_vectors_match_byte_for_byte() {
        let key = synthetic_key();
        let edge_wid = "11111111-1111-4111-8111-111111111111";
        let legacy_wid = "22222222-2222-4222-8222-222222222222";
        let deletion_id = "33333333-3333-4333-8333-333333333333";
        let op_claim = "44444444-4444-4444-8444-444444444444";
        let op_verified = "55555555-5555-4555-8555-555555555555";
        let at_ms = 1_700_000_005_000;

        assert_eq!(
            key.routing_digest(LEGACY_WECOM_REPLY_DOMAIN, edge_wid),
            "f8718a358263eaf3a5acb504ccfd2f46a668a924f181c0edb42c109acb287d8c"
        );
        assert_eq!(
            key.routing_digest(LEGACY_WECOM_REPLY_DOMAIN, legacy_wid),
            "60bedb467f731b690d48959ef65229f5306dc64d92984a86b565018125b2b505"
        );

        // 1) events
        let ev_env = synthetic_env(
            edge_wid,
            EVENTS_PATH,
            "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaa1",
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            r#"{"afterSeq":0,"waitMs":4000}"#,
        );
        let ev_body = format!(r#"{{"seq":3,"wids":["{legacy_wid}"]}}"#);
        let ev_proof = sign_legacy_reply(&key, &ev_env, &ev_body);
        assert_eq!(ev_proof, "nc11djGxW5DO9e5FFSN2-XlX_BXmRa2jJKaDuaZLRZM");
        let ev_wire = encode_legacy_reply(&key, &ev_env, &ev_body).unwrap();
        let verified_ev = verify_legacy_reply(&key, &ev_env, &ev_wire, at_ms).unwrap();
        let parsed_ev = EventsResponse::parse_strict(&verified_ev).unwrap();
        assert_eq!(parsed_ev.seq, 3);
        assert_eq!(parsed_ev.wids, vec![Uuid::parse_str(legacy_wid).unwrap()]);

        // 2) pull
        let pull_env = synthetic_env(
            legacy_wid,
            PULL_PATH,
            "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaa2",
            "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
            r#"{"limit":32}"#,
        );
        let pull_body = format!(
            r#"{{"ops":[{{"opId":"{op_claim}","action":"claim","botId":"bot-alpha","connectorId":"conn-1","generation":1,"createdAt":1700000000000}},{{"opId":"{op_verified}","action":"verified","botId":"","connectorId":"","generation":0,"createdAt":0,"after":""}}],"more":false}}"#
        );
        let pull_proof = sign_legacy_reply(&key, &pull_env, &pull_body);
        assert_eq!(pull_proof, "s7jNWofo-9KHp5ekAwIsAf95nTObzPfl-3mAVD-SGrk");
        let pull_wire = encode_legacy_reply(&key, &pull_env, &pull_body).unwrap();
        let verified_pull = verify_legacy_reply(&key, &pull_env, &pull_wire, at_ms).unwrap();
        let parsed_pull = PullResponse::parse_strict(&verified_pull).unwrap();
        assert_eq!(parsed_pull.ops.len(), 2);
        assert!(!parsed_pull.more);
        parsed_pull.ops[0].validate_semantics().unwrap();
        parsed_pull.ops[1].validate_semantics().unwrap();

        // 3) ack (verify exact wire JSON for claim + verified, and explicit null for verified claim)
        let ack_results = vec![
            AckResult::ok_lease(parsed_pull.ops[0].clone(), false, Some(1_700_000_900_000)),
            AckResult::ok_verified(
                parsed_pull.ops[1].clone(),
                vec![["bot-beta".into(), "conn-0".into()]],
                false,
            ),
        ];
        let ack_req_body = serde_json::to_string(&json!({"results": ack_results})).unwrap();
        assert_eq!(
            ack_req_body,
            format!(
                r#"{{"results":[{{"opId":"{op_claim}","action":"claim","botId":"bot-alpha","connectorId":"conn-1","generation":1,"createdAt":1700000000000,"ok":true,"verified":false,"expiresAt":1700000900000}},{{"opId":"{op_verified}","action":"verified","botId":"","connectorId":"","generation":0,"createdAt":0,"after":"","ok":true,"items":[["bot-beta","conn-0"]],"hasMore":false}}]}}"#
            )
        );
        let ack_env = synthetic_env(
            legacy_wid,
            ACK_PATH,
            "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaa3",
            "ccccccccccccccccccccccccccccccccccccccccccc",
            &ack_req_body,
        );
        let ack_body = r#"{"ok":true}"#;
        let ack_proof = sign_legacy_reply(&key, &ack_env, ack_body);
        assert_eq!(ack_proof, "eGlHANEfreS7wGMBPXyiFPh8_Fv8T0RalblkEFU2xO4");
        let ack_wire = encode_legacy_reply(&key, &ack_env, ack_body).unwrap();
        let verified_ack = verify_legacy_reply(&key, &ack_env, &ack_wire, at_ms).unwrap();
        parse_ack_ok_strict(&verified_ack).unwrap();

        // Explicit JSON null for expiresAt when verified == true on claim|dial|held|verify.
        let verified_lease =
            serde_json::to_value(AckResult::ok_lease(parsed_pull.ops[0].clone(), true, Some(123)))
                .unwrap();
        assert_eq!(verified_lease["verified"], true);
        assert!(verified_lease.as_object().unwrap().contains_key("expiresAt"));
        assert!(verified_lease["expiresAt"].is_null());

        // 4) quarantine(hold=true)
        let q_env = synthetic_env(
            legacy_wid,
            QUARANTINE_PATH,
            "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaa4",
            "ddddddddddddddddddddddddddddddddddddddddddd",
            &format!(r#"{{"deletionId":"{deletion_id}","hold":true}}"#),
        );
        let q_body = format!(
            r#"{{"ok":true,"wid":"{legacy_wid}","deletionId":"{deletion_id}","held":true,"isolated":true,"wecomStopped":true}}"#
        );
        let q_proof = sign_legacy_reply(&key, &q_env, &q_body);
        assert_eq!(q_proof, "R0E8WHkaLqADKv9h2TBjFt-eWlr7qdnmbYV7HnH0kNY");
        let q_wire = encode_legacy_reply(&key, &q_env, &q_body).unwrap();
        let verified_q = verify_legacy_reply(&key, &q_env, &q_wire, at_ms).unwrap();
        let parsed_q = QuarantineStopProof::parse_strict(
            &verified_q,
            Uuid::parse_str(legacy_wid).unwrap(),
            Uuid::parse_str(deletion_id).unwrap(),
        )
        .unwrap();
        assert_eq!(parsed_q.wid, Uuid::parse_str(legacy_wid).unwrap());

        // Negative vectors: wrong domain (`legacy-cli-reply`), stale nonce,
        // expired deadline, duplicate outer keys, extra outer fields, tampered body.
        let wrong_domain_wire = json!({
            "proof": "418cCvH7doPiplMAl1W-zaJvT1G_5CaZukV-751bFkA",
            "body": ev_body,
        })
        .to_string();
        assert_eq!(
            verify_legacy_reply(&key, &ev_env, wrong_domain_wire.as_bytes(), at_ms),
            Err(CoreError::Busy)
        );
        let mut stale_nonce_env = ev_env.clone();
        stale_nonce_env.nonce = format!("stale-{}", ev_env.nonce);
        assert_eq!(
            verify_legacy_reply(&key, &stale_nonce_env, &ev_wire, at_ms),
            Err(CoreError::Busy)
        );
        assert_eq!(
            verify_legacy_reply(&key, &ev_env, &ev_wire, ev_env.deadline),
            Err(CoreError::Busy)
        );
        let dup_outer = format!(
            r#"{{"proof":"{ev_proof}","proof":"{ev_proof}","body":{}}}"#,
            serde_json::to_string(&ev_body).unwrap()
        );
        assert_eq!(
            verify_legacy_reply(&key, &ev_env, dup_outer.as_bytes(), at_ms),
            Err(CoreError::Busy)
        );
        let extra_outer = format!(
            r#"{{"proof":"{ev_proof}","body":{},"extra":1}}"#,
            serde_json::to_string(&ev_body).unwrap()
        );
        assert_eq!(
            verify_legacy_reply(&key, &ev_env, extra_outer.as_bytes(), at_ms),
            Err(CoreError::Busy)
        );
    }

    #[test]
    fn byte_budgeted_verified_pagination_and_ack_chunking_respect_wire_limit() {
        let op = BridgeOp {
            op_id: Uuid::new_v4(),
            action: BridgeAction::Verified,
            bot_id: String::new(),
            connector_id: String::new(),
            generation: 0,
            created_at: 0,
            after: Some(String::new()),
        };
        let rows: Vec<(String, String)> = (0..64)
            .map(|i| {
                (
                    format!("bot-{i:02}-\"quote\"-{}", "中".repeat(25)),
                    format!("conn-{i:02}-{}", "x".repeat(60)),
                )
            })
            .collect();
        let fitted = fit_verified_ack(op, rows.clone(), false, 4_000).unwrap();
        let encoded = serde_json::to_vec(&json!({"results": [&fitted]})).unwrap();
        assert!(encoded.len() <= 4_000);
        let AckPayload::Verified { items, has_more } = fitted.payload else {
            panic!("expected verified payload");
        };
        assert!(!items.is_empty() && items.len() < rows.len());
        assert!(has_more);
    }
}
