use super::*;
use core_store::postgres::fixture::call;

struct Memory(Vec<u8>);
impl Resources for Memory {
    fn register<'a>(
        &'a self,
        _: &'a WorkspaceContext,
        _: &'static str,
        _: String,
        _: i64,
        _: &'a Call,
    ) -> Pending<'a, ()> {
        Box::pin(async { Ok(()) })
    }
    fn origin(&self, _: &str) -> Result<String> {
        Ok("https://example.test".into())
    }
    fn object(&self, id: &str) -> Result<String> {
        Ok(format!("test/{id}.enc"))
    }
    fn signed_get(&self, object: &str) -> Result<Option<String>> {
        Ok(Some(format!("https://example.test/{object}")))
    }
    fn form(&self, _: &str, _: usize, _: i64) -> Result<Option<(String, Value)>> {
        Ok(None)
    }
    fn prefix<'a>(
        &'a self,
        _: &'a str,
        size: usize,
        length: usize,
        _: &'a Call,
    ) -> Pending<'a, (Vec<u8>, String)> {
        Box::pin(async move {
            assert_eq!(self.0.len(), size);
            assert_eq!(length, 4124);
            Ok((self.0[..length].to_vec(), "\"v1\"".into()))
        })
    }
    fn get<'a>(
        &'a self,
        object: &'a str,
        size: usize,
        etag: Option<&'a str>,
        _: &'a Call,
    ) -> Pending<'a, (Vec<u8>, String)> {
        Box::pin(async move {
            assert_eq!(size, self.0.len());
            assert!(object == "test/1.enc" || object == self.archived_image_object("1").unwrap());
            assert!(etag.is_none() || etag == Some("\"v1\""));
            Ok((self.0.clone(), "\"v1\"".into()))
        })
    }
}
#[tokio::test]
async fn direct_and_archived_legacy_envelopes() {
    let c = WorkspaceCipher::from_root(&[7; 32], None).unwrap();
    let data = vec![1; 4097];
    let secret = [9; 32];
    let object = cli_records(&data, &secret, data.len(), true).unwrap();
    let f = Files::new(Arc::new(Memory(object)), &[1; 32]).unwrap();
    let mut row = Image {
        id: "1".into(),
        device: "d".into(),
        origin: String::new(),
        mime: "video/mp4".into(),
        size: data.len() as i64,
        ciphertext: format!(
            "oss-gcm-v1:{}",
            c.encrypt(&STANDARD.encode(secret)).unwrap()
        ),
        object: Some("test/1.enc".into()),
        digest: Some("\"v1\"".into()),
    };
    let (prefix, _) = f
        .resources
        .prefix("test/1.enc", oss_size(data.len()), 4124, &call())
        .await
        .unwrap();
    assert_eq!(
        open(&prefix, &STANDARD.encode(secret), 4096).unwrap(),
        data[..4096]
    );
    let grant = download(&f, &c, &row).unwrap().unwrap();
    assert_eq!(grant["fileKey"], STANDARD.encode(secret));
    assert_eq!(grant["size"], 4097);
    assert_eq!(grant["url"], "https://example.test/test/1.enc");
    assert_eq!(
        offloaded(&f, &c, &row, data.len(), &call()).await.unwrap(),
        data
    );
    row.object = Some("other/1.enc".into());
    assert!(download(&f, &c, &row).is_err());
    assert!(offloaded(&f, &c, &row, data.len(), &call()).await.is_err());
    row.object = Some("test/1.enc".into());
    row.ciphertext.clear();
    let encoded = c.encrypt(&STANDARD.encode(&data)).unwrap();
    row.digest = Some(hash(&encoded));
    let f = Files::new(Arc::new(Memory(encoded.into_bytes())), &[1; 32]).unwrap();
    assert!(download(&f, &c, &row).unwrap().is_none());
    assert_eq!(
        offloaded(&f, &c, &row, data.len(), &call()).await.unwrap(),
        data
    );
    row.object = Some(f.resources.archived_image_object(&row.id).unwrap());
    assert_eq!(
        offloaded(&f, &c, &row, data.len(), &call()).await.unwrap(),
        data
    );
    row.digest = Some(hash("mismatch"));
    assert_eq!(
        offloaded(&f, &c, &row, data.len(), &call()).await,
        Err(CoreError::Conflict)
    );
    let one = f.image_lock("1").unwrap();
    let two = f.image_lock("1").unwrap();
    assert!(Arc::ptr_eq(&one, &two));
    let bound = std::sync::atomic::AtomicBool::new(false);
    let dispatched = std::sync::atomic::AtomicUsize::new(0);
    let fill = |lock: Arc<tokio::sync::Mutex<()>>| async {
        let _g = lock.lock_owned().await;
        if !bound.load(std::sync::atomic::Ordering::SeqCst) {
            dispatched.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            tokio::task::yield_now().await;
            bound.store(true, std::sync::atomic::Ordering::SeqCst);
        }
    };
    tokio::join!(fill(one.clone()), fill(two));
    assert_eq!(dispatched.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert!(!Arc::ptr_eq(&one, &f.image_lock("2").unwrap()));
}
