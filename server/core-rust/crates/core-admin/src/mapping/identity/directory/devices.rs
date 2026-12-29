//! Frozen N-only device evidence. This code sees no cleartext ticket or
//! upstream credential. Desktop pairing and a phone login are distinct even
//! when a desktop has a session_id for display.
use super::*;

#[cfg(test)]
mod tests;

const MAX_VERSION: i64 = 9_007_199_254_740_991;
const PHONE_LIFETIME: i64 = 60_000;

pub(super) enum Origin {
    Desktop,
    Phone {
        login_id: String,
        session_digest: Vec<u8>,
        session_version: i64,
    },
}

pub(super) struct Device {
    pub digest: Vec<u8>,
    pub id: String,
    pub version: i64,
    pub generation: i64,
    pub issued: i64,
    pub expires: i64,
    pub origin: Origin,
}

impl Device {
    fn checked(self) -> Result<Self> {
        if !(1..=MAX_VERSION).contains(&self.version)
            || !(1..=MAX_VERSION).contains(&self.generation)
            || self.issued < 1
            || self.issued >= self.expires
            || matches!(self.origin, Origin::Phone { .. })
                && self.expires - self.issued > PHONE_LIFETIME
        {
            return Err(Error::Integrity);
        }
        Ok(self)
    }
}

fn label(id: &str) -> bool {
    !id.is_empty()
        && id.trim() == id
        && id.encode_utf16().count() <= 100
        && !id.chars().any(char::is_control)
}

fn digest(raw: String) -> Result<Vec<u8>> {
    if !raw
        .bytes()
        .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
    {
        return Err(Error::Integrity);
    }
    decode(&raw)
}

// Same SQLite read transaction as Index::collect. A revoked/expired login
// cannot provide a route, even if a ticket row outlives that login.
pub(super) fn collect(
    db: &Connection,
    at: i64,
    external: &str,
    mut emit: impl FnMut(Device) -> Result<()>,
) -> Result<()> {
    let mut q = db.prepare(
        "SELECT d.id,d.version,d.platform,d.session_id,d.workspace_id,d.owner_user_id,
            d.revoked_at,d.machine_id,c.generation,c.access_hash,c.issued_at,c.access_expires_at
         FROM devices d JOIN device_credentials c ON c.device_id=d.id
         WHERE d.status='bound' AND c.status='active' AND c.access_expires_at>?1
         ORDER BY d.id,c.access_hash",
    )?;
    let mut rows = q.query([at])?;
    let mut previous = None;
    while let Some(row) = rows.next()? {
        let id: String = row.get(0)?;
        let version: i64 = row.get(1)?;
        let generation: i64 = row.get(8)?;
        let issued: i64 = row.get(10)?;
        let expires: i64 = row.get(11)?;
        if !label(&id)
            || previous.as_ref() == Some(&id)
            || row.get::<_, String>(4)? != "personal"
            || row.get::<_, String>(5)? != "local-owner"
            || row.get::<_, Option<i64>>(6)?.is_some()
        {
            return Err(Error::Integrity);
        }
        previous = Some(id.clone());
        let origin = match row.get::<_, String>(2)?.as_str() {
            "windows" | "macos" | "linux" => Origin::Desktop,
            "android" => {
                let login_id: String = row.get(3)?;
                if !label(&login_id)
                    || login_id == "desktop-owner"
                    || row.get::<_, Option<String>>(7)?.is_some()
                {
                    return Err(Error::Integrity);
                }
                let mut login=db.prepare_cached(
                    "SELECT s.token_hash,s.version FROM user_sessions s
                     JOIN client_sessions c ON c.session_id=s.id
                     JOIN external_identities e ON e.id=s.external_identity_id AND e.user_id=s.user_id
                     WHERE s.id=?1 AND s.workspace_id='personal' AND s.user_id='local-owner'
                       AND s.protocol='native-v1' AND s.revocation_mode='native_status'
                       AND s.external_identity_id=?2 AND e.protocol=s.protocol
                       AND s.revoked_at IS NULL AND s.expires_at>?3 AND s.created_at<=?4 AND s.expires_at>?4
                       AND length(c.name)>0
                       AND NOT EXISTS(SELECT 1 FROM identity_revocations v WHERE v.session_id=s.id)
                       AND NOT EXISTS(SELECT 1 FROM stock_finance_sessions f WHERE f.session_id=s.id)")?;
                let mut matching = login.query(params![login_id, external, at, issued])?;
                let Some(s) = matching.next()? else {
                    continue;
                };
                let session_digest = digest(s.get(0)?)?;
                let session_version: i64 = s.get(1)?;
                if !(1..=MAX_VERSION).contains(&session_version) || matching.next()?.is_some() {
                    return Err(Error::Integrity);
                }
                Origin::Phone {
                    login_id,
                    session_digest,
                    session_version,
                }
            }
            _ => return Err(Error::Integrity),
        };
        emit(
            Device {
                digest: digest(row.get(9)?)?,
                id,
                version,
                generation,
                issued,
                expires,
                origin,
            }
            .checked()?,
        )?;
    }
    Ok(())
}

impl Index<'_> {
    pub(super) fn legacy_device(&mut self, wid: &str, device: Device) -> Result<()> {
        // This is the only handoff from the frozen source. Keep the original
        // routing version and lifetime. Never synthesize a runtime operation.
        let Device {
            digest,
            id,
            version,
            expires,
            origin,
            ..
        } = device;
        if let Origin::Phone {
            login_id,
            session_digest,
            session_version,
        } = origin
        {
            let exists:bool=self.stage.query_row(
                "SELECT EXISTS(SELECT 1 FROM routes r JOIN legacy l USING(kind,digest)
                   JOIN accounts a ON a.target_wid=r.target_wid AND a.issuer=l.issuer AND a.subject=l.subject
                   WHERE r.kind='session' AND r.target='N' AND r.target_wid=?1 AND r.digest=?2
                     AND l.session_id=?3 AND r.session_version=?4 AND r.route_version=a.version AND r.expires_at>?5)",
                params![wid,session_digest,login_id,session_version,self.at],|r|r.get(0))?;
            if !exists {
                return Err(Error::Integrity);
            }
        }
        self.stage
            .execute(
                "INSERT INTO routes VALUES('device',?,?,'N',?,0,?)",
                params![digest, wid, version, expires],
            )
            .map_err(|err| {
                if err.sqlite_error_code() == Some(rusqlite::ErrorCode::ConstraintViolation) {
                    Error::Integrity
                } else {
                    err.into()
                }
            })?;
        self.stage.execute(
            "INSERT INTO resources VALUES('device',?,?)",
            params![digest, id],
        )?;
        self.counts.resources += 1;
        Ok(())
    }
}
