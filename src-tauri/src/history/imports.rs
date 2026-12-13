use super::{add, data_write_guard, directory, root};
use std::fs;
use std::io::{Cursor, Write};
use std::path::Path;
use std::sync::Mutex;
use tauri::AppHandle;
use tauri::ipc::{InvokeBody, Request};

static IMPORT: Mutex<()> = Mutex::new(());

fn store(root: &Path, bytes: &[u8]) -> Result<String, String> {
    let _permit = data_write_guard()?;
    let reader = image::ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|e| e.to_string())?;
    let format = reader.format().ok_or("Unknown image format")?;
    let ext = format
        .extensions_str()
        .iter()
        .find(|ext| crate::formats::NON_RAW_EXTENSIONS.contains(ext))
        .ok_or("Unsupported image format")?;
    let hash = blake3::hash(bytes).to_hex();
    let suffix = format!("-{}.{}", &hash[..16], ext);
    let _lock = IMPORT.lock().map_err(|_| "Import lock poisoned")?;
    reader.decode().map_err(|e| e.to_string())?;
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
