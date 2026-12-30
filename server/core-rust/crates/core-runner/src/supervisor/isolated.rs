//! Short-lived isolated child process execution sharing [`Tree`] process-group
//! termination and [`Reaper`] cleanup with the main runner supervisor.
use super::tree::{Reaper, Tree};
use core_domain::ports::Call;
use process_wrap::tokio::{CommandWrap, KillOnDrop};
use std::{ffi::OsString, path::PathBuf, process::Stdio, sync::Arc, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::{ChildStderr, ChildStdout},
    sync::Semaphore,
    time::{Instant, sleep_until, timeout},
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OneShotError {
    InputTooLarge,
    OutputTooLarge,
    Timeout,
    Cancelled,
    Busy,
    InvalidConfig,
    SpawnFailed,
    OutOfMemory,
    Crashed {
        code: Option<i32>,
        signal: Option<i32>,
    },
}

#[derive(Clone)]
pub struct OneShot {
    pub executable: PathBuf,
    /// Trusted launcher arguments only. Untrusted payload goes on stdin.
    pub arguments: Vec<OsString>,
    pub slots: Arc<Semaphore>,
    pub reaper: Reaper,
    pub max_input: usize,
    pub max_output: usize,
    pub timeout: Duration,
    pub grace: Duration,
}

impl OneShot {
    pub async fn run(&self, input: &[u8], call: &Call) -> Result<Vec<u8>, OneShotError> {
        if input.len() > self.max_input {
            return Err(OneShotError::InputTooLarge);
        }
        if !self.executable.is_absolute() || self.max_output == 0 || self.timeout.is_zero() {
            return Err(OneShotError::InvalidConfig);
        }
        let mut stopping = self.reaper.live_guard();
        if self.reaper.stopping() {
            return Err(OneShotError::Busy);
        }
        if call.cancel.is_cancelled() {
            return Err(OneShotError::Cancelled);
        }
        let deadline = (Instant::now() + self.timeout).min(call.deadline);
        if Instant::now() >= deadline {
            return Err(OneShotError::Timeout);
        }
        let slot = tokio::select! {
            biased;
            () = call.cancel.cancelled() => return Err(OneShotError::Cancelled),
            _ = stopping.changed() => return Err(OneShotError::Cancelled),
            () = sleep_until(deadline) => return Err(OneShotError::Timeout),
            slot = self.slots.clone().acquire_owned() => slot.map_err(|_| OneShotError::Busy)?,
        };
        if self.reaper.stopping() {
            return Err(OneShotError::Busy);
        }
        let home = tempfile::tempdir().map_err(|_| OneShotError::SpawnFailed)?;
        let mut launch = CommandWrap::with_new(&self.executable, |cmd| {
            #[cfg(unix)]
            cmd.process_group(0);
            cmd.args(&self.arguments)
                .env_clear()
                .current_dir(home.path())
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            #[cfg(windows)]
            if let Some(root) = std::env::var_os("SystemRoot") {
                cmd.env("SystemRoot", root);
            }
        });
        launch.wrap(KillOnDrop);
        #[cfg(windows)]
        launch.wrap(process_wrap::tokio::JobObject);

        let mut tree = Tree::spawn(
            &mut launch,
            core_wire::health::children::Kind::Pdf,
            home,
            slot,
            self.reaper.clone(),
        )
        .map_err(|_| OneShotError::SpawnFailed)?;

        let child = tree.child().map_err(|_| OneShotError::SpawnFailed)?;
        let stdin = child.stdin().take().ok_or(OneShotError::SpawnFailed)?;
        let stdout = child.stdout().take().ok_or(OneShotError::SpawnFailed)?;
        let stderr = child.stderr().take().ok_or(OneShotError::SpawnFailed)?;

        let max_output = self.max_output;
        let stderr_grace = self.grace.min(Duration::from_millis(100));
        enum Stage {
            Done(Result<Vec<u8>, OneShotError>, Vec<u8>),
            TimedOut,
            Cancelled,
        }

        let stage = {
            let io = async move {
                let mut read_out = std::pin::pin!(read_capped(stdout, max_output));
                let mut read_err = std::pin::pin!(drain_stderr(stderr));
                let mut err_out: Option<Vec<u8>> = None;
                let out = {
                    let mut write = std::pin::pin!(async move {
                        let mut stdin = stdin;
                        let _ = stdin.write_all(input).await;
                        let _ = stdin.shutdown().await;
                        drop(stdin);
                    });
                    let mut write_done = false;
                    loop {
                        tokio::select! {
                            () = &mut write, if !write_done => {
                                write_done = true;
                            }
                            tail = &mut read_err, if err_out.is_none() => {
                                err_out = Some(tail);
                            }
                            res = &mut read_out => break res,
                        }
                    }
                };
                if out.is_err() {
                    return (out, err_out.unwrap_or_default());
                }
                let err_tail = match err_out {
                    Some(tail) => tail,
                    None => timeout(stderr_grace, &mut read_err)
                        .await
                        .unwrap_or_default(),
                };
                (out, err_tail)
            };
            tokio::pin!(io);
            tokio::select! {
                biased;
                () = call.cancel.cancelled() => Stage::Cancelled,
                _ = stopping.changed() => Stage::Cancelled,
                () = sleep_until(deadline) => Stage::TimedOut,
                (out, err_tail) = &mut io => Stage::Done(out, err_tail),
            }
        };

        match stage {
            Stage::Cancelled => {
                let _ = tree.reap(Duration::ZERO).await;
                Err(OneShotError::Cancelled)
            }
            Stage::TimedOut => {
                let _ = tree.reap(Duration::ZERO).await;
                Err(OneShotError::Timeout)
            }
            Stage::Done(Err(e), _) => {
                let _ = tree.reap(Duration::ZERO).await;
                Err(e)
            }
            Stage::Done(Ok(out), err_tail) => {
                let status = tree.reap(self.grace).await;
                match status {
                    Some(st) if st.success() => Ok(out),
                    Some(st) => {
                        if is_oom(&err_tail) {
                            return Err(OneShotError::OutOfMemory);
                        }
                        #[cfg(unix)]
                        let signal = std::os::unix::process::ExitStatusExt::signal(&st);
                        #[cfg(windows)]
                        let signal: Option<i32> = None;
                        Err(OneShotError::Crashed {
                            code: st.code(),
                            signal,
                        })
                    }
                    None => {
                        if is_oom(&err_tail) {
                            Err(OneShotError::OutOfMemory)
                        } else {
                            Err(OneShotError::Crashed {
                                code: None,
                                signal: None,
                            })
                        }
                    }
                }
            }
        }
    }
}

async fn read_capped(mut stdout: ChildStdout, limit: usize) -> Result<Vec<u8>, OneShotError> {
    let mut out = Vec::new();
    let mut buf = [0u8; 8192];
    loop {
        match stdout.read(&mut buf).await {
            Ok(0) => return Ok(out),
            Ok(n) => {
                if out.len().saturating_add(n) > limit {
                    return Err(OneShotError::OutputTooLarge);
                }
                out.extend_from_slice(&buf[..n]);
            }
            Err(_) => {
                return Err(OneShotError::Crashed {
                    code: None,
                    signal: None,
                });
            }
        }
    }
}

async fn drain_stderr(mut stderr: ChildStderr) -> Vec<u8> {
    const KEEP: usize = 4096;
    let mut tail = Vec::new();
    let mut chunk = [0u8; 4096];
    while let Ok(n) = stderr.read(&mut chunk).await {
        if n == 0 {
            break;
        }
        let slice = &chunk[..n];
        if slice.len() >= KEEP {
            tail.clear();
            tail.extend_from_slice(&slice[slice.len() - KEEP..]);
        } else {
            let overflow = (tail.len() + slice.len()).saturating_sub(KEEP);
            if overflow > 0 {
                tail.drain(..overflow);
            }
            tail.extend_from_slice(slice);
        }
    }
    tail
}

fn is_oom(stderr: &[u8]) -> bool {
    let text = String::from_utf8_lossy(stderr).to_ascii_lowercase();
    text.contains("heap out of memory")
        || text.contains("reached heap limit")
        || text.contains("allocation failed")
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio_util::sync::CancellationToken;

    fn node_exe() -> PathBuf {
        std::env::split_paths(&std::env::var_os("PATH").unwrap())
            .map(|p| p.join(if cfg!(windows) { "node.exe" } else { "node" }))
            .find(|p| p.is_file())
            .unwrap()
    }

    fn call(secs: u64) -> Call {
        Call {
            deadline: Instant::now() + Duration::from_secs(secs),
            cancel: CancellationToken::new(),
        }
    }

    #[tokio::test]
    async fn clears_env_caps_io_and_reaps_hanging_process_on_timeout() {
        let reaper = Reaper::new().unwrap();
        let slots = Arc::new(Semaphore::new(1));
        let runner = OneShot {
            executable: node_exe(),
            arguments: vec![
                OsString::from("-e"),
                OsString::from(
                    "let b=[];process.stdin.on('data',c=>b.push(c));process.stdin.on('end',()=>{const keys=Object.keys(process.env).filter(k=>k!=='SystemRoot');process.stdout.write(JSON.stringify({keys,len:Buffer.concat(b).length}));});",
                ),
            ],
            slots: slots.clone(),
            reaper: reaper.clone(),
            max_input: 16,
            max_output: 64,
            timeout: Duration::from_secs(5),
            grace: Duration::from_millis(500),
        };

        let out = runner.run(b"hello", &call(10)).await.unwrap();
        let parsed: serde_json::Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(parsed["keys"], serde_json::json!([]));
        assert_eq!(parsed["len"], 5);
        assert_eq!(
            runner.run(&[0u8; 17], &call(10)).await,
            Err(OneShotError::InputTooLarge)
        );
        assert_eq!(slots.available_permits(), 1);

        let loud = OneShot {
            arguments: vec![
                OsString::from("-e"),
                OsString::from("process.stdout.write('x'.repeat(200))"),
            ],
            ..runner.clone()
        };
        assert_eq!(
            loud.run(b"", &call(10)).await,
            Err(OneShotError::OutputTooLarge)
        );
        assert_eq!(slots.available_permits(), 1);

        let hang = OneShot {
            arguments: vec![
                OsString::from("-e"),
                OsString::from("setTimeout(()=>{},60000)"),
            ],
            timeout: Duration::from_millis(250),
            ..runner.clone()
        };
        let started = Instant::now();
        assert_eq!(hang.run(b"", &call(10)).await, Err(OneShotError::Timeout));
        assert!(started.elapsed() < Duration::from_secs(5));
        assert_eq!(slots.available_permits(), 1);
        assert_eq!(reaper.quarantined(), 0);
        reaper.shutdown().await;
    }
}
