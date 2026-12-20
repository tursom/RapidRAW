//! Desktop history. Only the index and its own assets are accessed under the lock;
//! removable media, image decoding and fingerprinting stay on background threads.
pub(crate) mod imports;
mod index;
#[cfg(test)]
mod tests;
pub(crate) mod validation;

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock, mpsc};
use std::time::Duration;
use tauri::{AppHandle, Emitter, Manager};

use crate::edit_store::{self, normalized};
use crate::file_management::{self as files, parse_virtual_path};
use crate::image_processing::ImageFlag;
use crate::storage_location::{self, DataWriteGuard, data_write_guard};
use crate::storage_location_core::validate_local_path;
pub(crate) use imports::save_collage;
use index::{Index, Item, fingerprint, source, thumbs};

struct State {
    index: Index,
    // A mutation racing between the migration flush and freeze must block the freeze.
    pending: Option<DataWriteGuard>,
}
static STATE: Mutex<Option<State>> = Mutex::new(None);
static TIMER: OnceLock<mpsc::SyncSender<()>> = OnceLock::new();

fn root() -> Result<&'static Path, String> {
    edit_store::root().ok_or_else(|| "History not initialized".into())
}

pub(crate) fn initialize(app: &AppHandle) -> Result<(), String> {
    // Also authorize literal paths: glob characters in a custom data location must not
    // change the scope pattern. No recursive access to edits or the history index.
    for name in ["thumbs", "imported"] {
        app.asset_protocol_scope()
            .allow_directory(root()?.join("history").join(name), false)
            .map_err(|e| e.to_string())?;
    }
    storage_location::register_flush_hook(|_| flush());
    let (tx, rx) = mpsc::sync_channel(1);
    TIMER.set(tx).map_err(|_| "History already initialized")?;
    let handle = app.clone();
    std::thread::Builder::new()
        .name("history-save".into())
        .spawn(move || {
            while rx.recv().is_ok() {
                while rx.recv_timeout(Duration::from_millis(250)).is_ok() {}
                if let Err(e) = flush() {
                    report(&handle, e);
                }
            }
        })
        .map_err(|e| e.to_string())?;
    validation::start(app.clone())
}

fn report(app: &AppHandle, error: String) {
    log::error!("History: {error}");
    let _ = app.emit("history-error", error);
}

fn directory(root: &Path, child: Option<&str>) -> Result<PathBuf, String> {
    let dir = storage_location::ensure_data_subdirectory(root, "history")?;
    let Some(child) = child else {
        return Ok(dir);
    };
    let dir = dir.join(child);
    validate_local_path(&dir).map_err(|e| e.to_string())?;
    match fs::create_dir(&dir) {
        Ok(()) => Ok(dir),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && dir.is_dir() => Ok(dir),
        Err(e) => Err(e.to_string()),
    }
}

fn access<T>(f: impl FnOnce(&mut State) -> Result<T, String>) -> Result<T, String> {
    let mut state = STATE.lock().map_err(|_| "History lock poisoned")?;
    if state.is_none() {
        let _permit = data_write_guard()?;
        *state = Some(State {
            index: Index::read(root()?)?,
            pending: None,
        });
    }
    f(state.as_mut().unwrap())
}

fn read<T>(f: impl FnOnce(&Index) -> T) -> Result<T, String> {
    access(|s| Ok(f(&s.index)))
}

fn change<T>(f: impl FnOnce(&mut Index) -> Result<T, String>) -> Result<T, String> {
    let permit = data_write_guard()?;
    access(|s| {
        let result = f(&mut s.index);
        s.mark_dirty(permit);
        result
    })
}

impl State {
    fn mark_dirty(&mut self, permit: DataWriteGuard) {
        self.pending = Some(permit);
        if let Some(tx) = TIMER.get() {
            let _ = tx.try_send(());
        }
    }
}

fn flush() -> Result<(), String> {
    let mut slot = STATE.lock().map_err(|_| "History lock poisoned")?;
    if let Some(s) = slot.as_mut()
        && s.pending.is_some()
    {
        s.index.save(root()?)?;
        s.pending = None;
    }
    Ok(())
}

pub(crate) fn flush_on_exit() {
    if let Err(e) = flush() {
        log::error!("Failed to save history on exit: {e}");
    }
}

pub(crate) fn recheck_missing() {
    // Initial focus precedes the first frame. Do not open the index or wait on a writer here.
    if let Ok(slot) = STATE.try_lock()
        && let Some(state) = slot.as_ref()
    {
        let paths = state
            .index
            .items
            .iter()
            .filter(|i| i.source_missing)
            .map(|i| i.path.clone())
            .collect();
        if let Err(e) = validation::schedule(paths) {
            log::warn!("Unable to recheck missing images: {e}");
        }
    }
}

#[tauri::command]
pub(crate) async fn history_load() -> Result<Index, String> {
    let root = root()?;
    let mut index = read(Clone::clone)?;
    index.items = index.items.into_iter().map(|i| i.for_ui(root)).collect();
    Ok(index)
}

pub(crate) struct MetadataUpdate {
    pub rating: u8,
    pub flag: Option<ImageFlag>,
    pub tags: Option<Vec<String>>,
}

// Rating, flag and color writes do not generate thumbnails. Publish their successful
// sidecar writes before returning to the caller, not on the next startup validation.
pub(crate) fn sync_metadata(mut updates: HashMap<String, MetadataUpdate>) -> Result<(), String> {
    if updates.is_empty() {
        return Ok(());
    }
    let root = root()?;
    let permit = data_write_guard()?;
    access(|state| {
        let mut changed = false;
        for item in &mut state.index.items {
            let Some(update) = updates.remove(&normalized(root, &item.path)) else {
                continue;
            };
            let image = &mut item.image;
            if image.rating != update.rating
                || image.flag != update.flag
                || image.tags != update.tags
            {
                image.rating = update.rating;
                image.flag = update.flag;
                image.tags = update.tags;
                changed = true;
            }
            if updates.is_empty() {
                break;
            }
        }
        if changed {
            state.mark_dirty(permit);
        }
        Ok(())
    })
}

#[tauri::command]
pub(crate) async fn history_set_active(path: Option<String>) -> Result<(), String> {
    let root = root()?;
    change(|idx| {
        idx.last_active_path = match path {
            None => None,
            Some(p) => Some(idx.find(root, &p).ok_or("Not in history")?.path.clone()),
        };
        Ok(())
    })
}

#[tauri::command]
pub(crate) async fn history_remove(paths: Vec<String>) -> Result<(), String> {
    let root = root()?;
    let keys = paths.iter().map(|p| normalized(root, p)).collect();
    change(|idx| {
        idx.remove(root, &keys);
        Ok(())
    })
}

fn validate_source(path: &str) -> Result<(), String> {
    let p = Path::new(path);
    if !p.is_absolute()
        || p.components().any(|c| c == std::path::Component::ParentDir)
        || !crate::formats::is_supported_image_file(p)
        || !p.is_file()
    {
        return Err(format!("Not a supported image file: {path}"));
    }
    Ok(())
}

#[derive(Default, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct IntakeResult {
    last_path: Option<String>,
    folders: usize,
    unsupported: usize,
}

fn intake_files(paths: Vec<String>) -> (Vec<String>, IntakeResult) {
    let mut result = IntakeResult::default();
    let files = paths
        .into_iter()
        .filter(|path| {
            // External input names physical files, never virtual-copy identifiers.
            if validate_source(path).is_ok() {
                return true;
            }
            if Path::new(path).is_dir() {
                result.folders += 1;
            } else {
                result.unsupported += 1;
            }
            false
        })
        .collect();
    (files, result)
}

#[tauri::command]
pub(crate) async fn intake_paths(
    window: tauri::WebviewWindow,
    app_handle: AppHandle,
    paths: Vec<String>,
) -> Result<IntakeResult, String> {
    if window.label() != "main" {
        return Err("Image intake is limited to the main window".into());
    }
    tauri::async_runtime::spawn_blocking(move || {
        let (paths, mut result) = intake_files(paths);
        if let Some(last) = paths.last() {
            let root = root()?;
            let key = normalized(root, last);
            // add restores copies and resolves moved originals. Its final entry can
            // be a copy, or a different source if the last path was a duplicate.
            let added = add(&app_handle, paths)?;
            result.last_path = added
                .into_iter()
                .find(|item| normalized(root, &item.path) == key)
                .map(|item| item.path);
        }
        Ok(result)
    })
    .await
    .map_err(|e| e.to_string())?
}

fn add(app: &AppHandle, paths: Vec<String>) -> Result<Vec<Item>, String> {
    let root = root()?;
    let _permit = data_write_guard()?;
    let settings = crate::load_settings(app.clone()).unwrap_or_default();
    let mut seen = HashSet::new();
    let mut added = Vec::new();
    for path in &paths {
        validate_source(source(path))?;
    }
    for path in paths {
        let base = source(&path);
        if !seen.insert(normalized(root, base)) {
            continue;
        }
        let src = Path::new(base);
        // Only read file bytes on add when an actual missing candidate needs matching.
        if read(|idx| {
            idx.find(root, base).is_none()
                && idx
                    .items
                    .iter()
                    .any(|i| i.source_missing && i.fingerprint.is_some())
        })? && !files::is_cloud_placeholder(src)
            && let Ok(fp) = fingerprint(src)
            && let Some(old) = read(|idx| idx.missing_match(&fp).map(str::to_owned))?
            && matches!(Path::new(&old).try_exists(), Ok(false))
        {
            change(|idx| {
                if idx.missing_match(&fp) == Some(&old) {
                    idx.rename(root, &old, base, true)?;
                }
                Ok(())
            })?;
        }
        edit_store::import_adjacent(src)?;
        let copies = edit_store::list_copies(src);
        let variants = std::iter::once(base.to_owned())
            .chain(copies.into_iter().map(|id| format!("{base}?vc={id}")));
        for variant in variants {
            if let Some(item) = read(|idx| idx.find(root, &variant).cloned())? {
                added.push(item.for_ui(root));
                continue;
            }
            let item = validation::inspect(app, &settings, &variant)?;
            let stored = change(|idx| {
                idx.insert(root, item);
                Ok(idx.find(root, &variant).unwrap().clone())
            })?;
            added.push(stored.for_ui(root));
        }
    }
    validation::schedule(added.iter().map(|i| i.path.clone()).collect())?;
    Ok(added)
}

#[tauri::command]
pub(crate) async fn history_add(
    app_handle: AppHandle,
    paths: Vec<String>,
) -> Result<Vec<Item>, String> {
    tauri::async_runtime::spawn_blocking(move || add(&app_handle, paths))
        .await
        .map_err(|e| e.to_string())?
}

pub(crate) fn on_copy_created(app: &AppHandle, path: &str) {
    if let Err(e) = add(app, vec![path.to_owned()]) {
        report(app, e);
    }
}

#[tauri::command]
pub(crate) async fn history_relocate(old: String, new: String) -> Result<Vec<Item>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let _permit = data_write_guard()?;
        let root = root()?;
        let new = source(&new);
        validate_source(new)?;
        let items: Vec<_> = change(|idx| {
            let old = idx.find(root, &old).ok_or("Not in history")?.path.clone();
            idx.rename(root, source(&old), new, true)?;
            Ok(idx
                .items
                .iter()
                .filter(|i| source(&i.path) == new)
                .cloned()
                .map(|i| i.for_ui(root))
                .collect())
        })?;
        validation::schedule(items.iter().map(|i| i.path.clone()).collect())?;
        Ok(items)
    })
    .await
    .map_err(|e| e.to_string())?
}

// Missing originals and copy-only entries still reserve their destination on disk.
pub(crate) fn check_destination(old: &Path, new: &Path) -> Result<(), String> {
    let root = root()?;
    read(|idx| idx.check_destination(root, &old.to_string_lossy(), &new.to_string_lossy()))?
}

pub(crate) fn sync_paths(
    renames: Option<&HashMap<String, String>>,
    deletions: Option<&HashSet<String>>,
    folder: Option<(&str, &str)>,
) {
    let Ok(root) = root() else {
        return;
    };
    let result = change(|idx| {
        if let Some(map) = renames {
            for (old, new) in map {
                idx.rename(root, old, new, false)?;
            }
        }
        if let Some((old, new)) = folder {
            let paths: HashSet<_> = idx
                .items
                .iter()
                .map(|i| source(&i.path).to_owned())
                .collect();
            for path in paths {
                if let Ok(rest) = Path::new(&path).strip_prefix(old) {
                    idx.rename(
                        root,
                        &path,
                        &Path::new(new).join(rest).to_string_lossy(),
                        true,
                    )?;
                }
            }
        }
        if let Some(deleted) = deletions {
            let keys = idx
                .items
                .iter()
                .filter(|i| {
                    deleted.iter().any(|d| {
                        normalized(root, d) == normalized(root, &i.path)
                            || Path::new(source(&i.path)).starts_with(d)
                    })
                })
                .map(|i| normalized(root, &i.path))
                .collect();
            idx.remove(root, &keys);
        }
        Ok(())
    });
    if let Err(e) = result {
        log::error!("History path update failed: {e}");
    }
}

pub(crate) fn on_thumbnail_generated(app: &AppHandle, path: &str, small: &Path, medium: &Path) {
    let result = (|| -> Result<(), String> {
        let root = root()?;
        if !read(|idx| idx.find(root, path).is_some())? {
            return Ok(());
        }
        let _permit = data_write_guard()?;
        let bytes = [small, medium].map(fs::read);
        let edit_hash = validation::edit_hash(path)?;
        let ready = change(|idx| {
            let key = normalized(root, path);
            let Some(item) = idx
                .items
                .iter_mut()
                .find(|i| normalized(root, &i.path) == key)
            else {
                return Ok(None);
            };
            directory(root, Some("thumbs"))?;
            for (to, data) in thumbs(root, path).into_iter().zip(bytes) {
                files::write_file_atomic(&to, &data.map_err(|e| e.to_string())?)
                    .map_err(|e| e.to_string())?;
            }
            let newly_ready = !item.thumbnail_ready;
            item.thumbnail_ready = true;
            item.edit_hash = edit_hash;
            Ok(newly_ready.then(|| item.clone().for_ui(root)))
        })?;
        if let Some(item) = ready {
            let _ = app.emit("history-item-updated", item);
        }
        validation::schedule(vec![path.to_owned()])
    })();
    if let Err(e) = result {
        log::warn!("History thumbnail sync: {e}");
    }
}
