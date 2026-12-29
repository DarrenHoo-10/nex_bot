//! The executable and every argument boundary must match the original
//! ordinary launcher. The challenge cannot supply a PID, program or options
//! to the native reader without an independent launchd and listener match.
use super::*;

#[derive(Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Identity {
    pid: u32,
    uid: u32,
    started_us: u64,
    image: String,
    argc: usize,
    argv: String,
}

fn arguments(mode: mode::Mode, ops: &Operations, service: &Path) -> Result<Vec<String>> {
    let base = Path::new(mode.targets().base);
    let drill = mode == mode::Mode::Drill;
    let expected = if drill {
        base.join("node/bin/node")
    } else {
        PathBuf::from("/usr/local/bin/node")
    };
    if ops.node != expected
        || !service.is_absolute()
        || (drill
            && (service != base.join("node/core/service.js") || ops.data != base.join("source")))
    {
        return Err(Failure::Permission);
    }
    let path = |p: &Path| p.to_str().map(str::to_owned).ok_or(Failure::Permission);
    let mut v = vec![path(&expected)?, path(service)?, "start".into()];
    if drill {
        v.push(format!("--data-dir={}", path(&ops.data)?));
        v.push("--host=127.0.0.1".into());
        v.push(format!("--port={}", mode.targets().http));
        v.push("--headless".into());
    }
    v.push("--account-workspaces".into());
    Ok(v)
}

fn argv_digest(args: &[String]) -> String {
    let mut bytes = Vec::new();
    for item in args {
        bytes.extend_from_slice(item.as_bytes());
        bytes.push(0);
    }
    digest(&bytes)
}

fn verify(raw: &str, pid: u32, uid: u32, args: &[String]) -> Result<Identity> {
    let mut parser = serde_json::Deserializer::from_str(raw);
    let stamp: Identity = files::named(&mut parser).map_err(|_| Failure::Process)?;
    parser.end().map_err(|_| Failure::Process)?;
    if stamp.pid != pid
        || stamp.uid != uid
        || stamp.started_us == 0
        || stamp.image != digest(args[0].as_bytes())
        || stamp.argc != args.len()
        || stamp.argv != argv_digest(args)
    {
        return Err(Failure::SingleWriter);
    }
    Ok(stamp)
}

pub(super) fn check(
    machine: &dyn Machine,
    pid: u32,
    ops: &Operations,
    mode: mode::Mode,
    service: &Path,
) -> Result<Identity> {
    let args = arguments(mode, ops, service)?;
    let uid = ops.uid;
    let gui = format!("gui/{uid}/{}", ops.label);
    if pid <= 1
        || uid != 501
        || system::listeners(machine)? != Some(pid)
        || system::job(machine, &gui)? != Some(pid)
        || !system::processes(machine)?.iter().any(|p| {
            p.pid == pid && p.uid == uid && p.parent == 1 && Path::new(&p.program) == ops.node
        })
    {
        return Err(Failure::SingleWriter);
    }
    let (code, raw, err) = machine.run(
        "/usr/bin/python3",
        &[
            "-I",
            "-B",
            "-S",
            "-c",
            include_str!("identity.py"),
            &pid.to_string(),
            &uid.to_string(),
        ],
    )?;
    if code != 0 || !err.is_empty() || raw.len() > 512 {
        return Err(Failure::Process);
    }
    let stamp = verify(&raw, pid, uid, &args)?;
    if system::listeners(machine)? != Some(pid) || system::job(machine, &gui)? != Some(pid) {
        return Err(Failure::Stale);
    }
    Ok(stamp)
}

#[cfg(test)]
mod tests {
    use super::*;

    // An independent encoding of the argc-bounded block read by identity.py.
    fn stamp(args: &[String]) -> Value {
        let raw = args.join("\0") + "\0";
        json!({"image":digest(args[0].as_bytes()),"pid":70144,"uid":501,"started_us":1,
               "argc":args.len(),"argv":digest(raw.as_bytes())})
    }

    #[test]
    fn drill_accepts_only_the_rendered_launch_agent_argument_block() {
        let mode = mode::Mode::Drill;
        let plist = setup::profile::rendered_drill_node();
        let job = legacy_env::parse_xml_plist(plist.as_bytes()).unwrap();
        assert_eq!(job["Label"], mode.targets().node);
        let rendered: Vec<String> =
            serde_json::from_value(job["ProgramArguments"].clone()).unwrap();
        let base = Path::new(mode.targets().base);
        let mut ops: Operations =
            serde_json::from_str(include_str!("../../../../../ops/operations.example.json"))
                .unwrap();
        ops.node = base.join("node/bin/node");
        ops.data = base.join("source");
        let service = base.join("node/core/service.js");
        let args = arguments(mode, &ops, &service).unwrap();
        assert_eq!(args, rendered);
        assert_eq!(rendered.len(), 8);
        let check = |v: Value| verify(&v.to_string(), 70144, 501, &args);
        check(stamp(&rendered)).unwrap();

        // The previous order contains exactly the right options and is still invalid.
        let old = [0, 1, 2, 6, 3, 7, 4, 5].map(|i| rendered[i].clone());
        assert_eq!(check(stamp(&old)), Err(Failure::SingleWriter));
        for i in 0..rendered.len() {
            let mut missing = rendered.clone();
            missing.remove(i);
            assert!(check(stamp(&missing)).is_err());
            let mut extra = rendered.clone();
            extra.insert(i, rendered[i].clone());
            assert!(check(stamp(&extra)).is_err());
        }
        for (i, wrong) in [
            (0, "/usr/local/bin/node"),
            (1, "/other/core/service.js"),
            (3, "--data-dir=/other/source"),
            (5, "--port=8799"),
        ] {
            let mut changed = rendered.clone();
            changed[i] = wrong.into();
            assert!(check(stamp(&changed)).is_err());
        }
        let unterminated = rendered.join("\0");
        for raw in [
            unterminated.clone(),
            unterminated + "\0\0",
            rendered.join(" "),
        ] {
            let mut changed = stamp(&rendered);
            changed["argv"] = json!(digest(raw.as_bytes()));
            assert!(check(changed).is_err());
        }
        for (key, value) in [
            ("argc", json!(7)),
            ("uid", json!(0)),
            ("pid", json!(70145)),
            ("image", json!(digest(b"/other/node"))),
            ("started_us", json!(0)),
        ] {
            let mut changed = stamp(&rendered);
            changed[key] = value;
            assert!(check(changed).is_err());
        }
        assert!(arguments(mode, &ops, Path::new("core/service.js")).is_err());
        assert!(arguments(mode, &ops, Path::new("/other/core/service.js")).is_err());
        ops.data = base.join("other");
        assert!(arguments(mode, &ops, &service).is_err());
        ops.data = base.join("source");
        ops.node = "/usr/local/bin/node".into();
        assert!(arguments(mode, &ops, &service).is_err());
    }

    #[test]
    fn only_the_exact_ordinary_launcher_can_answer_the_return_gate() {
        let mut ops: Operations =
            serde_json::from_str(include_str!("../../../../../ops/operations.example.json"))
                .unwrap();
        ops.node = "/usr/local/bin/node".into();
        // Production runs the pinned launcher, not the Drill LaunchAgent.
        // Resolve a synthetic launcher through the ordinary grammar without
        // executing it or opening a real home directory.
        let mode = mode::Mode::Production;
        let plist = format!(
            r#"<plist version="1.0"><dict><key>Label</key><string>{}</string>
            <key>ProgramArguments</key><array><string>/usr/bin/python3</string>
            <string>/Users/Example User/nexbot/run-core.py</string></array></dict></plist>"#,
            mode.targets().node
        );
        let launcher = br#"import os,json,pathlib
root=pathlib.Path('/Users/Example User/nexbot')
env=os.environ.copy()
env.update(json.loads((root/'config/runtime-env.json').read_text()))
env['PATH']='/usr/bin:/bin'
os.chdir(root/'releases/fixed')
os.execve('/usr/local/bin/node',['/usr/local/bin/node',str(root/'releases/fixed/core/service.js'),'start','--account-workspaces'],env)
"#;
        let resolved = legacy_env::resolve(
            plist.as_bytes(),
            mode.targets().node,
            None,
            Path::new(mode.targets().base),
            false,
            |path| match path.to_str().unwrap() {
                "/Users/Example User/nexbot/run-core.py" => Ok(Zeroizing::new(launcher.to_vec())),
                "/Users/Example User/nexbot/config/runtime-env.json" => {
                    Ok(Zeroizing::new(b"{}".to_vec()))
                }
                _ => panic!("unexpected fixture path"),
            },
        )
        .unwrap();
        let service = resolved.launcher_service.as_deref().unwrap();
        let args = arguments(mode, &ops, service).unwrap();
        assert_eq!(
            args,
            [
                "/usr/local/bin/node",
                "/Users/Example User/nexbot/releases/fixed/core/service.js",
                "start",
                "--account-workspaces",
            ]
        );
        let check = |v: Value| verify(&v.to_string(), 70144, 501, &args);
        let correct = check(stamp(&args)).unwrap();
        let mut new = stamp(&args);
        new["started_us"] = json!(2);
        assert_ne!(check(new).unwrap(), correct);
        for (k, v) in [
            ("uid", json!(0)),
            ("pid", json!(1)),
            ("image", json!(digest(b"other"))),
            ("started_us", json!(0)),
            ("argc", json!(3)),
        ] {
            let mut changed = stamp(&args);
            changed[k] = v;
            assert!(check(changed).is_err());
        }
        let mut wrong = args.clone();
        wrong.insert(1, "/tmp/other.js".into());
        assert!(check(stamp(&wrong)).is_err());
        for option in ["--legacy-only", "--inspect", "--account-workspaces"] {
            let mut wrong = args.clone();
            wrong.push(option.into());
            assert!(check(stamp(&wrong)).is_err());
        }
        let mut shifted = args.clone();
        shifted[1] += " start";
        shifted.remove(2);
        assert_eq!(shifted.join(" "), args.join(" "));
        assert!(check(stamp(&shifted)).is_err());
        ops.node = "/tmp/node".into();
        assert!(arguments(mode::Mode::Production, &ops, service).is_err());
    }
}
