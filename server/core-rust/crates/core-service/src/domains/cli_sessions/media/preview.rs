use super::*;
use std::io::Cursor;
use tokio::sync::Semaphore;

// Bound decoder allocations independently of the upload byte quota. Never
// fall back to serving the full resolution original on preview failure.
pub(super) async fn compress(data: Vec<u8>, call: &Call) -> Result<Vec<u8>> {
    static SLOTS: Semaphore = Semaphore::const_new(2);
    call.check()?;
    let permit = tokio::select! {
        p=SLOTS.acquire()=>p.map_err(|_|CoreError::Busy)?,
        _=call.cancel.cancelled()=>return Err(CoreError::Busy),
        _=tokio::time::sleep_until(call.deadline)=>return Err(CoreError::Timeout),
    };
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        encode(&data)
    })
    .await
    .map_err(|_| CoreError::Internal)?
}

fn encode(data: &[u8]) -> Result<Vec<u8>> {
    if data.len() > 32 * MB {
        return Err(CoreError::TooLarge);
    }
    let reader = || {
        image::ImageReader::new(Cursor::new(data))
            .with_guessed_format()
            .map_err(|_| CoreError::Invalid)
    };
    let (w, h) = reader()?
        .into_dimensions()
        .map_err(|_| CoreError::Invalid)?;
    if w == 0 || h == 0 || u64::from(w) * u64::from(h) > 48_000_000 {
        return Err(CoreError::TooLarge);
    }
    let src = reader()?.decode().map_err(|_| CoreError::Invalid)?;
    for edge in [1920_u32, 1440, 1024, 640] {
        let longest = w.max(h);
        let dim = |n: u32| {
            if longest <= edge {
                n
            } else {
                ((u64::from(n) * u64::from(edge) + u64::from(longest) / 2) / u64::from(longest))
                    .max(1) as u32
            }
        };
        let (x, y) = (dim(w), dim(h));
        let rgba = if (x, y) == (w, h) {
            src.to_rgba8()
        } else {
            src.thumbnail_exact(x, y).into_rgba8()
        };
        let encoded = webp::Encoder::from_rgba(&rgba, x, y)
            .encode_simple(false, 80.)
            .map_err(|_| CoreError::Invalid)?;
        if encoded.len() <= 512 * 1024 {
            return Ok(encoded.to_vec());
        }
    }
    Err(CoreError::TooLarge)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bounded_webp_with_alpha() {
        let mut data = Cursor::new(Vec::new());
        image::RgbaImage::new(2400, 20)
            .write_to(&mut data, image::ImageFormat::Png)
            .unwrap();
        let encoded = encode(data.get_ref()).unwrap();
        assert!(encoded.len() <= 512 * 1024);
        assert_eq!(mime(&encoded), "image/webp");
        let rgba = image::load_from_memory(&encoded).unwrap().to_rgba8();
        assert_eq!(rgba.dimensions(), (1920, 16));
        assert_eq!(rgba.get_pixel(1, 1).0[3], 0);
        assert!(encode(&[1, 2]).is_err());
    }
}
