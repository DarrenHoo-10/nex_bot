//! Parse lsof's NUL field mode. A filename containing a newline cannot
//! introduce a fictitious descriptor. Demand the running image's device and
//! inode and a stable per-process stdio pipe, not just an executable name.
use super::*;

const DENY: Failure = Failure::SingleWriter;
struct Fields<'a>(BTreeMap<char, &'a str>);
impl<'a> Fields<'a> {
    fn parse(line: &'a str) -> Result<Self> {
        let mut fields = BTreeMap::new();
        for field in line.split('\0') {
            let (tag, body) = field.split_at_checked(1).ok_or(DENY)?;
            let tag = tag.chars().next().ok_or(DENY)?;
            if tag == 'T' && !body.starts_with("ST=") {
                continue;
            }
            if fields.insert(tag, body).is_some() {
                return Err(DENY);
            }
        }
        Ok(Self(fields))
    }
    fn get(&self, key: char) -> Result<&'a str> {
        self.0
            .get(&key)
            .copied()
            .filter(|s| !s.is_empty())
            .ok_or(DENY)
    }
    fn id(&self, key: char) -> Result<u32> {
        self.get(key)?.parse().map_err(|_| DENY)
    }
}
fn hex(s: &str) -> Result<u64> {
    u64::from_str_radix(s.strip_prefix("0x").ok_or(DENY)?, 16).map_err(|_| DENY)
}
fn pipe(f: &Fields<'_>) -> Result<String> {
    let name = f
        .get('d')
        .or_else(|_| f.get('n')?.strip_prefix("->").ok_or(DENY))?;
    if hex(name)? == 0 {
        return Err(DENY);
    }
    Ok(name.to_owned())
}

fn connected(f: &Fields<'_>) -> Result<()> {
    // Pi can be streaming a model response. A listener, an unconnected
    // socket, a local database or a loopback service is never that stream.
    use std::net::{IpAddr, SocketAddr};
    if f.get('P')? != "TCP"
        || !matches!(
            f.get('T')?,
            "ST=ESTABLISHED" | "ST=SYN_SENT" | "ST=CLOSE_WAIT" | "ST=FIN_WAIT_1" | "ST=FIN_WAIT_2"
        )
    {
        return Err(DENY);
    }
    let (local, remote) = f.get('n')?.split_once("->").ok_or(DENY)?;
    let local = local.parse::<SocketAddr>().map_err(|_| DENY)?;
    let remote = remote.parse::<SocketAddr>().map_err(|_| DENY)?;
    let ip = remote.ip().to_canonical();
    if ip.is_loopback()
        || ip.is_unspecified()
        || ip == local.ip().to_canonical()
        || matches!(ip,IpAddr::V4(v) if v.is_link_local())
        || matches!(ip,IpAddr::V6(v) if v.is_unicast_link_local())
        || local.port() == 0
        || remote.port() == 0
    {
        return Err(DENY);
    }
    Ok(())
}

pub(super) fn verify(
    raw: &str,
    parent: &Parent<'_>,
    children: &mut BTreeMap<u32, ProcessIdentity>,
) -> Result<()> {
    let mut processes = BTreeSet::new();
    let mut executables = BTreeSet::new();
    let mut current = None;
    let node = parent.base.join(NODE);
    let mut fds = BTreeSet::new();
    let mut pipes = BTreeSet::new();
    for line in raw.strip_suffix("\0\n").ok_or(DENY)?.split("\0\n") {
        let f = Fields::parse(line)?;
        if line.starts_with('p') {
            let pid = f.id('p')?;
            if !children.contains_key(&pid)
                || !processes.insert(pid)
                || f.id('u')? != parent.uid
                || f.id('R')? != parent.work
            {
                return Err(DENY);
            }
            current = Some(pid);
            continue;
        }
        let pid = current.ok_or(DENY)?;
        let identity = children.get_mut(&pid).ok_or(DENY)?;
        let fd = f.get('f')?;
        let kind = f.get('t')?;
        if fd == "txt" && kind == "REG" && Path::new(f.get('n')?) == node {
            if hex(f.get('D')?)? != parent.image.dev
                || f.get('i')?.parse::<u64>().map_err(|_| DENY)? != parent.image.ino
            {
                return Err(DENY);
            }
            executables.insert(pid);
        }
        if let Ok(num) = fd.parse::<u32>() {
            if !fds.insert((pid, num)) {
                return Err(DENY);
            }
            if num == 1 {
                if kind != "PIPE" || !matches!(f.get('a')?, "w" | "u") {
                    return Err(DENY);
                }
                identity.pipe = pipe(&f)?;
                if !pipes.insert(identity.pipe.clone()) {
                    return Err(DENY);
                }
            }
        }
        match kind {
            "PIPE" | "KQUEUE" => (),
            "REG" | "DIR"
                if f.get('a') == Ok("r")
                    || (matches!(fd, "txt" | "mem" | "cwd" | "rtd")
                        && !matches!(f.get('a'), Ok("u" | "w"))) =>
            {
                ()
            }
            "CHR" if matches!(f.get('n')?, "/dev/null" | "/dev/urandom" | "/dev/random") => (),
            "IPv4" | "IPv6" if !identity.pdf => connected(&f)?,
            // In particular, no Unix listeners, PostgreSQL or service
            // sockets, writable regular files or unidentifiable descriptors.
            _ => return Err(DENY),
        }
    }
    if processes.len() != children.len()
        || executables != processes
        || children.values().any(|c| c.pipe.is_empty())
    {
        return Err(DENY);
    }
    Ok(())
}
