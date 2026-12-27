use super::*;
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use std::fs::{File, OpenOptions};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ChainRow {
    pub n: i64,
    pub body: String,
    pub checksum: String,
}

pub struct Journal {
    db: Connection,
    _lock: File,
    tip: String,
    root: std::path::PathBuf,
}
const START: &str = "first-cut/v1";
fn open(path: &Path, write: bool) -> Result<Connection> {
    let flags = if write {
        OpenFlags::SQLITE_OPEN_READ_WRITE
    } else {
        OpenFlags::SQLITE_OPEN_READ_ONLY
    };
    let db = Connection::open_with_flags(path, flags).map_err(|_| Failure::Journal)?;
    db.busy_timeout(std::time::Duration::from_secs(2))
        .map_err(|_| Failure::Journal)?;
    let settings = if write {
        "PRAGMA synchronous=FULL; PRAGMA fullfsync=ON; PRAGMA journal_mode=DELETE;"
    } else {
        "PRAGMA query_only=ON;"
    };
    db.execute_batch(settings).map_err(|_| Failure::Journal)?;
    Ok(db)
}
pub(crate) fn verify_chain(rows: &[ChainRow], expected_tip: &str) -> Result<(State, Vec<State>)> {
    if rows.is_empty() {
        return Err(Failure::Journal);
    }
    let mut tip = START.to_owned();
    let mut states = Vec::with_capacity(rows.len());
    for (expected, row) in (1i64..).zip(rows.iter()) {
        if row.n != expected || digest(format!("{tip}\n{}", row.body).as_bytes()) != row.checksum {
            return Err(Failure::Journal);
        }
        let parsed: State = serde_json::from_str(&row.body).map_err(|_| Failure::Journal)?;
        parsed.check_roster().map_err(|_| Failure::Journal)?;
        states.push(parsed);
        tip = row.checksum.clone();
    }
    if tip != expected_tip {
        return Err(Failure::Journal);
    }
    let final_state = states.last().cloned().ok_or(Failure::Journal)?;
    Ok((final_state, states))
}
fn load_chain(db: &Connection) -> Result<(State, String, Vec<ChainRow>)> {
    let mut stmt = db
        .prepare("SELECT n,body,checksum FROM changes ORDER BY n")
        .map_err(|_| Failure::Journal)?;
    let mut rows = stmt.query([]).map_err(|_| Failure::Journal)?;
    let mut tip = START.to_owned();
    let mut state = None;
    let mut chain = Vec::new();
    let mut expected = 1i64;
    while let Some(row) = rows.next().map_err(|_| Failure::Journal)? {
        let n: i64 = row.get(0).map_err(|_| Failure::Journal)?;
        let body: String = row.get(1).map_err(|_| Failure::Journal)?;
        let hash: String = row.get(2).map_err(|_| Failure::Journal)?;
        if n != expected || digest(format!("{tip}\n{body}").as_bytes()) != hash {
            return Err(Failure::Journal);
        }
        state = Some(serde_json::from_str(&body).map_err(|_| Failure::Journal)?);
        chain.push(ChainRow {
            n,
            body,
            checksum: hash.clone(),
        });
        tip = hash;
        expected += 1;
    }
    let state: State = state.ok_or(Failure::Journal)?;
    state.check_roster().map_err(|_| Failure::Journal)?;
    Ok((state, tip, chain))
}
fn load(db: &Connection) -> Result<(State, String)> {
    let (state, tip, _) = load_chain(db)?;
    Ok((state, tip))
}
impl Journal {
    fn locked(root: &Path, create: bool) -> Result<Self> {
        let path = root.join("handoff.db");
        let mut opts = OpenOptions::new();
        opts.read(true).write(true).create_new(create);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600).custom_flags(libc::O_NOFOLLOW);
        }
        if !create {
            files::private(&path, false)?;
            files::private(&root.join("switch.lock"), false)?;
        }
        let file = opts
            .open(root.join("switch.lock"))
            .map_err(|_| Failure::Journal)?;
        file.try_lock().map_err(|_| Failure::Locked)?;
        if create {
            opts.open(&path).map_err(|_| Failure::Journal)?;
        }
        let db = open(&path, true)?;
        Ok(Self {
            db,
            _lock: file,
            tip: START.to_owned(),
            root: root.to_owned(),
        })
    }
    pub(super) fn root(&self) -> &Path {
        &self.root
    }
    pub fn init(root: &Path, s: &State) -> Result<Self> {
        let mut j = Self::locked(root, true)?;
        j.db.execute_batch("CREATE TABLE changes(n INTEGER PRIMARY KEY,body TEXT NOT NULL,checksum TEXT NOT NULL UNIQUE) STRICT;")
            .map_err(|_|Failure::Journal)?;
        j.append(s)?;
        files::sync_dir(root).map_err(|_| Failure::Journal)?;
        Ok(j)
    }
    pub fn read(root: &Path) -> Result<State> {
        files::private(&root.join("handoff.db"), false)?;
        load(&open(&root.join("handoff.db"), false)?).map(|p| p.0)
    }
    pub fn export_chain(root: &Path) -> Result<(State, String, Vec<ChainRow>)> {
        files::private(&root.join("handoff.db"), false)?;
        load_chain(&open(&root.join("handoff.db"), false)?)
    }
    pub fn resume(root: &Path) -> Result<(Self, State)> {
        let mut j = Self::locked(root, false)?;
        let (s, tip) = load(&j.db)?;
        j.tip = tip;
        Ok((j, s))
    }
    pub fn append(&mut self, state: &State) -> Result<()> {
        #[cfg(test)]
        drill::point();
        let data = serde_json::to_string(state).map_err(|_| Failure::Journal)?;
        let hash = digest(format!("{}\n{data}", self.tip).as_bytes());
        let tx = self.db.transaction().map_err(|_| Failure::Journal)?;
        let tip: Option<String> = tx
            .query_row(
                "SELECT checksum FROM changes ORDER BY n DESC LIMIT 1",
                [],
                |r| r.get(0),
            )
            .optional()
            .map_err(|_| Failure::Journal)?;
        if tip.as_deref().unwrap_or(START) != self.tip {
            return Err(Failure::Stale);
        }
        tx.execute(
            "INSERT INTO changes(body,checksum) VALUES(?1,?2)",
            params![data, hash],
        )
        .map_err(|_| Failure::Journal)?;
        tx.commit().map_err(|_| Failure::Journal)?;
        self.tip = hash;
        #[cfg(test)]
        drill::point();
        Ok(())
    }
}
