use super::*;

const WORK: u32 = 70145;
const UID: u32 = 520;
const ROOT: &str = "/Users/Shared/nexbot-drill";
fn file(name: &str) -> String {
    Path::new(ROOT).join(name).to_str().unwrap().into()
}

struct Sample {
    rows: Vec<Row>,
    extra: BTreeSet<u32>,
    commands: String,
    descriptors: String,
    witness: Value,
}
impl Machine for Sample {
    fn targets(&self) -> mode::Targets {
        mode::Mode::Drill.targets()
    }
    fn local_health(&self) -> Result<()> {
        panic!("health must not start a business request")
    }
    fn run(&self, tool: &str, args: &[&str]) -> Result<(i32, String, String)> {
        assert!(args.contains(&"-p"));
        let out = match tool {
            "/bin/ps" => &self.commands,
            "/usr/sbin/lsof" => &self.descriptors,
            _ => panic!("unexpected tool"),
        };
        Ok((0, out.clone(), String::new()))
    }
}
impl Sample {
    fn tasks() -> Self {
        let mut rows = vec![Row {
            pid: WORK,
            parent: 1,
            group: WORK,
            uid: UID,
            program: file("current/bin/core-service"),
        }];
        let mut extra = BTreeSet::new();
        let mut commands = String::new();
        let mut descriptors = String::new();
        let mut witness = json!({"workspace_pid":WORK,"children":[]});
        for (pid, kind) in [
            (801, "chat"),
            (802, "maintenance"),
            (803, "pdf"),
            (804, "chat"),
        ] {
            let node = file(NODE);
            let argv = if kind == "pdf" {
                vec![node.clone(), HEAP.to_owned(), file(PDF)]
            } else {
                vec![node.clone(), file(PI)]
            };
            rows.push(Row {
                pid,
                parent: WORK,
                group: pid,
                uid: UID,
                program: node.clone(),
            });
            extra.insert(pid);
            commands += &format!(
                "{pid} {WORK} {pid} {UID} Sun Dec 27 12:03:05 2026 {}\n",
                argv.join(" ")
            );
            descriptors += &format!(
                "p{pid}\0R{WORK}\0u{UID}\0\nftxt\0tREG\0D0x100\0i9\0n{node}\0\nf1\0aw\0tPIPE\0d0x{pid}\0\nf2\0aw\0tPIPE\0d0x8{pid}\0\n"
            );
            witness["children"]
                .as_array_mut()
                .unwrap()
                .push(json!({"kind":kind,"pid":pid,"argv":argv}));
        }
        Self {
            rows,
            extra,
            commands,
            descriptors,
            witness,
        }
    }
    fn measured(&self) -> Result<Measured> {
        Parent {
            base: Path::new(ROOT),
            work: WORK,
            uid: UID,
            image: Node { dev: 256, ino: 9 },
        }
        .measure(self, &self.rows, &self.extra)
    }
}

#[test]
fn busy_gateway_can_only_accept_the_matching_live_w_snapshot() {
    let mut sample = Sample::tasks();
    sample.descriptors +=
        "f8\0au\0tIPv4\0PTCP\0n192.0.2.1:50443->198.51.100.2:443\0TST=ESTABLISHED\0\n";
    let before = sample.measured().unwrap();
    assert_eq!(sample.measured().unwrap(), before);
    let (q, s, roster, fences, mut response) = super::super::tests::sample();
    let obs = Observation {
        request: &q,
        runners: &before,
        s: &s,
        roster: &roster,
        fences,
        sent: 1800000000000,
    };
    let check = |v: &Value| {
        obs.verify(
            &serde_json::to_vec(v).unwrap(),
            1800000000030,
            Duration::from_millis(30),
        )
    };
    assert!(matches!(check(&response), Err(Failure::Uncertain)));
    response["workspace_children"] = sample.witness;
    check(&response).unwrap();
    response["workspace_children"]["children"]
        .as_array_mut()
        .unwrap()
        .swap(0, 1);
    check(&response).unwrap();
    for (pointer, wrong) in [
        ("/workspace_children", Value::Null),
        ("/workspace_children/workspace_pid", json!(70444)),
        ("/workspace_children/children/0/pid", json!(801)),
        ("/workspace_children/children/0/kind", json!("chat")),
        ("/workspace_children/children/2/kind", json!("chat")),
        (
            "/workspace_children/children/2/argv/1",
            json!("--max-old-space-size=512"),
        ),
        (
            "/workspace_children/children/2/argv",
            json!([format!("{} {HEAP}", file(NODE)), file(PDF)]),
        ),
        (
            "/workspace_children/children/0/argv/1",
            json!("other/index.ts"),
        ),
        ("/request_id", json!(Uuid::new_v4())),
        ("/workspace_fence/epoch", json!(999)),
        ("/release", json!(digest(b"other"))),
    ] {
        let mut changed = response.clone();
        *changed.pointer_mut(pointer).unwrap() = wrong;
        assert!(check(&changed).is_err(), "{pointer}");
    }
    let duplicate = response.to_string().replacen(
        "\"workspace_pid\":",
        "\"workspace_pid\":70145,\"workspace_pid\":",
        1,
    );
    assert!(
        obs.verify(duplicate.as_bytes(), 1800000000030, Duration::ZERO)
            .is_err()
    );
    response["workspace_children"]["children"]
        .as_array_mut()
        .unwrap()
        .pop();
    assert!(check(&response).is_err());
}

#[test]
fn lookalikes_wrong_parents_orphans_and_second_cores_are_not_children() {
    for wrong in [
        "node",
        "/tmp/node",
        "current/bin/core-service",
        "current/bin/core-edge",
    ] {
        let mut m = Sample::tasks();
        m.rows[1].program = if wrong.starts_with("current/") {
            file(wrong)
        } else {
            wrong.to_owned()
        };
        assert!(m.measured().is_err());
    }
    for change in 0..6 {
        let mut m = Sample::tasks();
        match change {
            0 => m.rows[1].parent = 1,
            1 => m.rows[1].parent = 802,
            2 => m.rows[1].uid += 1,
            3 => m.rows[1].group = WORK,
            4 => m.rows[0].pid += 1,
            _ => m.rows[0].uid += 1,
        }
        assert!(m.measured().is_err());
    }
    for (old, new) in [
        ("index.ts", "service.js"),
        ("index.ts", "index.ts --inspect"),
        ("256", "128"),
        ("70145", "1"),
        ("520", "521"),
    ] {
        let mut m = Sample::tasks();
        m.commands = m.commands.replacen(old, new, 1);
        assert!(m.measured().is_err());
    }
}

#[test]
fn replaced_node_or_pipe_and_unaccounted_sockets_or_writes_fail_closed() {
    for descriptor in [
        "f9\0au\0tIPv4\0PTCP\0n*:9101\0TST=LISTEN",
        "f9\0au\0tIPv6\0PTCP\0n[::1]:8001->[::1]:55432\0TST=ESTABLISHED",
        "f9\0au\0tunix\0n/tmp/another.sock",
        "f9\0aw\0tREG\0n/tmp/another.db",
        "f9\0au\0tREG\0n/tmp/file\nftxt",
        "f9\0au\0tunknown",
        "f9\0au",
    ] {
        let mut m = Sample::tasks();
        m.descriptors += descriptor;
        m.descriptors += "\0\n";
        assert!(m.measured().is_err());
    }
    for (old, new) in [
        ("i9", "i8"),
        ("D0x100", "D0x101"),
        ("R70145", "R1"),
        ("u520", "u501"),
        ("d0x801", "d0x0"),
    ] {
        let mut m = Sample::tasks();
        m.descriptors = m.descriptors.replacen(old, new, 1);
        assert!(m.measured().is_err());
    }
    let mut m = Sample::tasks();
    let before = m.measured().unwrap();
    m.descriptors = m.descriptors.replace("d0x801", "d0x120");
    assert_ne!(m.measured().unwrap(), before);
    let mut m = Sample::tasks();
    m.commands = m.commands.replacen("12:03:05", "12:03:06", 1);
    assert_ne!(m.measured().unwrap(), before);
}
