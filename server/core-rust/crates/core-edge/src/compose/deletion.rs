//! Read only independent controller receipts. A missing file, a journal
//! intent and a working login all leave the account isolated.
use super::*;
use core_domain::domains::identity::Pending;
use identity::{DeletionChecks, DeletionReceipt, DeletionVerifier};
use std::{fs::OpenOptions, io::Read, path::Path};

struct Receipts {
    dir: PathBuf,
    cut: Uuid,
    #[cfg(unix)]
    directory: std::fs::File,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Proof {
    cut: Uuid,
    target: Uuid,
    operation: Uuid,
    deleted: bool,
    reference: String,
}
pub(super) fn open(dir: &Path, cut: Uuid) -> Result<DeletionVerifier> {
    let bad = |_| CoreError::MissingService;
    let meta = dir.symlink_metadata().map_err(bad)?;
    if cut.is_nil() || !dir.is_absolute() || !meta.is_dir() {
        return Err(CoreError::Invalid);
    }
    #[cfg(unix)]
    let directory = {
        use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(dir)
            .map_err(bad)?;
        let opened = file.metadata().map_err(bad)?;
        if opened.mode() & 0o077 != 0 || (opened.dev(), opened.ino()) != (meta.dev(), meta.ino()) {
            return Err(CoreError::Forbidden);
        }
        file
    };
    Ok(DeletionVerifier(Arc::new(Receipts {
        dir: dir.to_owned(),
        cut,
        #[cfg(unix)]
        directory,
    })))
}
impl Receipts {
    fn read(&self, target: Uuid, operation: Uuid) -> Result<Option<DeletionReceipt>> {
        if target.is_nil() || operation.is_nil() {
            return Err(CoreError::Invalid);
        }
        let cut = self.cut;
        let name = format!("deletion-{cut}-{target}-{operation}.json");
        let mut options = OpenOptions::new();
        options.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        }
        let bad = |_| CoreError::Busy;
        let file = match options.open(self.dir.join(name)) {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err(CoreError::Busy),
        };
        let info = file.metadata().map_err(bad)?;
        if !info.is_file() || info.len() > 4096 {
            return Err(CoreError::Forbidden);
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let current = self.dir.symlink_metadata().map_err(bad)?;
            let dir = self.directory.metadata().map_err(bad)?;
            if (current.dev(), current.ino()) != (dir.dev(), dir.ino())
                || dir.mode() & 0o077 != 0
                || info.uid() != dir.uid()
                || info.mode() & 0o077 != 0
                || info.nlink() != 1
            {
                return Err(CoreError::Forbidden);
            }
        }
        let mut bytes = Vec::new();
        file.take(4097).read_to_end(&mut bytes).map_err(bad)?;
        if bytes.len() as u64 != info.len() {
            return Err(CoreError::Busy);
        }
        let proof: Proof = serde_json::from_slice(&bytes).map_err(|_| CoreError::Invalid)?;
        if (proof.cut, proof.target, proof.operation) != (cut, target, operation)
            || proof.reference.trim().is_empty()
        {
            return Err(CoreError::Forbidden);
        }
        Ok(Some(DeletionReceipt {
            target,
            operation,
            deleted: proof.deleted,
            reference: proof.reference,
        }))
    }
}
impl DeletionChecks for Receipts {
    fn lookup<'a>(
        &'a self,
        target: Uuid,
        operation: Uuid,
        call: &'a Call,
    ) -> Pending<'a, Option<DeletionReceipt>> {
        Box::pin(async move {
            call.check()?;
            let input = Self {
                dir: self.dir.clone(),
                cut: self.cut,
                #[cfg(unix)]
                directory: self.directory.try_clone().map_err(|_| CoreError::Busy)?,
            };
            let pending = tokio::task::spawn_blocking(move || input.read(target, operation));
            tokio::select! {
                biased;
                _=call.cancel.cancelled()=>Err(CoreError::Busy),
                r=tokio::time::timeout_at(call.deadline,pending)=>r.map_err(|_|CoreError::Timeout)?.map_err(|_|CoreError::Busy)?,
            }
        })
    }
}

#[cfg(test)]
#[tokio::test]
async fn deletion_receipt_requires_the_original_three_identifiers() {
    use std::io::Write;
    let (cut, target, op) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let dir = std::env::temp_dir().join(format!("deletion-{cut}"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
    }
    #[cfg(not(unix))]
    std::fs::create_dir(&dir).unwrap();
    let verifier = open(&dir, cut).unwrap();
    let call = Call {
        deadline: tokio::time::Instant::now() + Duration::from_secs(5),
        cancel: Default::default(),
    };
    assert!(
        verifier
            .0
            .lookup(target, op, &call)
            .await
            .unwrap()
            .is_none()
    );
    let path = dir.join(format!("deletion-{cut}-{target}-{op}.json"));
    let mut options = OpenOptions::new();
    options.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    for id in [Uuid::new_v4(), op] {
        let proof = serde_json::json!({"target":target,"cut":cut,"operation":id,"deleted":true,"reference":"confirmed by controller"});
        options
            .open(&path)
            .unwrap()
            .write_all(proof.to_string().as_bytes())
            .unwrap();
        let r = verifier.0.lookup(target, op, &call).await;
        if id == op {
            assert!(r.unwrap().unwrap().deleted)
        } else {
            assert!(matches!(r, Err(CoreError::Forbidden)))
        }
        std::fs::remove_file(&path).unwrap();
    }
    std::fs::remove_dir(dir).unwrap();
}
