use super::*;
use std::{
    collections::HashMap,
    sync::{Arc, Weak},
};
use std::{
    collections::VecDeque,
    io::{self, Write},
    time::SystemTime,
};
use tokio::sync::{Mutex, Semaphore};

pub(crate) fn accepts(h: &HeaderMap, coding: &str) -> bool {
    h.get_all(header::ACCEPT_ENCODING)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|s| s.split(','))
        .any(|item| {
            let mut parts = item.split(';').map(str::trim);
            if !parts.next().is_some_and(|s| s.eq_ignore_ascii_case(coding)) {
                return false;
            }
            !parts
                .find_map(|s| {
                    s.split_once('=')
                        .filter(|(name, _)| name.eq_ignore_ascii_case("q"))
                        .map(|(_, v)| v.trim())
                })
                .is_some_and(|v| v.is_empty() || v.parse::<f64>() == Ok(0.0))
        })
}
pub(super) fn select(h: &HeaderMap) -> Option<&'static str> {
    ["br", "gzip"].into_iter().find(|c| accepts(h, c))
}
pub(crate) fn encode(raw: &[u8], coding: &str, level: u32) -> io::Result<Bytes> {
    let mut out = Vec::new();
    if coding == "br" {
        let options = brotli::enc::BrotliEncoderParams {
            quality: 6,
            size_hint: raw.len(),
            ..Default::default()
        };
        brotli::BrotliCompress(&mut &raw[..], &mut out, &options)?;
    } else {
        let mut stream = flate2::GzBuilder::new()
            .operating_system(3)
            .write(&mut out, flate2::Compression::new(level));
        stream.write_all(raw)?;
        stream.finish()?;
    }
    Ok(out.into())
}
struct Entry {
    file: PathBuf,
    mtime: SystemTime,
    size: u64,
    coding: &'static str,
    data: Bytes,
}
type Flights = HashMap<(PathBuf, &'static str), Weak<Mutex<()>>>;
pub(super) struct Cache {
    entries: Mutex<VecDeque<Entry>>,
    flights: Mutex<Flights>,
    workers: Arc<Semaphore>,
}
impl Default for Cache {
    fn default() -> Self {
        Self {
            entries: Mutex::default(),
            flights: Mutex::default(),
            workers: Arc::new(Semaphore::new(2)),
        }
    }
}
impl Cache {
    async fn gate(&self, path: &Path, coding: &'static str) -> Arc<Mutex<()>> {
        let mut map = self.flights.lock().await;
        map.retain(|_, weak| weak.strong_count() > 0);
        let key = (path.to_owned(), coding);
        if let Some(mutex) = map.get(&key).and_then(Weak::upgrade) {
            return mutex;
        }
        let mutex = Arc::new(Mutex::new(()));
        map.insert(key, Arc::downgrade(&mutex));
        mutex
    }
    pub async fn load(
        &self,
        file: &Path,
        info: &std::fs::Metadata,
        coding: Option<&'static str>,
    ) -> Result<(Bytes, Option<&'static str>)> {
        let read = || async {
            tokio::fs::read(file)
                .await
                .map(Bytes::from)
                .map_err(|_| CoreError::Internal)
        };
        let (Some(coding), Ok(mtime)) = (coding, info.modified()) else {
            return Ok((read().await?, None));
        };
        let size = info.len();
        // Only contenders for this representation wait for its first load.
        // Never hold the cache mutex across disk I/O or compression.
        let _guard = self.gate(file, coding).await.lock_owned().await;
        let mut entries = self.entries.lock().await;
        if let Some(i) = entries.iter().position(|e| {
            e.file == file && e.mtime == mtime && e.size == size && e.coding == coding
        }) && let Some(hit) = entries.remove(i)
        {
            let bytes = hit.data.clone();
            entries.push_back(hit);
            return Ok((bytes, Some(coding)));
        }
        drop(entries);
        let permit = self
            .workers
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| CoreError::Busy)?;
        let raw = read().await?;
        let copy = raw.clone();
        let Ok(Ok(data)) = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            encode(&copy, coding, 7)
        })
        .await
        else {
            return Ok((raw, None));
        };
        let mut entries = self.entries.lock().await;
        entries.push_back(Entry {
            file: file.into(),
            mtime,
            size,
            coding,
            data: data.clone(),
        });
        while entries.len() > 1 && entries.iter().map(|e| e.data.len()).sum::<usize>() > 24_000_000
        {
            entries.pop_front();
        }
        Ok((data, Some(coding)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn cache_flights_are_per_representation_and_release_on_cancellation() {
        let cache = Cache::default();
        let a = Path::new("fixture-a");
        let gate = cache.gate(a, "br").await;
        let held = gate.clone().lock_owned().await;
        assert!(cache.gate(a, "br").await.try_lock_owned().is_err());
        assert!(cache.gate(a, "gzip").await.try_lock_owned().is_ok());
        assert!(
            cache
                .gate(Path::new("fixture-b"), "br")
                .await
                .try_lock_owned()
                .is_ok()
        );
        let waiting = tokio::spawn(async move {
            let _guard = gate.lock_owned().await;
        });
        waiting.abort();
        let _ = waiting.await;
        drop(held);
        assert!(cache.gate(a, "br").await.try_lock_owned().is_ok());
        assert_eq!(cache.flights.lock().await.len(), 1);
    }
}
