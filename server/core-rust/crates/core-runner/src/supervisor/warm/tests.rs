use super::*;
use std::path::Path;
use tokio::io::AsyncWriteExt;

const FIXTURE: &str = r#"
const fs = require('node:fs');
const env = process.env;
const home = fs.realpathSync(process.cwd());
if (env.PATH || env.CORE_RUST_TEST_DATABASE_URL || env.CORE_PI_PRELOAD !== '1' ||
    ['HOME', 'USERPROFILE', 'TMP', 'TEMP', 'TMPDIR'].some(k => fs.realpathSync(env[k]) !== home))
    process.exit(1);
process.stderr.write('warning\n\x1ePI_');
process.stderr.write('LOADED\x1e');
process.stdin.once('data', data => {
  if (data.toString() !== 'claim') process.exit(2);
  process.stdout.write(home);
});
"#;

fn fixture(script: &str) -> Supervisor {
    let executable = std::env::split_paths(&std::env::var_os("PATH").unwrap())
        .map(|dir| dir.join(if cfg!(windows) { "node.exe" } else { "node" }))
        .find(|p| p.is_file())
        .unwrap();
    Supervisor {
        executable,
        arguments: vec!["-e".into(), script.into()],
        chat_slots: Arc::new(Semaphore::new(1)),
        maintenance_slots: Arc::new(Semaphore::new(1)),
        timeouts: Default::default(),
        reaper: Reaper::new().unwrap(),
        grace: Duration::from_millis(200),
        prewarm: None,
    }
}

async fn claim(pool: &PiPrewarm) -> Tree {
    timeout(LOAD + Duration::from_secs(2), async {
        loop {
            if let Some(tree) = pool.take().await {
                return tree;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap()
}

async fn consume(mut tree: Tree, supervisor: &Supervisor, capacity: &Semaphore) -> String {
    tree.activate(&supervisor.chat_slots).unwrap();
    assert_eq!(capacity.available_permits(), 1);
    assert_eq!(supervisor.chat_slots.available_permits(), 0);
    let child = tree.child().unwrap();
    let mut stdin = child.stdin().take().unwrap();
    stdin.write_all(b"claim").await.unwrap();
    drop(stdin);
    let mut home = String::new();
    timeout(
        Duration::from_secs(5),
        child.stdout().take().unwrap().read_to_string(&mut home),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(Path::new(&home).is_dir());
    assert!(tree.reap(Duration::from_secs(2)).await.unwrap().success());
    assert_eq!(supervisor.chat_slots.available_permits(), 1);
    assert!(!Path::new(&home).exists());
    home
}

#[tokio::test]
async fn single_use_no_input_before_claim_and_new_home_on_refill() {
    let supervisor = fixture(FIXTURE);
    let capacity = Arc::new(Semaphore::new(1));
    let pool = PiPrewarm::start(
        &supervisor,
        CancellationToken::new(),
        capacity.clone(),
        IDLE,
    );
    let tree = claim(&pool).await;
    assert_eq!(supervisor.chat_slots.available_permits(), 0);
    assert_eq!(supervisor.maintenance_slots.available_permits(), 1);
    assert_eq!(capacity.available_permits(), 0);
    assert!(pool.take().await.is_none());
    let first = consume(tree, &supervisor, &capacity).await;
    pool.refill_handle().request();
    let second = consume(claim(&pool).await, &supervisor, &capacity).await;
    assert_ne!(first, second);
    supervisor.reaper.shutdown().await;
}

async fn wait_for_capacity(capacity: &Semaphore, expected: usize) {
    timeout(Duration::from_secs(10), async {
        while capacity.available_permits() != expected {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn workspaces_share_only_capacity_and_stop_independently() {
    let a = fixture(FIXTURE);
    let b = fixture(FIXTURE);
    let capacity = Arc::new(Semaphore::new(1));
    let shutdown = CancellationToken::new();
    let pool = PiPrewarm::start(&a, shutdown.clone(), capacity.clone(), IDLE);
    wait_for_capacity(&capacity, 0).await;
    let other = PiPrewarm::start(&b, CancellationToken::new(), capacity.clone(), IDLE);
    assert!(other.take().await.is_none());
    assert!(
        b.reaper
            .workspace_children(core_domain::site::DRILL)
            .unwrap()
            .1
            .is_none()
    );
    shutdown.cancel();
    wait_for_capacity(&capacity, 1).await;
    assert!(pool.take().await.is_none());
    other.refill_handle().request();
    wait_for_capacity(&capacity, 0).await;
    timeout(Duration::from_secs(10), b.reaper.shutdown())
        .await
        .unwrap();
    assert_eq!(capacity.available_permits(), 1);
    assert_eq!(b.reaper.quarantined(), 0);
    a.reaper.shutdown().await;
}

#[tokio::test]
async fn idle_expiry_and_owner_drop_do_not_launch_replacements() {
    let supervisor = fixture(FIXTURE);
    let capacity = Arc::new(Semaphore::new(1));
    let pool = PiPrewarm::start(
        &supervisor,
        CancellationToken::new(),
        capacity.clone(),
        Duration::from_millis(150),
    );
    wait_for_capacity(&capacity, 0).await;
    wait_for_capacity(&capacity, 1).await;
    assert!(pool.take().await.is_none());
    pool.refill_handle().request();
    wait_for_capacity(&capacity, 0).await;
    drop(pool);
    wait_for_capacity(&capacity, 1).await;
    supervisor.reaper.shutdown().await;
}

#[tokio::test]
async fn unsolicited_stdout_and_early_exit_back_off() {
    for script in [
        "process.stdout.write('bad'); process.stdin.resume()",
        "process.exit(3)",
    ] {
        let supervisor = fixture(script);
        let capacity = Arc::new(Semaphore::new(1));
        let pool = PiPrewarm::start(
            &supervisor,
            CancellationToken::new(),
            capacity.clone(),
            IDLE,
        );
        wait_for_capacity(&capacity, 0).await;
        wait_for_capacity(&capacity, 1).await;
        pool.refill_handle().request();
        assert!(pool.take().await.is_none());
        assert_eq!(capacity.available_permits(), 1);
        assert_eq!(supervisor.chat_slots.available_permits(), 1);
        supervisor.reaper.shutdown().await;
    }
}

#[test]
fn proxy_credentials_are_never_preloaded() {
    let mut cmd = tokio::process::Command::new("node");
    cmd.env_clear().env("HTTP_PROXY", "http://127.0.0.1:8080");
    assert!(safe_environment(&cmd));
    for proxy in [
        "https://user:fake@host",
        "http://host/path?token=fake",
        "opaque",
    ] {
        cmd.env("HTTPS_PROXY", proxy);
        assert!(!safe_environment(&cmd));
    }
}

#[tokio::test]
async fn preloaded_pi_still_waits_for_parent_hello_at_sequence_one() {
    use crate::transport::{read_frame, write_frame};
    use core_wire::runner::v1::{Frame, Message};
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../pi-runner");
    if !root
        .join("../../../node_modules/@earendil-works/pi-coding-agent")
        .exists()
    {
        eprintln!("SKIP Pi: workspace dependencies unavailable");
        return;
    }
    let mut supervisor = fixture("");
    supervisor.arguments = vec![root.join("index.ts").into_os_string()];
    let pool = PiPrewarm::start(
        &supervisor,
        CancellationToken::new(),
        Arc::new(Semaphore::new(1)),
        IDLE,
    );
    let mut tree = claim(&pool).await;
    tree.activate(&supervisor.chat_slots).unwrap();
    let child = tree.child().unwrap();
    let hello: Frame = serde_json::from_value(serde_json::json!({
        "v":1, "run":"synthetic", "generation":4, "seq":1, "type":"Hello",
        "payload":{"major":1,"minor":0,"engine":"core","sessionVersions":[1],
        "maxFrameBytes":1048576,"tools":["synthetic"],"contextTokens":8192,
        "contentTypes":["text"],"compression":true,"streaming":true,"extensions":[],"required":[]}
    }))
    .unwrap();
    write_frame(child.stdin().as_mut().unwrap(), &hello)
        .await
        .unwrap();
    let ready = timeout(
        Duration::from_secs(5),
        read_frame(child.stdout().as_mut().unwrap()),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!((ready.run, ready.generation, ready.seq), (hello.run, 4, 1));
    assert!(
        matches!(ready.message, Message::Ready(c) if c.engine == "pi" && c.tools == ["synthetic"])
    );
    drop(child.stdin().take());
    let _ = tree.reap(supervisor.grace).await;
    supervisor.reaper.shutdown().await;
}

fn launch_chat(supervisor: &Supervisor, preload: bool) -> Tree {
    launch_runner(
        &supervisor.executable,
        &supervisor.arguments,
        Kind::Chat,
        supervisor.chat_slots.clone().try_acquire_owned().unwrap(),
        supervisor.reaper.clone(),
        preload,
    )
    .unwrap()
}

#[tokio::test]
async fn loading_preload_yields_the_last_slot_before_cold_launch() {
    use core_wire::runner::v1::Mode;
    let mut supervisor = fixture(
        "setTimeout(()=>process.stderr.write('\\x1ePI_LOADED\\x1e'), 30000); process.stdin.resume()",
    );
    supervisor.chat_slots = Arc::new(Semaphore::new(2));
    let capacity = Arc::new(Semaphore::new(1));
    let first = launch_chat(&supervisor, false);
    supervisor.prewarm = Some(PiPrewarm::start(
        &supervisor,
        CancellationToken::new(),
        capacity.clone(),
        IDLE,
    ));
    wait_for_capacity(&capacity, 0).await;
    assert_eq!(supervisor.chat_slots.available_permits(), 0);
    assert_eq!(supervisor.reaper.roster_counts(), (2, 2));
    let ticket = timeout(Duration::from_secs(8), supervisor.reserve(Mode::Answer))
        .await
        .unwrap()
        .unwrap();
    let Resource::Cold(slot) = supervisor.redeem(ticket, Mode::Answer).unwrap() else {
        panic!("still loading")
    };
    assert_eq!(supervisor.reaper.roster_counts(), (1, 2));
    assert_eq!(capacity.available_permits(), 1);
    let second = launch_runner(
        &supervisor.executable,
        &supervisor.arguments,
        Kind::Chat,
        slot,
        supervisor.reaper.clone(),
        false,
    )
    .unwrap();
    assert_eq!(supervisor.reaper.roster_counts(), (2, 2));
    // Untrusted synthetic argv never becomes an admissible health record.
    assert!(
        supervisor
            .reaper
            .workspace_children(core_domain::site::DRILL)
            .is_err()
    );
    let _ = tokio::join!(first.reap(Duration::ZERO), second.reap(Duration::ZERO));
    supervisor.reaper.shutdown().await;
    assert_eq!(supervisor.reaper.roster_counts(), (0, 2));
}

#[tokio::test]
async fn timed_out_mailbox_cannot_cold_start_until_the_old_tree_is_gone() {
    use core_wire::runner::v1::Mode;
    let mut supervisor = fixture("process.stdin.resume()");
    supervisor.chat_slots = Arc::new(Semaphore::new(2));
    let first = launch_chat(&supervisor, false);
    let mut idle = launch_chat(&supervisor, true);
    let capacity = Arc::new(Semaphore::new(1));
    idle.speculative(capacity.clone().try_acquire_owned().unwrap());
    // Hold the real idle tree while deliberately leaving the mailbox unread.
    let (tx, mut rx) = mpsc::channel(4);
    supervisor.prewarm = Some(PiPrewarm {
        tx,
        shutdown: CancellationToken::new(),
    });
    let next = supervisor.reserve(Mode::Answer);
    tokio::pin!(next);
    assert!(
        timeout(Duration::from_millis(100), &mut next)
            .await
            .is_err()
    );
    assert!(matches!(rx.try_recv(), Ok(Request::Take(reply)) if reply.is_closed()));
    assert!(matches!(rx.try_recv(), Ok(Request::Evict(waiter)) if !waiter.is_closed()));
    assert_eq!(supervisor.reaper.roster_counts(), (2, 2));
    assert_eq!(supervisor.chat_slots.available_permits(), 0);
    assert_eq!(capacity.available_permits(), 0);
    let _ = idle.reap(Duration::ZERO).await;
    let ticket = timeout(Duration::from_secs(2), next)
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        supervisor.redeem(ticket, Mode::Answer),
        Ok(Resource::Cold(_))
    ));
    assert_eq!(supervisor.reaper.roster_counts(), (1, 2));
    assert_eq!(capacity.available_permits(), 1);
    let _ = first.reap(Duration::ZERO).await;
    supervisor.reaper.shutdown().await;
}

#[tokio::test]
async fn ready_transfer_needs_no_second_slot_and_cannot_cross_workspaces() {
    use core_wire::runner::v1::Mode;
    for foreign in [false, true] {
        let mut supervisor = fixture(FIXTURE);
        let mut other = fixture(FIXTURE);
        other.chat_slots = supervisor.chat_slots.clone();
        let capacity = Arc::new(Semaphore::new(1));
        let pool = PiPrewarm::start(
            &supervisor,
            CancellationToken::new(),
            capacity.clone(),
            IDLE,
        );
        let idle = claim(&pool).await;
        let (tx, mut rx) = mpsc::channel(4);
        supervisor.prewarm = Some(PiPrewarm {
            tx,
            shutdown: CancellationToken::new(),
        });
        let transfer = async {
            let Some(Request::Take(reply)) = rx.recv().await else {
                panic!()
            };
            assert!(reply.send(idle).is_ok());
        };
        let (ticket, ()) = tokio::join!(supervisor.reserve(Mode::Answer), transfer);
        let ticket = ticket.unwrap();
        assert_eq!(supervisor.chat_slots.available_permits(), 0);
        if foreign {
            assert!(other.redeem(ticket, Mode::Answer).is_err());
        } else {
            let Resource::Warm(tree, _) = supervisor.redeem(ticket, Mode::Answer).unwrap() else {
                panic!()
            };
            assert_eq!(capacity.available_permits(), 1);
            assert_eq!(supervisor.chat_slots.available_permits(), 0);
            let _ = tree.reap(Duration::ZERO).await;
        }
        supervisor.reaper.shutdown().await;
        assert_eq!(supervisor.chat_slots.available_permits(), 1);
        assert_eq!(capacity.available_permits(), 1);
        assert!(!other.reaper.stopping());
        other.reaper.shutdown().await;
    }
}
