use super::{add, data_write_guard, directory, root};
use image::ImageDecoder;
use std::fs;
use std::io::{Cursor, Write};
use std::path::Path;
use std::sync::Mutex;
use tauri::AppHandle;
use tauri::ipc::{InvokeBody, Request};

static IMPORT: Mutex<()> = Mutex::new(());
pub(crate) const MAX_BYTES: usize = 128 * 1024 * 1024;
pub(crate) const MAX_EDGE: u32 = 32_768;
pub(crate) const MAX_PIXELS: u64 = 64_000_000;

fn check_length(len: usize) -> Result<(), String> {
    if len > MAX_BYTES {
        return Err("Image exceeds the 128 MiB import limit".into());
    }
    Ok(())
}

pub(crate) fn check_base64_length(len: usize) -> Result<(), String> {
    if len > MAX_BYTES.div_ceil(3) * 4 {
        return Err("Image exceeds the 128 MiB import limit".into());
    }
    Ok(())
}

fn decode_image(bytes: &[u8]) -> Result<&'static str, String> {
    check_length(bytes.len())?;
    let mut reader = image::ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|e| e.to_string())?;
    let format = reader.format().ok_or("Unknown image format")?;
    let ext = format
        .extensions_str()
        .iter()
        .find(|ext| crate::formats::NON_RAW_EXTENSIONS.contains(ext))
        .ok_or("Unsupported image format")?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_EDGE);
    limits.max_image_height = Some(MAX_EDGE);
    reader.limits(limits.clone());
    let mut decoder = reader.into_decoder().map_err(|e| e.to_string())?;
    let (width, height) = decoder.dimensions();
    if u64::from(width) * u64::from(height) > MAX_PIXELS {
        return Err("Image exceeds the 64 megapixel import limit".into());
    }
    // Keep ImageReader::decode's allocation budget when inspecting dimensions first.
    limits
        .reserve(decoder.total_bytes())
        .map_err(|e| e.to_string())?;
    decoder.set_limits(limits).map_err(|e| e.to_string())?;
    image::DynamicImage::from_decoder(decoder).map_err(|e| e.to_string())?;
    Ok(ext)
}

// Hold verified bytes across the clipboard revision check. A stale sample is
// dropped without writing; a stable one does not need a second large decode.
#[derive(Debug, PartialEq)]
pub(crate) struct ValidatedPng(Vec<u8>);

impl ValidatedPng {
    pub(crate) fn new(bytes: Vec<u8>) -> Option<Self> {
        if !bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
            return None;
        }
        let _lock = IMPORT.lock().ok()?;
        (decode_image(&bytes).ok()? == "png").then_some(Self(bytes))
    }

    pub(crate) fn store(self) -> Result<String, String> {
        let _permit = data_write_guard()?;
        let _lock = IMPORT.lock().map_err(|_| "Import lock poisoned")?;
        persist(root()?, &self.0, "png")
    }

    #[cfg(test)]
    pub(crate) fn bytes(&self) -> &[u8] {
        &self.0
    }
}

fn store(root: &Path, bytes: &[u8]) -> Result<String, String> {
    let _permit = data_write_guard()?;
    let _lock = IMPORT.lock().map_err(|_| "Import lock poisoned")?;
    persist(root, bytes, decode_image(bytes)?)
}

fn persist(root: &Path, bytes: &[u8], ext: &str) -> Result<String, String> {
    let hash = blake3::hash(bytes).to_hex();
    let suffix = format!("-{}.{}", &hash[..16], ext);
    let dir = directory(root, Some("imported"))?;
    for entry in fs::read_dir(&dir).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        if entry.file_name().to_string_lossy().ends_with(&suffix)
            && entry.file_type().is_ok_and(|t| t.is_file())
            && entry
                .metadata()
                .is_ok_and(|m| m.len() == bytes.len() as u64)
            && fs::read(entry.path()).is_ok_and(|existing| existing == bytes)
        {
            return Ok(entry.path().to_string_lossy().into_owned());
        }
    }
    let name = format!("{}{suffix}", chrono::Local::now().format("%Y%m%d-%H%M%S"));
    let path = dir.join(name);
    let mut temp = tempfile::NamedTempFile::new_in(&dir).map_err(|e| e.to_string())?;
    temp.write_all(bytes).map_err(|e| e.to_string())?;
    temp.as_file().sync_all().map_err(|e| e.to_string())?;
    temp.persist_noclobber(&path).map_err(|e| e.to_string())?;
    Ok(path.to_string_lossy().into_owned())
}

#[tauri::command]
pub(crate) async fn import_image_bytes(request: Request<'_>) -> Result<String, String> {
    let InvokeBody::Raw(bytes) = request.body() else {
        return Err("Expected binary image data".into());
    };
    check_length(bytes.len())?;
    let bytes = bytes.clone();
    tauri::async_runtime::spawn_blocking(move || store(root()?, &bytes))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
pub(crate) async fn open_imported_folder() -> Result<(), String> {
    crate::storage_location::open_directory(&directory(root()?, Some("imported"))?)
}

pub(crate) async fn save_collage(app: AppHandle, bytes: Vec<u8>) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let path = store(root()?, &bytes)?;
        add(&app, vec![path.clone()])?;
        Ok(path)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[cfg(test)]
pub(super) fn test_import(root: &Path) -> String {
    let mut png = Cursor::new(Vec::new());
    image::DynamicImage::new_rgb8(2, 2)
        .write_to(&mut png, image::ImageFormat::Png)
        .unwrap();
    let bytes = png.into_inner();
    // Valid PNG headers with oversized dimensions, without allocating the pixel buffers.
    for (w, h) in [(MAX_EDGE + 1, 1u32), (1, MAX_EDGE + 1), (8_001, 8_000)] {
        let mut oversized = bytes.clone();
        oversized[16..20].copy_from_slice(&w.to_be_bytes());
        oversized[20..24].copy_from_slice(&h.to_be_bytes());
        let crc = crc32fast::hash(&oversized[12..29]);
        oversized[29..33].copy_from_slice(&crc.to_be_bytes());
        let error = store(root, &oversized).unwrap_err();
        if w <= MAX_EDGE && h <= MAX_EDGE {
            assert!(error.contains("64 megapixel"), "{error}");
        }
        assert!(!root.join("history/imported").exists());
    }
    let path = store(root, &bytes).unwrap();
    assert!(path.ends_with(".png"));
    assert_eq!(store(root, &bytes).unwrap(), path);
    assert_eq!(fs::read(&path).unwrap(), bytes);
    assert!(store(root, &bytes[..12]).is_err());
    assert_eq!(
        fs::read_dir(root.join("history/imported")).unwrap().count(),
        1
    );
    path
}

#[test]
fn reject_oversize_before_copy_or_base64_decode() {
    assert!(check_length(MAX_BYTES).is_ok());
    assert!(check_length(MAX_BYTES + 1).is_err());
    let encoded = MAX_BYTES.div_ceil(3) * 4;
    assert!(check_base64_length(encoded).is_ok());
    assert!(check_base64_length(encoded + 1).is_err());
}
