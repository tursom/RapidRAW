//! Desktop data-location adapter. All path/deletion authority lives in storage_location_core.
//! Frontend contract: flush pending writes, confirm the returned plan, then start its opaque id.

use crate::storage_location_core::{
    CopyPlan, DefaultDirectories, Mode, PendingCleanup, Pointer, ReadPointer, StorageLocationCore,
    Target, TargetState,
};
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};
use tauri::{Emitter, Manager, utils::config::AppDirectoriesOverride};

static SERVICE: OnceLock<Service> = OnceLock::new();
static RESTARTING: AtomicBool = AtomicBool::new(false);
static WRITES: Mutex<WriteGate> = Mutex::new(WriteGate {
    readers: 0,
    frozen: false,
});
type FlushHook = fn(&tauri::AppHandle) -> Result<(), String>;
static FLUSH_HOOKS: Mutex<Vec<FlushHook>> = Mutex::new(Vec::new());
const PLAN_TTL: Duration = Duration::from_secs(300);

struct WriteGate {
    readers: usize,
    frozen: bool,
}

/// Sendable permit, suitable for holding across async export/AI/import operations as well as
/// synchronous persistence. Register work before spawning it, keep the permit until it finishes.
/// Existing work is never cancelled by migration: freeze fails while any permit is alive.
pub struct DataWriteGuard;
impl Drop for DataWriteGuard {
    fn drop(&mut self) {
        lock(&WRITES).readers -= 1;
    }
}

pub fn data_write_guard() -> Result<DataWriteGuard, String> {
    {
        let mut gate = lock(&WRITES);
        if gate.frozen {
            return Err("Data migration is in progress; wait for restart".into());
        }
        gate.readers += 1;
    }
    let permit = DataWriteGuard;
    if let Some(state) = SERVICE.get() {
        // Never recreate a missing custom root, or redirect a failed write to OS defaults.
        if state.active_mode == Mode::Custom {
            state
                .core
                .validate_active_root(&state.active_root, state.active_mode)
                .map_err(|e| format!("Data drive unavailable: {e}"))?;
        }
    }
    Ok(permit)
}

/// Bootstrap only the OS default root. A disconnected custom root is never recreated.
pub fn ensure_data_root(root: &Path) -> Result<(), String> {
    let _write = data_write_guard()?;
    if let Some(state) = SERVICE.get() {
        if !crate::storage_location_core::same_location(root, &state.active_root) {
            return Err("Unexpected application data directory".into());
        }
        if state.active_mode == Mode::Custom {
            return state
                .core
                .validate_active_root(root, Mode::Custom)
                .map_err(|e| e.to_string());
        }
    }
    std::fs::create_dir_all(root).map_err(|e| e.to_string())
}

/// Create one child without recursive creation of a potentially disconnected custom root.
pub fn ensure_data_subdirectory(root: &Path, name: &str) -> Result<PathBuf, String> {
    let _write = data_write_guard()?;
    if Path::new(name).components().count() != 1
        || !matches!(
            Path::new(name).components().next(),
            Some(std::path::Component::Normal(_))
        )
    {
        return Err("Expected a single application subdirectory name".into());
    }
    ensure_data_root(root)?;
    let path = root.join(name);
    crate::storage_location_core::validate_local_path(&path).map_err(|e| e.to_string())?;
    match std::fs::create_dir(&path) {
        Ok(()) => Ok(path),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && path.is_dir() => Ok(path),
        Err(e) => Err(e.to_string()),
    }
}

struct WriteFreeze;
impl WriteFreeze {
    fn acquire() -> Result<Self, String> {
        let mut gate = lock(&WRITES);
        if gate.frozen || gate.readers != 0 {
            return Err(
                "Wait for pending data writes, imports, export and AI tasks to finish".into(),
            );
        }
        gate.frozen = true;
        Ok(Self)
    }
}
impl Drop for WriteFreeze {
    fn drop(&mut self) {
        lock(&WRITES).frozen = false;
    }
}

/// Task 8 registers its history debounce flush here. Hooks run before freezing writes; an error
/// aborts migration. No history implementation or rrdata rewriting is performed in this module.
#[allow(dead_code)] // Task 8 extension; no history writer exists yet.
pub fn register_flush_hook(hook: FlushHook) {
    lock(&FLUSH_HOOKS).push(hook);
}

struct Service {
    core: StorageLocationCore,
    active_root: PathBuf,
    active_mode: Mode,
    active_pointer: Option<ReadPointer>,
    first_run_parent: Mutex<Option<PathBuf>>,
    prepared: Mutex<Option<Prepared>>,
    operation: Mutex<()>,
    busy: AtomicBool,
    cancelled: Arc<AtomicBool>,
    /// Cancellation and pointer commit share this lock: cancellation accepted before commit
    /// cannot later turn into success. After commit the response explicitly rejects cancellation.
    commit: Mutex<bool>,
    started: AtomicBool,
}

struct Prepared {
    id: String,
    target: Target,
    copy: Option<CopyPlan>,
    first_run: bool,
    pointer: Option<ReadPointer>,
    created: Instant,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LocationInfo {
    current_path: PathBuf,
    custom: bool,
    bytes: u64,
    first_run_parent: Option<PathBuf>,
    first_run_target: Option<PathBuf>,
    pending_cleanup: Option<PendingCleanup>,
    busy: bool,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LocationPlan {
    id: String,
    from: PathBuf,
    to: PathBuf,
    bytes: u64,
    existing: bool,
    removable: bool,
    first_run: bool,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MigrationProgress {
    phase: String,
    copied_bytes: u64,
    total_bytes: u64,
    /// Set on a failure/cancellation after publication. Complete data is retained, pointer/source
    /// remain unchanged. Prepare again and explicitly confirm the retained existing target.
    #[serde(skip_serializing_if = "Option::is_none")]
    published_target: Option<PathBuf>,
}

fn service() -> Result<&'static Service, String> {
    SERVICE
        .get()
        .ok_or_else(|| "Data storage is unavailable on this platform".into())
}
fn lock<T>(value: &Mutex<T>) -> MutexGuard<'_, T> {
    value.lock().unwrap_or_else(|poison| poison.into_inner())
}
fn operation(state: &Service) -> Result<MutexGuard<'_, ()>, String> {
    state
        .operation
        .try_lock()
        .map_err(|_| "Another data-location operation is in progress".into())
}
fn require_not_restarting() -> Result<(), String> {
    if restarting() {
        Err("The application is restarting".into())
    } else {
        Ok(())
    }
}

/// Before Builder::build, including headless exports. Caller prints errors and exits with code 2
/// in headless mode. An unavailable or invalid custom pointer never falls back to a default root.
pub fn apply(context: &mut tauri::Context<tauri::Wry>, headless: bool) -> Result<(), String> {
    let identifier = &context.config().identifier;
    let data = dirs::data_dir()
        .ok_or("Cannot resolve the default data directory")?
        .join(identifier);
    let config = dirs::config_dir()
        .ok_or("Cannot resolve the configuration directory")?
        .join(identifier);
    let cache = dirs::cache_dir()
        .ok_or("Cannot resolve the cache directory")?
        .join(identifier);
    let local = dirs::data_local_dir()
        .ok_or("Cannot resolve local application data")?
        .join(identifier);
    #[cfg(target_os = "macos")]
    let logs = dirs::home_dir()
        .ok_or("Cannot resolve the home directory")?
        .join("Library/Logs")
        .join(identifier);
    #[cfg(not(target_os = "macos"))]
    let logs = local.join("logs");
    let mut disposable = Vec::new();
    for candidate in [cache, local, logs] {
        if !crate::storage_location_core::paths_overlap(&candidate, &data)
            && !disposable
                .iter()
                .any(|p: &PathBuf| crate::storage_location_core::path_is_within(&candidate, p))
        {
            disposable
                .retain(|p: &PathBuf| !crate::storage_location_core::path_is_within(p, &candidate));
            disposable.push(candidate);
        }
    }
    let executable = crate::storage_location_core::local_path(
        &std::env::current_exe().map_err(|e| e.to_string())?,
    );
    let core = StorageLocationCore::new(
        DefaultDirectories {
            data: data.clone(),
            disposable,
        },
        vec![installation_directory(&executable)?],
        vec![],
    )
    .map_err(|e| e.to_string())?
    .with_pointer_directory(config)
    .map_err(|e| e.to_string())?;
    let pointer_existed = core
        .pointer_path()
        .try_exists()
        .map_err(|e| e.to_string())?;
    let pointer = load_or_recover(&core, headless)?;
    let (active_root, active_mode) = pointer
        .as_ref()
        .map(|p| (p.value().root.clone(), p.value().mode))
        .unwrap_or((data.clone(), Mode::Default));
    context.config_mut().app.app_directories_override = match active_mode {
        Mode::Custom => Some(AppDirectoriesOverride::Root(active_root.clone())),
        Mode::Default => None,
    };
    let first_run_parent = if cfg!(windows)
        && !headless
        && !pointer_existed
        && !data
            .join("settings.json")
            .try_exists()
            .map_err(|e| e.to_string())?
        && !core.has_user_data().map_err(|e| e.to_string())?
    {
        suggested_first_run_parent()
    } else {
        None
    };
    SERVICE
        .set(Service {
            core,
            active_root,
            active_mode,
            active_pointer: pointer,
            first_run_parent: Mutex::new(first_run_parent),
            prepared: Mutex::new(None),
            operation: Mutex::new(()),
            busy: AtomicBool::new(false),
            cancelled: Arc::new(AtomicBool::new(false)),
            commit: Mutex::new(false),
            started: AtomicBool::new(false),
        })
        .map_err(|_| "Data storage was initialized twice".to_string())
}

fn installation_directory(executable: &Path) -> Result<PathBuf, String> {
    #[cfg(target_os = "macos")]
    for ancestor in executable.ancestors() {
        if ancestor
            .extension()
            .is_some_and(|extension| extension == "app")
        {
            return Ok(ancestor.to_path_buf());
        }
    }
    executable
        .parent()
        .map(Path::to_path_buf)
        .ok_or_else(|| "Cannot resolve the installation directory".into())
}

fn load_or_recover(
    core: &StorageLocationCore,
    headless: bool,
) -> Result<Option<ReadPointer>, String> {
    loop {
        match core.read_pointer() {
            Ok(pointer) => return Ok(pointer),
            Err(error) => {
                if headless {
                    return Err(format!("Data folder unavailable: {error}"));
                }
                // Raw JSON is only used for display. Never reuse unvalidated pending cleanup paths
                // or other fields as authority when repairing an invalid/unavailable pointer.
                let raw = std::fs::read(core.pointer_path())
                    .ok()
                    .and_then(|bytes| serde_json::from_slice::<Pointer>(&bytes).ok());
                let folder = raw
                    .as_ref()
                    .map(|p| p.root.display().to_string())
                    .unwrap_or_default();
                let choice = rfd::MessageDialog::new()
                    .set_title("Data folder unavailable / 找不到数据文件夹")
                    .set_description(format!("{folder}\n\n{error}\n\nReconnect the data drive, retry, or select a folder containing RapidRAW data.\n请接回数据盘后重试，或选择已有 RapidRAW 数据的文件夹。"))
                    .set_buttons(rfd::MessageButtons::YesNoCancelCustom("Retry / 重试".into(), "Choose folder / 选择文件夹".into(), "Exit / 退出".into()))
                    .show();
                match choice {
                    rfd::MessageDialogResult::Yes => continue,
                    rfd::MessageDialogResult::Custom(ref text) if text == "Retry / 重试" => {
                        continue;
                    }
                    rfd::MessageDialogResult::No | rfd::MessageDialogResult::Custom(_) => {
                        if matches!(choice, rfd::MessageDialogResult::Custom(ref text) if text != "Choose folder / 选择文件夹")
                        {
                            return Err("Data folder selection cancelled".into());
                        }
                        if let Some(folder) = rfd::FileDialog::new()
                            .set_title("Select RapidRAW data folder / 选择数据文件夹")
                            .pick_folder()
                        {
                            let result = (|| {
                                let folder = crate::storage_location_core::local_path(&folder);
                                let target = core
                                    .select_custom_target(&folder, &[])
                                    .map_err(|e| e.to_string())?;
                                if target.state() != TargetState::ExistingData {
                                    return Err("Select a folder containing a valid .rapidraw-data marker / 请选择已有数据的文件夹".to_string());
                                }
                                let confirmed = rfd::MessageDialog::new()
                                    .set_title("Use existing RapidRAW data / 使用已有数据")
                                    .set_description(target.root().display().to_string())
                                    .set_buttons(rfd::MessageButtons::OkCancel)
                                    .show();
                                if confirmed != rfd::MessageDialogResult::Ok {
                                    return Ok(());
                                }
                                let pointer = core
                                    .use_existing_target(&target, true)
                                    .map_err(|e| e.to_string())?;
                                core.write_pointer(&pointer).map_err(|e| e.to_string())
                            })();
                            if let Err(error) = result {
                                rfd::MessageDialog::new()
                                    .set_title("RapidRAW TBT")
                                    .set_description(error)
                                    .show();
                            }
                        }
                    }
                    _ => return Err("Data folder selection cancelled".into()),
                }
            }
        }
    }
}

#[cfg(windows)]
fn suggested_first_run_parent() -> Option<PathBuf> {
    use std::os::windows::ffi::OsStrExt;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetDriveTypeW(root: *const u16) -> u32;
    }
    let system = PathBuf::from(format!(
        "{}\\",
        std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into())
    ));
    sysinfo::Disks::new_with_refreshed_list()
        .into_iter()
        .filter(|disk| {
            let wide: Vec<u16> = disk
                .mount_point()
                .as_os_str()
                .encode_wide()
                .chain(Some(0))
                .collect();
            // SAFETY: NUL-terminated path valid for this call. DRIVE_FIXED excludes remote/RAM/CD.
            !disk.is_removable()
                && unsafe { GetDriveTypeW(wide.as_ptr()) } == 3
                && !crate::storage_location_core::paths_overlap(disk.mount_point(), &system)
        })
        .max_by_key(|disk| disk.available_space())
        .map(|disk| disk.mount_point().to_path_buf())
}
#[cfg(not(windows))]
fn suggested_first_run_parent() -> Option<PathBuf> {
    None
}

fn tree_bytes(root: &Path) -> Result<u64, String> {
    if !root.try_exists().map_err(|e| e.to_string())? {
        return Ok(0);
    }
    let mut total = 0u64;
    for entry in walkdir::WalkDir::new(root).follow_links(false) {
        let entry = entry.map_err(|e| e.to_string())?;
        if entry.file_type().is_symlink() {
            return Err("Refusing a link in the data folder".into());
        }
        if entry.file_type().is_file() {
            total = total
                .checked_add(entry.metadata().map_err(|e| e.to_string())?.len())
                .ok_or("Data size overflow")?;
        }
    }
    Ok(total)
}
fn disk_for(path: &Path) -> Result<(u64, bool), String> {
    let disks = sysinfo::Disks::new_with_refreshed_list();
    disks
        .iter()
        .filter(|disk| crate::storage_location_core::path_is_within(path, disk.mount_point()))
        .max_by_key(|disk| disk.mount_point().components().count())
        .map(|disk| (disk.available_space(), disk.is_removable()))
        .ok_or_else(|| "Cannot determine free space on the destination disk".into())
}
fn pending_bytes(pointer: &Pointer) -> Result<u64, String> {
    pending_bytes_with(pointer, tree_bytes)
}

fn pending_bytes_with(
    pointer: &Pointer,
    measure: impl Fn(&Path) -> Result<u64, String>,
) -> Result<u64, String> {
    pointer.pending_cleanup.as_ref().map_or(Ok(0), |p| {
        let mut incomplete = false;
        let bytes = p
            .paths
            .iter()
            .try_fold(0u64, |sum, root| {
                match measure(root) {
                    Ok(bytes) => sum.checked_add(bytes).ok_or("Data size overflow"),
                    Err(error) => {
                        // Historical cleanup is optional; an offline/unreadable old root must
                        // not prevent migrating the healthy current dataset.
                        log::warn!(
                            "Cannot estimate retained old data at {}: {error}",
                            root.display()
                        );
                        incomplete = true;
                        Ok(sum)
                    }
                }
            })
            .map_err(str::to_string)?;
        Ok(if incomplete {
            bytes.max(p.bytes)
        } else {
            bytes
        })
    })
}
fn ensure_active(state: &Service) -> Result<(), String> {
    state
        .core
        .validate_active_root(&state.active_root, state.active_mode)
        .map_err(|e| e.to_string())?;
    let pointer = state.core.read_pointer().map_err(|e| e.to_string())?;
    if let Some(pointer) = pointer {
        if pointer.value().mode != state.active_mode
            || !crate::storage_location_core::same_location(
                &pointer.value().root,
                &state.active_root,
            )
        {
            return Err(
                "The fixed pointer no longer matches this process; restart before continuing"
                    .into(),
            );
        }
    } else if state.active_pointer.is_some() || state.active_mode == Mode::Custom {
        return Err("The fixed pointer disappeared; reconnect the data drive".into());
    }
    Ok(())
}
fn info() -> Result<LocationInfo, String> {
    let state = service()?;
    ensure_active(state)?;
    let first_run_parent = lock(&state.first_run_parent).clone();
    let pointer = state.core.read_pointer().map_err(|e| e.to_string())?;
    Ok(LocationInfo {
        current_path: state.active_root.clone(),
        custom: state.active_mode == Mode::Custom,
        bytes: tree_bytes(&state.active_root)?,
        first_run_target: first_run_parent.as_ref().map(|p| p.join("RapidRAW Data")),
        first_run_parent,
        pending_cleanup: pointer.and_then(|p| p.value().pending_cleanup.clone()),
        busy: state.busy.load(Ordering::Acquire),
    })
}
#[tauri::command]
pub async fn storage_location_info() -> Result<LocationInfo, String> {
    tauri::async_runtime::spawn_blocking(info)
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn storage_location_prepare(
    folder: Option<String>,
    restore_default: bool,
) -> Result<LocationPlan, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = service()?;
        let _operation = operation(state)?;
        require_not_restarting()?;
        ensure_active(state)?;
        if state.busy.load(Ordering::Acquire) {
            return Err("A data migration is already running".into());
        }
        *lock(&state.prepared) = None;
        if restore_default {
            state
                .core
                .recover_default_restore()
                .map_err(|e| e.to_string())?;
        }
        let pointer = state.core.read_pointer().map_err(|e| e.to_string())?;
        let sources = vec![state.active_root.clone()];
        let target = if restore_default {
            state.core.default_target(&sources)
        } else {
            state.core.select_custom_target(
                &crate::storage_location_core::local_path(Path::new(
                    folder.as_deref().ok_or("Choose a destination folder")?,
                )),
                &sources,
            )
        }
        .map_err(|e| e.to_string())?;
        let (available, removable) = disk_for(target.root())?;
        let copy = if matches!(target.state(), TargetState::New | TargetState::PointerOnly) {
            let plan = state
                .core
                .plan_copy(
                    &state.active_root,
                    state.active_mode,
                    &target,
                    &AtomicBool::new(false),
                )
                .map_err(|e| e.to_string())?;
            if available
                < plan
                    .manifest()
                    .required_free_bytes()
                    .map_err(|e| e.to_string())?
            {
                return Err(
                    "Not enough free space: migration requires 110% of the copied data size".into(),
                );
            }
            Some(plan)
        } else {
            None
        };
        state
            .core
            .check_pointer(pointer.as_ref())
            .map_err(|e| e.to_string())?;
        let id = uuid::Uuid::new_v4().to_string();
        let first_run = lock(&state.first_run_parent).is_some();
        let response = LocationPlan {
            id: id.clone(),
            from: state.active_root.clone(),
            to: target.root().to_path_buf(),
            bytes: copy.as_ref().map(|p| p.manifest().bytes()).unwrap_or(0),
            existing: copy.is_none(),
            removable,
            first_run,
        };
        *lock(&state.prepared) = Some(Prepared {
            id,
            target,
            copy,
            first_run,
            pointer,
            created: Instant::now(),
        });
        Ok(response)
    })
    .await
    .map_err(|e| e.to_string())?
}

fn ensure_idle(app: &tauri::AppHandle) -> Result<(), String> {
    let state = app.state::<crate::AppState>();
    if !lock(&state.active_ai_tasks).is_empty() || lock(&state.export_task_token).is_some() {
        return Err("Wait for export and AI tasks to finish before changing data location".into());
    }
    // The status fields are private to ai_jobs. Fail closed if its serialized API changes.
    let jobs =
        serde_json::to_value(crate::ai_jobs::get_ai_jobs_status()).map_err(|e| e.to_string())?;
    let current = jobs
        .get("current")
        .ok_or("Cannot determine current AI job")?;
    let queued = jobs
        .get("queued")
        .and_then(serde_json::Value::as_u64)
        .ok_or("Cannot determine queued AI jobs")?;
    if !current.is_null() || queued != 0 {
        return Err("Wait for queued AI tasks to finish before changing data location".into());
    }
    Ok(())
}
struct BusyGuard(&'static Service);
impl Drop for BusyGuard {
    fn drop(&mut self) {
        self.0.busy.store(false, Ordering::Release);
    }
}

fn emit_progress(
    app: &tauri::AppHandle,
    phase: &str,
    copied: u64,
    total: u64,
    published: Option<PathBuf>,
) {
    let _ = app.emit(
        "storage-location-progress",
        MigrationProgress {
            phase: phase.into(),
            copied_bytes: copied,
            total_bytes: total,
            published_target: published,
        },
    );
}

#[tauri::command]
pub async fn storage_location_start(
    id: String,
    app_handle: tauri::AppHandle,
) -> Result<(), String> {
    let state = service()?;
    // Check synchronously before any migration state is set. Running tasks are not interrupted.
    ensure_idle(&app_handle)?;
    if state
        .busy
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return Err("A data migration is already running".into());
    }
    {
        let _commit = lock(&state.commit);
        state.cancelled.store(false, Ordering::Release);
    }
    // Acknowledge token reset on every path, including switching to existing data.
    emit_progress(&app_handle, "ready", 0, 0, None);
    let error_app = app_handle.clone();
    let terminal = Arc::new(AtomicBool::new(false));
    let worker_terminal = Arc::clone(&terminal);
    let outcome = tauri::async_runtime::spawn_blocking(move || {
        let guard = BusyGuard(state);
        let _operation = operation(state)?;
        require_not_restarting()?;
        ensure_active(state)?;
        ensure_idle(&app_handle)?;
        let app_state = app_handle.state::<crate::AppState>();
        let ai_guard = app_state.ai_init_lock.try_lock().map_err(|_| "Wait for AI initialization or model downloads to finish")?;
        let prepared = lock(&state.prepared).take().ok_or("The migration plan expired; choose the folder again")?;
        if prepared.id != id || prepared.created.elapsed() > PLAN_TTL {
            return Err("The migration plan changed or expired; choose the folder again".into());
        }
        state.core.check_pointer(prepared.pointer.as_ref()).map_err(|e| e.to_string())?;
        for hook in lock(&FLUSH_HOOKS).clone() { hook(&app_handle)?; }
        let freeze = WriteFreeze::acquire()?;
        let process_lease = crate::storage_process_lock::exclusive()?;
        ensure_idle(&app_handle)?;
        let mut published = false;
        let result = (|| {
            let automatic = prepared.first_run && state.core.only_startup_settings(&state.active_root, state.active_mode).map_err(|e| e.to_string())?;
            let mut next = if let Some(prepared_copy) = prepared.copy.as_ref() {
                if let Some(stale) = state.core.inspect_stale_incoming(&prepared.target).map_err(|e| e.to_string())? {
                    state.core.discard_stale_incoming(&stale).map_err(|e| e.to_string())?;
                }
                let (available, _) = disk_for(prepared_copy.target())?;
                // Frontend flushed after prepare. Scan again under the writer freeze.
                let copy = state.core.plan_copy(prepared_copy.source(), state.active_mode, &prepared.target, &state.cancelled).map_err(|e| e.to_string())?;
                let outcome = state.core.copy_to_target(&copy, available, &state.cancelled, |p| {
                    emit_progress(&app_handle, &format!("{:?}", p.phase).to_lowercase(), p.copied_bytes, p.total_bytes, None);
                });
                match outcome {
                    Ok(pointer) => { published = true; pointer }
                    Err(error) => {
                        published = matches!(error, crate::storage_location_core::Error::Published { .. });
                        return Err(error.to_string());
                    }
                }
            } else {
                if state.cancelled.load(Ordering::Acquire) { return Err("Migration cancelled".into()); }
                state.core.use_existing_target(&prepared.target, true).map_err(|e| e.to_string())?
            };
            let retained_estimate = prepared.pointer.as_ref().and_then(|p| p.value().pending_cleanup.as_ref()).map_or(0, |p| p.bytes);
            state.core.attach_previous_cleanup(&mut next, prepared.pointer.as_ref(), retained_estimate, !prepared.first_run).map_err(|e| e.to_string())?;
            let bytes = pending_bytes(&next)?;
            if let Some(pending) = next.pending_cleanup.as_mut() {
                pending.bytes = bytes;
                // The first-run modal was offered only when apply found no user data. Conservatively
                // disable automatic cleanup if any files other than startup settings appeared.
                pending.automatic = automatic;
            }
            let mut committed = lock(&state.commit);
            if state.cancelled.load(Ordering::Acquire) { return Err("Migration cancelled before pointer commit".into()); }
            state.core.check_pointer(prepared.pointer.as_ref()).map_err(|e| e.to_string())?;
            let directory = state.core.pointer_path().parent().ok_or("Invalid pointer directory")?.to_path_buf();
            std::fs::create_dir_all(directory).map_err(|e| e.to_string())?;
            if let Err(error) = state.core.write_pointer_checked(&next, prepared.pointer.as_ref()) {
                if !matches!(error, crate::storage_location_core::Error::PointerCommitted(_))
                    && !state.core.read_pointer().ok().flatten().is_some_and(|p| p.value() == &next) {
                    return Err(error.to_string());
                }
                log::warn!("Data-location pointer committed but directory sync failed: {error}");
            }
            *committed = true;
            RESTARTING.store(true, Ordering::Release);
            Ok(())
        })();
        if let Err(error) = result {
            let phase = if state.cancelled.load(Ordering::Acquire) { "cancelled" } else { "failed" };
            let retained = published.then(|| prepared.target.root().to_path_buf());
            emit_progress(&app_handle, phase, 0, 0, retained);
            worker_terminal.store(true, Ordering::Release);
            return Err(if published { format!("{error}. Complete target retained at {}; source and pointer unchanged. Prepare again and confirm the existing target to retry.", prepared.target.root().display()) } else { error });
        }
        // Keep writes blocked through the old process's entire shutdown. Tauri's Exit event
        // releases the single-instance plugin resources before it starts the replacement process.
        std::mem::forget(freeze);
        std::mem::forget(process_lease);
        std::mem::forget(guard);
        std::mem::forget(ai_guard);
        emit_progress(&app_handle, "restarting", 0, 0, None);
        app_handle.request_restart();
        Ok(())
    }).await.map_err(|e| e.to_string()).and_then(|result| result);
    if outcome.is_err() && !terminal.load(Ordering::Acquire) {
        emit_progress(&error_app, "failed", 0, 0, None);
    }
    outcome
}

#[tauri::command]
pub fn storage_location_cancel() -> Result<(), String> {
    let state = service()?;
    let committed = lock(&state.commit);
    if *committed {
        return Err("The data location is committed; restart is already in progress".into());
    }
    state.cancelled.store(true, Ordering::Release);
    Ok(())
}
#[tauri::command]
pub fn storage_location_stay_default() -> Result<(), String> {
    let state = service()?;
    let _operation = operation(state)?;
    require_not_restarting()?;
    if state.active_mode != Mode::Default
        || state.busy.load(Ordering::Acquire)
        || lock(&state.first_run_parent).is_none()
    {
        return Err("The first-run choice is unavailable".into());
    }
    ensure_active(state)?;
    state
        .core
        .write_pointer_checked(
            &Pointer::new(Mode::Default, state.active_root.clone()),
            state.active_pointer.as_ref(),
        )
        .map_err(|e| e.to_string())?;
    *lock(&state.first_run_parent) = None;
    *lock(&state.prepared) = None;
    Ok(())
}

fn cleanup(delete: bool, automatic_only: bool) -> Result<LocationInfo, String> {
    let state = service()?;
    let _operation = operation(state)?;
    require_not_restarting()?;
    ensure_active(state)?;
    if !state.started.load(Ordering::Acquire) || state.busy.load(Ordering::Acquire) {
        return Err(
            "Wait until the new application has started and the migration has finished".into(),
        );
    }
    if let Some(read) = state.core.read_pointer().map_err(|e| e.to_string())? {
        // A pointer written by this process cannot authorize old-root deletion before a restart.
        if state
            .active_pointer
            .as_ref()
            .map(ReadPointer::value)
            .map(|p| (&p.root, p.mode))
            != Some((&read.value().root, read.value().mode))
        {
            return Err("Cleanup requires the new process to load the committed pointer".into());
        }
        let mut pointer = read.value().clone();
        if automatic_only
            && !pointer
                .pending_cleanup
                .as_ref()
                .is_some_and(|p| p.automatic)
        {
            return info();
        }
        if delete {
            let _process_lease = crate::storage_process_lock::exclusive()?;
            let plan = state.core.plan_cleanup(&read).map_err(|e| e.to_string())?;
            log::info!(
                "Confirmed old-data cleanup: {} directories, estimated {} bytes, ask={}",
                plan.paths().count(),
                plan.bytes(),
                plan.ask()
            );
            state
                .core
                .execute_cleanup(&plan)
                .map_err(|e| e.to_string())?;
            pointer.pending_cleanup = None;
        } else if let Some(pending) = pointer.pending_cleanup.as_mut() {
            pending.ask = false;
            pending.automatic = false;
        }
        state
            .core
            .write_pointer_checked(&pointer, Some(&read))
            .map_err(|e| e.to_string())?;
    }
    info()
}
#[tauri::command]
pub async fn storage_location_cleanup(delete: bool) -> Result<LocationInfo, String> {
    tauri::async_runtime::spawn_blocking(move || cleanup(delete, false))
        .await
        .map_err(|e| e.to_string())?
}
#[tauri::command]
pub fn storage_location_open(app_handle: tauri::AppHandle) -> Result<(), String> {
    let _ = app_handle;
    let state = service()?;
    ensure_active(state)?;
    // show_in_finder(String) reveals the entry in its parent (including on Linux). This action
    // opens the directory itself; pass a literal argument rather than shell command text.
    #[cfg(windows)]
    let program = "explorer";
    #[cfg(target_os = "macos")]
    let program = "open";
    #[cfg(not(any(windows, target_os = "macos")))]
    let program = "xdg-open";
    std::process::Command::new(program)
        .arg(&state.active_root)
        .spawn()
        .map_err(|e| e.to_string())?;
    Ok(())
}
pub fn frontend_ready(app: &tauri::AppHandle) {
    let Some(state) = SERVICE.get() else {
        return;
    };
    if state.started.swap(true, Ordering::AcqRel) {
        return;
    }
    let app = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        if let Err(error) = cleanup(true, true) {
            log::warn!("Automatic first-run old-data cleanup did not complete: {error}");
            let _ = app.emit("storage-location-error", error);
        }
    });
}
pub fn restarting() -> bool {
    RESTARTING.load(Ordering::Acquire)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn storage_estimate_keeps_history_without_requiring_old_drive_access() {
        let mut pointer = Pointer::new(Mode::Default, PathBuf::from("current"));
        pointer.pending_cleanup = Some(PendingCleanup {
            paths: vec![
                PathBuf::from("offline-history"),
                PathBuf::from("old-current"),
            ],
            custom_markers: Default::default(),
            bytes: 900,
            ask: true,
            automatic: false,
        });
        assert_eq!(
            pending_bytes_with(&pointer, |path| {
                if path == Path::new("offline-history") {
                    Err("permission denied".into())
                } else {
                    Ok(100)
                }
            })
            .unwrap(),
            900
        );
        assert_eq!(pending_bytes_with(&pointer, |_| Ok(100)).unwrap(), 200);
        assert_eq!(pointer.pending_cleanup.as_ref().unwrap().paths.len(), 2);
    }

    #[test]
    fn writer_freeze_readiness_retention_and_missing_drive_are_safe() {
        let temp = tempfile::tempdir().unwrap();
        let base =
            crate::storage_location_core::local_path(&std::fs::canonicalize(temp.path()).unwrap());
        crate::storage_process_lock::initialize(&base.join(".data-use.lock")).unwrap();
        let data = base.join("config/id");
        std::fs::create_dir_all(&data).unwrap();
        std::fs::write(data.join("settings.json"), "old settings").unwrap();
        let destination = base.join("destination");
        std::fs::create_dir(&destination).unwrap();
        let core = StorageLocationCore::new(
            DefaultDirectories {
                data: data.clone(),
                disposable: vec![],
            },
            vec![base.join("install")],
            vec![],
        )
        .unwrap();
        let target = core
            .select_custom_target(&destination, std::slice::from_ref(&data))
            .unwrap();
        let copy = core
            .plan_copy(&data, Mode::Default, &target, &AtomicBool::new(false))
            .unwrap();
        let mut pointer = core
            .copy_to_target(&copy, u64::MAX, &AtomicBool::new(false), |_| {})
            .unwrap();
        core.attach_previous_cleanup(&mut pointer, None, 1, false)
            .unwrap();
        pointer.pending_cleanup.as_mut().unwrap().automatic = true;
        core.write_pointer(&pointer).unwrap();
        let active_pointer = core.read_pointer().unwrap();
        let root = pointer.root.clone();
        assert!(
            SERVICE
                .set(Service {
                    core,
                    active_root: root.clone(),
                    active_mode: Mode::Custom,
                    active_pointer,
                    first_run_parent: Mutex::new(None),
                    prepared: Mutex::new(None),
                    operation: Mutex::new(()),
                    busy: AtomicBool::new(false),
                    cancelled: Arc::new(AtomicBool::new(false)),
                    commit: Mutex::new(false),
                    started: AtomicBool::new(false),
                })
                .is_ok()
        );
        let writer = data_write_guard().unwrap();
        // Send permits can follow the task onto a worker thread.
        let writer = std::thread::spawn(move || writer).join().unwrap();
        assert!(WriteFreeze::acquire().is_err());
        drop(writer);
        let freeze = WriteFreeze::acquire().unwrap();
        assert!(data_write_guard().is_err());
        assert!(WriteFreeze::acquire().is_err());
        drop(freeze);
        assert!(data_write_guard().is_ok());
        assert!(ensure_data_subdirectory(&root, "presets").is_ok());
        assert!(ensure_data_subdirectory(&root, "../elsewhere").is_err());

        // Neither automatic nor explicitly requested cleanup can run before frontend readiness.
        assert!(cleanup(true, true).is_err());
        assert!(cleanup(true, false).is_err());
        assert!(data.join("settings.json").is_file());
        service().unwrap().started.store(true, Ordering::Release);
        let kept = cleanup(false, false).unwrap();
        let pending = kept.pending_cleanup.unwrap();
        assert!(!pending.ask && !pending.automatic);
        cleanup(true, true).unwrap();
        assert!(data.join("settings.json").is_file());
        cleanup(true, false).unwrap();
        assert!(!data.join("settings.json").exists());
        assert!(
            data.join(crate::storage_location_core::POINTER_FILE)
                .is_file()
        );
        assert!(root.join("settings.json").is_file());

        // An inactive root with damaged proof must not prevent info/Keep on healthy active data.
        let state = service().unwrap();
        let old = base.join("inactive-custom");
        std::fs::create_dir(&old).unwrap();
        std::fs::write(old.join("keep"), "unproven old data").unwrap();
        let mut retained = state.core.read_pointer().unwrap().unwrap().value().clone();
        retained.pending_cleanup = Some(
            serde_json::from_value(serde_json::json!({
                "paths": [old], "bytes": 17, "ask": true, "automatic": true
            }))
            .unwrap(),
        );
        state.core.write_pointer(&retained).unwrap();
        assert!(info().unwrap().pending_cleanup.unwrap().ask);
        assert!(cleanup(true, true).is_err());
        assert_eq!(
            std::fs::read(old.join("keep")).unwrap(),
            b"unproven old data"
        );
        let kept = cleanup(false, false).unwrap().pending_cleanup.unwrap();
        assert!(!kept.ask && !kept.automatic);
        assert!(cleanup(true, false).is_err());
        // A replacement valid marker still cannot authorize legacy path-only deletion.
        std::fs::write(
            old.join(crate::storage_location_core::DATA_MARKER),
            serde_json::to_vec(&serde_json::json!({
                "version": 1, "application": "RapidRAW", "id": uuid::Uuid::new_v4()
            }))
            .unwrap(),
        )
        .unwrap();
        assert!(cleanup(true, false).is_err());
        assert!(info().is_ok());
        assert_eq!(
            std::fs::read(old.join("keep")).unwrap(),
            b"unproven old data"
        );

        storage_location_cancel().unwrap();
        assert!(service().unwrap().cancelled.load(Ordering::Acquire));
        *lock(&service().unwrap().commit) = true;
        assert!(storage_location_cancel().is_err());
        *lock(&service().unwrap().commit) = false;

        // Simulate unplugging the active custom tree. A new writer must fail without recreating it.
        let offline = base.join("offline");
        std::fs::rename(&root, &offline).unwrap();
        assert!(data_write_guard().is_err());
        assert!(ensure_data_root(&root).is_err());
        assert!(ensure_data_subdirectory(&root, "presets").is_err());
        assert!(info().is_err());
        assert!(!root.exists());
        std::fs::rename(&offline, &root).unwrap();
        assert!(data_write_guard().is_ok());
    }
}
