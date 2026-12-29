//! Upgrade only. This grant cannot authorize a Dictation user stream.
use crate::{
    CoreError, Result,
    domains::identity::{Key, Proof, envelope, hex, now, sha},
};
use core_wire::{
    health::digest,
    internal::{ROUTE_VERSION, RouteEnvelope, RouteTarget, Target},
};
use uuid::Uuid;

pub const PATH: &str = "/internal/cut-probe/dictation";
pub const PROTOCOL: &str = "nex-cut-dictation.v1";
pub const RUN: &str = "x-nex-cut-run";
#[derive(Clone)]
pub struct Scope {
    pub key: Key,
    pub cut: Uuid,
    pub epoch: u64,
    pub wid: Uuid,
    pub release: String,
}
impl Scope {
    fn target(&self) -> RouteTarget {
        RouteTarget {
            target: Target::Workspace,
            wid: self.wid,
        }
    }
    fn binding(&self, run: Uuid, challenge: &str) -> Result<String> {
        if self.cut.is_nil()
            || self.wid.is_nil()
            || run.is_nil()
            || self.epoch == 0
            || !digest(&self.release)
            || challenge.len() != 24
        {
            return Err(CoreError::Forbidden);
        }
        let bytes = serde_json::to_vec(&(
            PROTOCOL,
            self.cut,
            run,
            self.epoch,
            &self.release,
            challenge,
        ))
        .map_err(|_| CoreError::Invalid)?;
        Ok(format!("cut-dictation~{}", hex(&sha(&bytes))))
    }
    pub fn request(&self, run: Uuid, challenge: &str) -> Result<RouteEnvelope> {
        let mut e = envelope(
            self.target(),
            self.epoch,
            Uuid::new_v4(),
            None,
            format!("GET {PATH}"),
            PATH,
        )?;
        let (salt, h) = e.nonce.split_once('.').ok_or(CoreError::Internal)?;
        e.nonce = format!("{salt}~{}.{h}", self.binding(run, challenge)?);
        e.deadline = now() + 2000;
        Ok(e)
    }
    pub fn accept(&self, run: Uuid, challenge: &str, proof: &Proof) -> Result<RouteEnvelope> {
        let env: RouteEnvelope =
            serde_json::from_slice(proof.signed().raw).map_err(|_| CoreError::Forbidden)?;
        self.key
            .verify(proof.signed(), &env, self.target(), self.epoch, PATH)?;
        let (salt, _) = env.nonce.split_once('.').ok_or(CoreError::Forbidden)?;
        let (_, tag) = salt.split_once('~').ok_or(CoreError::Forbidden)?;
        if env.version != ROUTE_VERSION
            || env.request_id.is_nil()
            || env.session_id.is_some()
            || env.session_version.is_some()
            || env.route != format!("GET {PATH}")
            || env.deadline > now() + 2000
            || tag != self.binding(run, challenge)?
        {
            return Err(CoreError::Forbidden);
        }
        Ok(env)
    }
    fn receipt(mut e: RouteEnvelope) -> RouteEnvelope {
        e.route = format!("101 {PATH}");
        e
    }
    pub fn response(&self, e: &RouteEnvelope) -> Result<(String, String)> {
        Ok(self.key.sign(&Self::receipt(e.clone()))?.encode())
    }
    pub fn confirmed(&self, env: RouteEnvelope, proof: &Proof) -> Result<()> {
        let receipt = Self::receipt(env);
        self.key
            .verify(proof.signed(), &receipt, self.target(), self.epoch, PATH)?;
        if serde_json::to_vec(&receipt).map_err(|_| CoreError::Internal)? != proof.signed().raw {
            return Err(CoreError::Forbidden);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn site_dictation_binds_run_challenge_release_and_private_route() {
        let scope = Scope {
            key: Key::new(&[6; 32]).unwrap(),
            cut: Uuid::new_v4(),
            wid: Uuid::new_v4(),
            epoch: 3,
            release: "d".repeat(64),
        };
        let run = Uuid::new_v4();
        let nonce = "Y2xpZW50LWNoYWxsZW5nZQ==";
        let e = scope.request(run, nonce).unwrap();
        let p = scope.key.sign(&e).unwrap();
        scope.accept(run, nonce, &p).unwrap();
        assert!(scope.accept(Uuid::new_v4(), nonce, &p).is_err());
        assert!(scope.accept(run, "AAAAAAAAAAAAAAAAAAAAAA==", &p).is_err());
        let mut wrong = scope.clone();
        wrong.release = "a".repeat(64);
        assert!(wrong.accept(run, nonce, &p).is_err());
        assert!(scope.confirmed(e, &p).is_err());
    }
}
