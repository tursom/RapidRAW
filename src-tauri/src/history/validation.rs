use super::*;
use crate::AppSettings;

static JOBS: OnceLock<mpsc::Sender<Vec<String>>> = OnceLock::new();

pub(super) fn start(app: AppHandle) -> Result<(), String> {
    let (tx, rx) = mpsc::channel::<Vec<String>>();
    JOBS.set(tx)
        .map_err(|_| "History worker already initialized")?;
    std::thread::Builder::new()
        .name("history-check".into())
        .spawn(move || {
            crate::image_preload::set_current_thread_background(true);
            for paths in rx {
                let settings = crate::load_settings(app.clone()).unwrap_or_default();
                for path in paths {
                    if let Err(e) = check(&app, &settings, &path) {
                        report(&app, e);
                    }
                }
            }
        })
        .map_err(|e| e.to_string())?;
    Ok(())
}

pub(super) fn schedule(paths: Vec<String>) -> Result<(), String> {
    if paths.is_empty() {
        return Ok(());
    }
    JOBS.get()
        .ok_or("History worker not ready")?
        .send(paths)
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub(crate) async fn history_revalidate(missing_only: Option<bool>) -> Result<(), String> {
    schedule(read(|idx| {
        idx.items
            .iter()
            .filter(|i| !missing_only.unwrap_or(false) || i.source_missing)
            .map(|i| i.path.clone())
            .collect()
    })?)
}

pub(super) fn edit_hash(path: &str) -> Result<Option<String>, String> {
    match fs::read(parse_virtual_path(path).1) {
        Ok(bytes) => Ok(Some(blake3::hash(&bytes).to_string())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.to_string()),
    }
}

pub(super) fn inspect(app: &AppHandle, settings: &AppSettings, path: &str) -> Result<Item, String> {
    let (src, sidecar) = parse_virtual_path(path);
    let meta = fs::metadata(&src).map_err(|e| e.to_string())?;
    let modified = meta
        .modified()
        .ok()
        .and_then(|m| m.duration_since(std::time::UNIX_EPOCH).ok())
        .unwrap_or_default();
    let image = files::build_image_file(
        app,
        settings,
        &src,
        path.to_owned(),
        &sidecar,
        sidecar.is_file(),
        modified.as_secs(),
        files::is_cloud_placeholder(&src),
    );
    let mut item = Item::new(root()?, image);
    item.source_stamp = Some(format!("{}:{}", meta.len(), modified.as_nanos()));
    item.edit_hash = edit_hash(path)?;
    Ok(item)
}

pub(super) fn needs_render(old: &Item, new: &Item) -> bool {
    !old.thumbnail_ready
        || old.edit_hash != new.edit_hash
        || old.fingerprint != new.fingerprint && old.fingerprint.is_some()
        || !old.imported() && old.source_stamp != new.source_stamp
}

fn check(app: &AppHandle, settings: &AppSettings, path: &str) -> Result<(), String> {
    let root = root()?;
    let Some(old) = read(|idx| idx.find(root, path).cloned())? else {
        return Ok(());
    };
    let src = Path::new(source(&old.path));
    let mut next = old.clone();
    let mut render = false;
    if !src.is_file() {
        if old.source_missing {
            return Ok(());
        }
        next.source_missing = true;
    } else {
        let fresh = inspect(app, settings, &old.path)?;
        next.image = fresh.image;
        next.edit_hash = fresh.edit_hash;
        next.source_stamp = fresh.source_stamp;
        next.source_missing = false;
        if !files::is_cloud_placeholder(src) {
            if old.fingerprint.is_none()
                || old.source_stamp != next.source_stamp
                || old.source_missing
            {
                next.fingerprint = Some(fingerprint(src).map_err(|e| e.to_string())?);
            }
            render = needs_render(&old, &next) || thumbs(root, path).iter().any(|p| !p.is_file());
            if render {
                next.thumbnail_ready = false;
            }
        }
    }
    if next == old && !render {
        return Ok(());
    }
    let _permit = data_write_guard()?;
    let Some(changed) = apply_check(&old, &next)? else {
        return Ok(());
    };
    if changed {
        let _ = app.emit("history-item-updated", next.for_ui(root));
    }
    if render {
        files::add_to_thumbnail_queue(&app.state::<crate::AppState>(), 1, app);
        files::regenerate_thumbnails(std::iter::once(old.path), app, settings, true);
    }
    Ok(())
}

// None means the snapshot went stale while checking the source drive. An unchanged
// entry may still need a thumbnail retry, but no index write or metadata event.
pub(super) fn apply_check(old: &Item, next: &Item) -> Result<Option<bool>, String> {
    access(|state| {
        let Some(item) = state.index.items.iter_mut().find(|i| i.path == old.path) else {
            return Ok(None);
        };
        if item != old {
            return Ok(None);
        }
        if item == next {
            return Ok(Some(false));
        }
        let permit = data_write_guard()?;
        item.clone_from(next);
        state.mark_dirty(permit);
        Ok(Some(true))
    })
}
