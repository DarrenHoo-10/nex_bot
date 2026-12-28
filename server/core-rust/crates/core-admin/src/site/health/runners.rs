//! Only a read-only Gateway measurement may reconcile a W child with its
//! live supervisor. Stop, capture and rollback still see every process.
use super::*;
use system::Row;

#[cfg(unix)]
mod images;
#[cfg(unix)]
pub(in crate::site) fn pin_inputs(root: &Path, s: &State, preflight: bool) -> Result<()> {
    images::pin(root, s, preflight).map(|_| ())
}
mod descriptors;

const NODE: &str = "node/bin/node";
const PI: &str = "current/server/core-rust/pi-runner/index.ts";
const PDF: &str = "current/server/core-rust/pi-runner/pdf.mjs";
const HEAP: &str = "--max-old-space-size=256";

#[derive(Deserialize, PartialEq, Eq, Debug, Clone, Copy)]
#[serde(rename_all = "snake_case")]
enum Kind {
    Chat,
    Maintenance,
    Pdf,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Child {
    pid: u32,
    kind: Kind,
    argv: Vec<String>,
}
#[derive(Deserialize)]
struct Entry(#[serde(deserialize_with = "files::named")] Child);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Witness {
    workspace_pid: u32,
    children: Vec<Entry>,
}
pub(super) fn present<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> std::result::Result<Option<Witness>, D::Error> {
    files::named(d).map(Some)
}

#[derive(PartialEq, Eq, Debug, Default)]
pub(super) struct Measured(BTreeMap<u32, ProcessIdentity>);
#[derive(PartialEq, Eq, Debug)]
struct ProcessIdentity {
    start: String,
    pipe: String,
    pdf: bool,
    argv: Vec<String>,
}
impl Measured {
    pub(super) fn reconcile(&self, workspace: Option<u32>, proof: Option<Witness>) -> Result<()> {
        let Some(w) = proof else {
            return if self.0.is_empty() {
                Ok(())
            } else {
                // OS evidence alone cannot distinguish a supervised
                // task from a lookalike. No proof, no positive health.
                Err(Failure::Uncertain)
            };
        };
        if Some(w.workspace_pid) != workspace
            || w.workspace_pid <= 1
            || self.0.is_empty()
            || w.children.len() != self.0.len()
        {
            return Err(Failure::SingleWriter);
        }
        let mut seen = BTreeSet::new();
        let (mut chat, mut maintenance, mut pdf) = (0, 0, 0);
        for Entry(c) in w.children {
            let observed = self.0.get(&c.pid).ok_or(Failure::SingleWriter)?;
            if !seen.insert(c.pid)
                || c.argv != observed.argv
                || observed.pdf != (c.kind == Kind::Pdf)
            {
                return Err(Failure::SingleWriter);
            }
            match c.kind {
                Kind::Chat => chat += 1,
                Kind::Maintenance => maintenance += 1,
                Kind::Pdf => pdf += 1,
            }
        }
        if chat > 2 || maintenance > 1 || pdf > 1 {
            return Err(Failure::SingleWriter);
        }
        Ok(())
    }
}

#[derive(Clone, Copy)]
struct Node {
    dev: u64,
    ino: u64,
}

struct Parent<'a> {
    base: &'a Path,
    work: u32,
    uid: u32,
    image: Node,
}
impl Parent<'_> {
    fn measure(&self, m: &dyn Machine, rows: &[Row], extra: &BTreeSet<u32>) -> Result<Measured> {
        let deny = Failure::SingleWriter;
        let find = |pid| {
            let mut it = rows.iter().filter(|r| r.pid == pid);
            let first = it.next().ok_or(deny)?;
            if it.next().is_some() || pid <= 1 || first.uid != self.uid {
                return Err(deny);
            }
            Ok(first)
        };
        let work = find(self.work)?;
        if self.uid == 0
            || Path::new(&work.program) != self.base.join("current/bin/core-service")
            || extra.len() > 4
            || extra.is_empty()
        {
            return Err(deny);
        }
        let node = self.base.join(NODE);
        for &pid in extra {
            let r = find(pid)?;
            if r.parent != self.work || r.group != pid || Path::new(&r.program) != node {
                return Err(deny);
            }
        }
        let list = extra
            .iter()
            .map(u32::to_string)
            .collect::<Vec<_>>()
            .join(",");
        // Only inspect the bounded direct children of this W. No environment
        // or arbitrary command is retained or sent to either service.
        let (code, lines, err) = m.run(
            "/bin/ps",
            &[
                "-ww",
                "-p",
                &list,
                "-o",
                "pid=,ppid=,pgid=,uid=,lstart=,command=",
            ],
        )?;
        if code != 0 || !err.is_empty() {
            return Err(Failure::Uncertain);
        }
        let path = |file| {
            self.base
                .join(file)
                .to_str()
                .map(str::to_owned)
                .ok_or(Failure::InvalidConfig)
        };
        let pi = vec![path(NODE)?, path(PI)?];
        let pdf = vec![path(NODE)?, HEAP.into(), path(PDF)?];
        let mut children = BTreeMap::new();
        for line in lines.lines() {
            let mut words = line.split_whitespace();
            let mut number = || words.next().and_then(|v| v.parse::<u32>().ok()).ok_or(deny);
            let pid = number()?;
            if !extra.contains(&pid)
                || number()? != self.work
                || number()? != pid
                || number()? != self.uid
            {
                return Err(deny);
            }
            let start = words.by_ref().take(5).collect::<Vec<_>>();
            if start.len() != 5 || start[3].len() != 8 || start[4].parse::<u32>().is_err() {
                return Err(deny);
            }
            let args = words.collect::<Vec<_>>();
            let is_pdf = args == pdf;
            if !is_pdf && args != pi {
                return Err(deny);
            }
            let argv = if is_pdf { pdf.clone() } else { pi.clone() };
            // ps joins arguments. Verify its entire tail here AND demand the
            // exact argv vector independently from the authenticated W.
            if !line.ends_with(&argv.join(" "))
                || children
                    .insert(
                        pid,
                        ProcessIdentity {
                            start: start.join(" "),
                            pipe: String::new(),
                            pdf: is_pdf,
                            argv,
                        },
                    )
                    .is_some()
            {
                return Err(deny);
            }
        }
        if children.len() != extra.len() {
            return Err(Failure::Uncertain);
        }
        let fds = system::lsof(m, &["-nP", "-a", "-R", "-p", &list, "-F0pRufatDdinPT"])?;
        descriptors::verify(&fds, self, &mut children)?;
        Ok(Measured(children))
    }
}

#[cfg(unix)]
pub(super) fn measure(
    session: &Session<'_>,
    work: Option<u32>,
    expected: &BTreeSet<u32>,
) -> Result<Measured> {
    let actual = session.live_services()?;
    if !expected.is_subset(&actual) {
        return Err(Failure::SingleWriter);
    }
    if actual == *expected {
        return Ok(Measured::default());
    }
    let work = work.ok_or(Failure::SingleWriter)?;
    let extra = actual
        .difference(expected)
        .copied()
        .collect::<BTreeSet<_>>();
    if extra.len() > 4 {
        return Err(Failure::SingleWriter);
    }
    let m = session.machine;
    let base = Path::new(session.site.mode.targets().base);
    let uid = m.probe_uid(&session.site.protection.workspace.user)?;
    let image = images::pin(&session.req.root, &session.req.state, false)?;
    let parent = Parent {
        base,
        work,
        uid,
        image,
    };
    parent.measure(m, &system::processes(m)?, &extra)
}

#[cfg(test)]
mod tests;
