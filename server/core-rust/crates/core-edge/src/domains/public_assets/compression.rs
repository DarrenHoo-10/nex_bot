use super::*;
use std::{
    collections::VecDeque,
    io::{self, Write},
    time::SystemTime,
};
use tokio::sync::Mutex;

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
#[derive(Default)]
pub(super) struct Cache(Mutex<VecDeque<Entry>>);
impl Cache {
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
        // Serialize initial compression so concurrent misses share a bounded
        // blocking worker even while multiple releases are being requested.
        let mut entries = self.0.lock().await;
        if let Some(i) = entries.iter().position(|e| {
            e.file == file && e.mtime == mtime && e.size == size && e.coding == coding
        }) && let Some(hit) = entries.remove(i)
        {
            let bytes = hit.data.clone();
            entries.push_back(hit);
            return Ok((bytes, Some(coding)));
        }
        let raw = read().await?;
        let copy = raw.clone();
        let Ok(Ok(data)) = tokio::task::spawn_blocking(move || encode(&copy, coding, 7)).await
        else {
            return Ok((raw, None));
        };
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
