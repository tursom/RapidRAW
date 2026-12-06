//! Filesystem-only data-location core. No Tauri state or application data is opened implicitly.
//!
//! The adapter must supply OS-derived default/installation directories, stop all writers and
//! flush debounced saves before planning a migration, and hold the application's single-writer
//! lock until restart. Call `copy_to_target`, then `write_pointer`; copying never changes the
//! pointer or deletes the source. Only call cleanup after a successful restart and user consent.
//! Paths must be absolute and free of symlink/reparse components (including trusted paths).
//! This defends against accidental unsafe paths, not an adversary replacing ancestor directories
//! concurrently: fully race-proof traversal requires platform directory-handle APIs.

use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    ffi::OsString,
    fmt, fs,
    fs::{File, Metadata, OpenOptions},
    io::{self, Read, Write},
    path::{Component, Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::SystemTime,
};
use uuid::Uuid;
use walkdir::WalkDir;

pub const POINTER_FILE: &str = "data-location.json";
pub const DATA_MARKER: &str = ".rapidraw-data";
pub const DATA_FOLDER: &str = "RapidRAW Data";
const INCOMING_MARKER: &str = ".rapidraw-incoming";
const RESTORE_MARKER: &str = ".rapidraw-restore";
const BUFFER_SIZE: usize = 256 * 1024;
const MAX_JSON_SIZE: u64 = 1024 * 1024;

#[derive(Debug)]
pub enum Error {
    Io(io::Error),
    Invalid(String),
    AlreadyExists(PathBuf),
    Cancelled,
    SourceChanged(PathBuf),
    Verification(PathBuf),
    /// Pointer/source are unchanged. An owned default restore must be recovered before retry.
    RestoreInterrupted(Box<Error>),
    /// Atomic pointer replacement succeeded; only parent-directory durability sync failed.
    /// The old process must freeze writes and restart even if the target drive disappears now.
    PointerCommitted(Box<Error>),
    /// Rename committed, but syncing the destination's parent failed. The complete target is
    /// retained; the pointer and source are unchanged. Reinspect instead of retrying blindly.
    Published {
        root: PathBuf,
        durability: Box<Error>,
    },
    /// The primary error and failure to remove the owned staging tree. Nothing else is removed.
    Rollback {
        primary: Box<Error>,
        cleanup: Box<Error>,
    },
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => write!(f, "{e}"),
            Self::Invalid(s) => write!(f, "{s}"),
            Self::AlreadyExists(p) => write!(f, "destination already exists: {}", p.display()),
            Self::Cancelled => write!(f, "migration cancelled"),
            Self::SourceChanged(p) => write!(f, "source changed: {}", p.display()),
            Self::Verification(p) => write!(f, "verification failed: {}", p.display()),
            Self::RestoreInterrupted(e) => {
                write!(f, "default restore interrupted; recover before retry: {e}")
            }
            Self::PointerCommitted(e) => {
                write!(f, "pointer committed but directory sync failed: {e}")
            }
            Self::Published { root, durability } => write!(
                f,
                "complete target published at {}, but directory sync failed: {durability}",
                root.display()
            ),
            Self::Rollback { primary, cleanup } => {
                write!(f, "{primary}; owned incoming cleanup failed: {cleanup}")
            }
        }
    }
}
impl std::error::Error for Error {}
impl From<io::Error> for Error {
    fn from(value: io::Error) -> Self {
        Self::Io(value)
    }
}
pub type Result<T> = std::result::Result<T, Error>;
fn invalid(message: impl Into<String>) -> Error {
    Error::Invalid(message.into())
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    Default,
    Custom,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct PendingCleanup {
    pub paths: Vec<PathBuf>,
    /// Historical custom-root identities, captured when the active root is retired.
    /// Missing entries are legacy path-only history and never authorize custom deletion.
    #[serde(
        default,
        rename = "customMarkers",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub custom_markers: BTreeMap<PathBuf, Uuid>,
    pub bytes: u64,
    pub ask: bool,
    /// Only an explicitly identified empty first run may opt into deletion after restart.
    #[serde(default, skip_serializing_if = "is_false")]
    pub automatic: bool,
}

fn is_false(value: &bool) -> bool {
    !value
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Pointer {
    pub version: u32,
    pub mode: Mode,
    pub root: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_cleanup: Option<PendingCleanup>,
}

impl Pointer {
    pub fn new(mode: Mode, root: PathBuf) -> Self {
        Self {
            version: 1,
            mode,
            root,
            pending_cleanup: None,
        }
    }
}

/// Private construction ties cleanup authority to a pointer actually read from the fixed location.
#[derive(Debug, Clone)]
pub struct ReadPointer {
    value: Pointer,
    origin: PathBuf,
}
impl ReadPointer {
    pub fn value(&self) -> &Pointer {
        &self.value
    }
}

/// `data` is the settings/models/edits root. Others contain disposable local data/cache/logs.
/// If local_data equals data (macOS), omit it or pass it; duplicate roots are deduplicated.
#[derive(Debug, Clone)]
pub struct DefaultDirectories {
    pub data: PathBuf,
    pub disposable: Vec<PathBuf>,
}

#[derive(Debug, Clone)]
pub struct StorageLocationCore {
    defaults: DefaultDirectories,
    pointer_directory: PathBuf,
    forbidden: Vec<PathBuf>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct DataMarker {
    version: u32,
    application: String,
    id: Uuid,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct IncomingMarker {
    version: u32,
    application: String,
    operation: Uuid,
    target: PathBuf,
    source: PathBuf,
    source_mode: Mode,
    target_mode: Mode,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RestoreReceipt {
    owner: IncomingMarker,
    entries: Vec<PathBuf>,
    manifest: Manifest,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetState {
    New,
    /// OS default directory contains only the fixed pointer (or is empty).
    PointerOnly,
    /// Caller must obtain explicit confirmation, then use `use_existing_target`.
    ExistingData,
    /// Restoring defaults may use this directory only after explicit confirmation; never merge.
    ExistingDefault,
}

#[derive(Debug, Clone)]
pub struct Target {
    root: PathBuf,
    mode: Mode,
    state: TargetState,
    existing_manifest: Option<Manifest>,
    existing_marker: Option<DataMarker>,
}
impl Target {
    pub fn root(&self) -> &Path {
        &self.root
    }
    pub fn mode(&self) -> Mode {
        self.mode
    }
    pub fn state(&self) -> TargetState {
        self.state
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ManifestFile {
    pub relative_path: PathBuf,
    pub bytes: u64,
    pub blake3: String,
    modified: SystemTime,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Manifest {
    files: Vec<ManifestFile>,
    directories: Vec<PathBuf>,
    bytes: u64,
}
impl Manifest {
    pub fn files(&self) -> &[ManifestFile] {
        &self.files
    }
    pub fn bytes(&self) -> u64 {
        self.bytes
    }
    /// Integer ceiling of 110%, with overflow rejected.
    pub fn required_free_bytes(&self) -> Result<u64> {
        self.bytes
            .checked_add(self.bytes.div_ceil(10))
            .ok_or_else(|| invalid("size overflow"))
    }
}

#[derive(Debug, Clone)]
pub struct CopyPlan {
    source: PathBuf,
    source_mode: Mode,
    target: Target,
    manifest: Manifest,
}
impl CopyPlan {
    pub fn manifest(&self) -> &Manifest {
        &self.manifest
    }
    pub fn source(&self) -> &Path {
        &self.source
    }
    pub fn target(&self) -> &Path {
        &self.target.root
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    Copying,
    Verifying,
    CheckingSource,
    Publishing,
}
#[derive(Debug, Clone)]
#[allow(dead_code)] // Optional per-file progress for adapters; desktop UI currently shows bytes.
pub struct Progress {
    pub phase: Phase,
    pub relative_path: PathBuf,
    pub copied_bytes: u64,
    pub total_bytes: u64,
    pub completed_files: usize,
    pub total_files: usize,
}

/// A staged tree can be resumed only by discarding it after marker/target/source validation.
/// This is intentionally not deserializable and cannot name an arbitrary deletion path.
#[derive(Debug, Clone)]
pub struct StaleIncoming {
    path: PathBuf,
    marker: IncomingMarker,
}

#[derive(Debug, Clone)]
pub struct CleanupPlan {
    pointer: Pointer,
    entries: Vec<CleanupEntry>,
}
#[derive(Debug, Clone)]
struct CleanupEntry {
    root: PathBuf,
    marker: Option<DataMarker>,
    preserve_pointer: bool,
}
impl CleanupPlan {
    pub fn paths(&self) -> impl Iterator<Item = &Path> {
        self.entries.iter().map(|e| e.root.as_path())
    }
    pub fn bytes(&self) -> u64 {
        self.pointer.pending_cleanup.as_ref().map_or(0, |p| p.bytes)
    }
    pub fn ask(&self) -> bool {
        self.pointer.pending_cleanup.as_ref().is_some_and(|p| p.ask)
    }
}

impl StorageLocationCore {
    /// Supply installation directories from the executable/bundle, never from the frontend.
    /// Extra forbidden roots augment the platform system-directory denylist.
    pub fn new(
        defaults: DefaultDirectories,
        installation_directories: Vec<PathBuf>,
        extra_forbidden: Vec<PathBuf>,
    ) -> Result<Self> {
        checked_path(&defaults.data)?;
        for p in &defaults.disposable {
            checked_path(p)?;
        }
        if defaults.data.parent().is_none() || defaults.data.components().count() < 3 {
            return Err(invalid(
                "default data directory must be application-specific",
            ));
        }
        for p in &defaults.disposable {
            if p.parent().is_none() || p.components().count() < 3 {
                return Err(invalid("disposable directory must be application-specific"));
            }
        }
        if installation_directories.is_empty() {
            return Err(invalid(
                "at least one trusted installation directory is required",
            ));
        }
        let mut forbidden = platform_forbidden();
        forbidden.extend(installation_directories);
        forbidden.extend(extra_forbidden);
        for p in &forbidden {
            lexical_path(p)?;
        }
        let core = Self {
            pointer_directory: defaults.data.clone(),
            defaults,
            forbidden,
        };
        let roots = core.default_roots();
        for (index, p) in roots.iter().enumerate() {
            core.safe_location(p)?;
            if roots[..index].iter().any(|other| overlaps(other, p)) {
                return Err(invalid(
                    "distinct OS default roots must not contain one another",
                ));
            }
        }
        Ok(core)
    }

    pub fn pointer_path(&self) -> PathBuf {
        self.pointer_directory.join(POINTER_FILE)
    }

    /// Fixed OS config directory, independent of the effective application data root on Linux.
    pub fn with_pointer_directory(mut self, directory: PathBuf) -> Result<Self> {
        self.safe_location(&directory)?;
        if directory.components().count() < 3 {
            return Err(invalid("pointer directory must be application-specific"));
        }
        if self
            .default_roots()
            .iter()
            .any(|p| overlaps(p, &directory) && !same_path(p, &directory))
        {
            return Err(invalid("pointer directory overlaps an OS data directory"));
        }
        self.pointer_directory = directory;
        Ok(self)
    }

    pub fn validate_active_root(&self, root: &Path, mode: Mode) -> Result<()> {
        self.validate_root(root, mode)?;
        require_directory(root)?;
        if mode == Mode::Custom {
            self.read_data_marker(root)?;
        }
        Ok(())
    }

    pub fn has_user_data(&self) -> Result<bool> {
        if !exists(&self.defaults.data)? {
            return Ok(false);
        }
        let manifest = scan(&self.defaults.data, &AtomicBool::new(false))?;
        Ok(!manifest.files.is_empty() || !manifest.directories.is_empty())
    }

    pub fn only_startup_settings(&self, root: &Path, mode: Mode) -> Result<bool> {
        self.validate_active_root(root, mode)?;
        let manifest = scan(root, &AtomicBool::new(false))?;
        Ok(manifest.directories.iter().all(|p| {
            matches!(
                p.to_str(),
                Some("presets" | "albums" | "library" | "luts" | "models")
            )
        }) && manifest.files.iter().all(|f| {
            matches!(
                f.relative_path.to_str(),
                Some("settings.json" | "window_state.json")
            )
        }))
    }

    /// Reject stale plans. The application also holds its writer gate and single-instance lock.
    pub fn check_pointer(&self, expected: Option<&ReadPointer>) -> Result<()> {
        if expected.is_some_and(|p| !same_path(&p.origin, &self.pointer_path()))
            || self.read_pointer()?.as_ref().map(|p| &p.value) != expected.map(|p| &p.value)
        {
            return Err(invalid(
                "fixed pointer changed; prepare the migration again",
            ));
        }
        Ok(())
    }

    pub fn write_pointer_checked(
        &self,
        value: &Pointer,
        expected: Option<&ReadPointer>,
    ) -> Result<()> {
        self.check_pointer(expected)?;
        self.write_pointer(value)
    }

    /// Missing is distinct from corrupt/unavailable; custom roots are never created/fallbacked.
    /// Missing custom media is an error. The adapter implements retry/select/exit (headless: 2).
    pub fn read_pointer(&self) -> Result<Option<ReadPointer>> {
        let path = self.pointer_path();
        checked_path(&path)?;
        if !exists(&path)? {
            return Ok(None);
        }
        let value: Pointer = read_json(&path)?;
        self.validate_pointer(&value)?;
        Ok(Some(ReadPointer {
            value,
            origin: path,
        }))
    }

    /// Same-directory tempfile + atomic replacement; never unlink the previous pointer first.
    /// The parent must already exist. On Windows tempfile uses MoveFileExW(REPLACE_EXISTING).
    /// A directory-sync error on Unix may occur after replacement: re-read before reporting state.
    pub fn write_pointer(&self, value: &Pointer) -> Result<()> {
        self.validate_pointer(value)?;
        let path = self.pointer_path();
        checked_path(&path)?;
        if exists(&path)? && !fs::symlink_metadata(&path)?.is_file() {
            return Err(invalid("pointer is not a regular file"));
        }
        let mut temp = tempfile::Builder::new()
            .prefix(".rapidraw-pointer-")
            .suffix(".tmp")
            .tempfile_in(&self.pointer_directory)?;
        serde_json::to_writer_pretty(&mut temp, value).map_err(|e| invalid(e.to_string()))?;
        temp.write_all(b"\n")?;
        temp.as_file().sync_all()?;
        checked_path(&path)?;
        temp.persist(&path).map_err(|e| Error::Io(e.error))?;
        sync_directory(&self.pointer_directory)
            .map_err(|e| Error::PointerCommitted(Box::new(e)))?;
        Ok(())
    }

    fn validate_pointer(&self, p: &Pointer) -> Result<()> {
        if p.version != 1 {
            return Err(invalid("unsupported pointer version"));
        }
        self.validate_root(&p.root, p.mode)?;
        if p.mode == Mode::Default && exists(&p.root.join(RESTORE_MARKER))? {
            return Err(invalid(
                "default restore is incomplete; reconnect the previous custom root",
            ));
        }
        if p.mode == Mode::Custom {
            self.read_data_marker(&p.root)?;
        }
        if let Some(pending) = &p.pending_cleanup {
            let mut seen: Vec<PathBuf> = Vec::new();
            for path in &pending.paths {
                // Inactive media may be offline, replaced or partially cleaned. Validate only
                // the recorded structure here; actual availability/ownership belongs to cleanup.
                self.safe_location_structure(path)?;
                let active = if p.mode == Mode::Default {
                    self.default_roots()
                } else {
                    vec![p.root.clone()]
                };
                if active.iter().any(|root| lexical_overlaps(root, path))
                    || (lexical_overlaps(&self.pointer_directory, path)
                        && !self.default_roots().contains(path))
                {
                    return Err(invalid(
                        "cleanup overlaps active data or fixed configuration",
                    ));
                }
                if seen.iter().any(|x| lexical_overlaps(x, path)) {
                    return Err(invalid("duplicate or overlapping pending cleanup paths"));
                }
                seen.push(path.clone());
            }
            for (path, id) in &pending.custom_markers {
                if id.is_nil()
                    || !pending.paths.contains(path)
                    || self.default_roots().contains(path)
                {
                    return Err(invalid("invalid historical custom cleanup identity"));
                }
            }
        }
        Ok(())
    }

    fn default_roots(&self) -> Vec<PathBuf> {
        let mut roots = vec![self.defaults.data.clone()];
        for p in &self.defaults.disposable {
            if !roots.iter().any(|r| same_path(r, p)) {
                roots.push(p.clone());
            }
        }
        roots
    }

    fn is_default(&self, p: &Path) -> bool {
        self.default_roots().iter().any(|root| same_path(root, p))
    }

    fn safe_location(&self, p: &Path) -> Result<()> {
        checked_path(p)?;
        self.safe_location_structure(p)?;
        for root in &self.forbidden {
            if overlaps(p, root) {
                return Err(invalid(format!("protected location: {}", p.display())));
            }
        }
        reject_network_volume(p)?;
        Ok(())
    }

    /// No filesystem probes: retained inactive drives must not affect active startup.
    fn safe_location_structure(&self, p: &Path) -> Result<()> {
        lexical_path(p)?;
        if p.parent().is_none() || p.file_name().is_none() {
            return Err(invalid("filesystem root cannot hold application data"));
        }
        for root in &self.forbidden {
            if lexical_overlaps(p, root) {
                return Err(invalid(format!("protected location: {}", p.display())));
            }
        }
        Ok(())
    }

    fn validate_root(&self, p: &Path, mode: Mode) -> Result<()> {
        self.safe_location(p)?;
        if mode == Mode::Default && !same_path(p, &self.defaults.data) {
            return Err(invalid(
                "default root must equal the OS-derived data directory",
            ));
        }
        if mode == Mode::Custom && self.default_roots().iter().any(|r| overlaps(r, p)) {
            return Err(invalid("custom root overlaps a default directory"));
        }
        if mode == Mode::Custom && overlaps(&self.pointer_directory, p) {
            return Err(invalid(
                "custom root overlaps fixed configuration directory",
            ));
        }
        Ok(())
    }

    pub fn has_data_marker(&self, root: &Path) -> Result<bool> {
        self.safe_location(root)?;
        if !exists(&root.join(DATA_MARKER))? {
            return Ok(false);
        }
        self.read_data_marker(root)?;
        Ok(true)
    }

    fn read_data_marker(&self, root: &Path) -> Result<DataMarker> {
        checked_path(root)?;
        require_directory(root)?;
        let marker: DataMarker = read_json(&root.join(DATA_MARKER))?;
        // Data markers identify the data, not its old absolute path: a removable drive may
        // acquire a different drive letter. Selecting existing data still requires confirmation.
        if marker.version != 1 || marker.application != "RapidRAW" || marker.id.is_nil() {
            return Err(invalid("invalid .rapidraw-data marker"));
        }
        Ok(marker)
    }

    /// Select an existing marked root, otherwise append the dedicated `RapidRAW Data` folder.
    /// An existing unmarked custom directory is rejected even when empty.
    pub fn select_custom_target(&self, selected: &Path, sources: &[PathBuf]) -> Result<Target> {
        // `selected` is only a container. It may be a drive root or an ancestor of an install
        // directory; deletion/copy authority is granted only to the dedicated actual target.
        checked_path(selected)?;
        reject_network_volume(selected)?;
        require_directory(selected)?;
        let root = if exists(&selected.join(DATA_MARKER))? {
            self.read_data_marker(selected)?;
            selected.to_path_buf()
        } else {
            selected.join(DATA_FOLDER)
        };
        self.inspect_target(root, Mode::Custom, sources)
    }

    pub fn default_target(&self, sources: &[PathBuf]) -> Result<Target> {
        self.inspect_target(self.defaults.data.clone(), Mode::Default, sources)
    }

    fn inspect_target(&self, root: PathBuf, mode: Mode, sources: &[PathBuf]) -> Result<Target> {
        self.validate_root(&root, mode)?;
        for source in sources {
            self.safe_location(source)?;
            if overlaps(source, &root) {
                return Err(invalid("source and target overlap"));
            }
        }
        let state = if exists(&root)? {
            require_directory(&root)?;
            if mode == Mode::Default {
                if exists(&root.join(RESTORE_MARKER))? {
                    return Err(invalid("interrupted default restore requires recovery"));
                }
                if self.pointer_only(&root)? {
                    TargetState::PointerOnly
                } else {
                    TargetState::ExistingDefault
                }
            } else {
                if !self.has_data_marker(&root)? {
                    return Err(invalid("existing custom directory has no data marker"));
                }
                TargetState::ExistingData
            }
        } else {
            TargetState::New
        };
        let parent = root.parent().ok_or_else(|| invalid("no target parent"))?;
        require_directory(parent)?;
        // Probe the directory to be used, not a guessed permission bit.
        let probe_dir = if state == TargetState::New {
            parent
        } else {
            &root
        };
        let probe = tempfile::NamedTempFile::new_in(probe_dir)?;
        probe.close()?;
        let existing_manifest = if matches!(
            state,
            TargetState::ExistingData | TargetState::ExistingDefault
        ) {
            Some(scan(&root, &AtomicBool::new(false))?)
        } else {
            None
        };
        let existing_marker = if state == TargetState::ExistingData {
            Some(self.read_data_marker(&root)?)
        } else {
            None
        };
        Ok(Target {
            root,
            mode,
            state,
            existing_manifest,
            existing_marker,
        })
    }

    /// Returns a pointer candidate only; no copy, merge, overwrite or automatic pointer change.
    pub fn use_existing_target(
        &self,
        target: &Target,
        explicitly_confirmed: bool,
    ) -> Result<Pointer> {
        if !explicitly_confirmed
            || matches!(target.state, TargetState::New | TargetState::PointerOnly)
        {
            return Err(invalid("existing data requires explicit confirmation"));
        }
        self.validate_root(&target.root, target.mode())?;
        require_directory(&target.root)?;
        if target.mode == Mode::Default && exists(&target.root.join(RESTORE_MARKER))? {
            return Err(invalid("default restore is incomplete"));
        }
        if target.mode == Mode::Custom
            && Some(self.read_data_marker(&target.root)?) != target.existing_marker
        {
            return Err(invalid("existing target ownership changed since prepare"));
        }
        if target.existing_manifest.as_ref() != Some(&scan(&target.root, &AtomicBool::new(false))?)
        {
            return Err(invalid("existing target changed since prepare"));
        }
        Ok(Pointer::new(target.mode, target.root.clone()))
    }

    /// Scans only the settings/data root when default, never disposable default roots.
    pub fn plan_copy(
        &self,
        source: &Path,
        source_mode: Mode,
        target: &Target,
        cancelled: &AtomicBool,
    ) -> Result<CopyPlan> {
        self.validate_root(source, source_mode)?;
        require_directory(source)?;
        if source_mode == Mode::Custom {
            self.read_data_marker(source)?;
        }
        self.validate_root(&target.root, target.mode)?;
        if overlaps(source, &target.root) {
            return Err(invalid("source and target overlap"));
        }
        if !self.copy_target_available(target)? {
            return Err(Error::AlreadyExists(target.root.clone()));
        }
        let manifest = scan(source, cancelled)?;
        Ok(CopyPlan {
            source: source.to_path_buf(),
            source_mode,
            target: target.clone(),
            manifest,
        })
    }

    /// `available_bytes` must be measured by the backend for the destination volume immediately
    /// before copying. This module has no Tauri/sysinfo dependency; actual ENOSPC also fails safely.
    /// Cancellation is checked per read buffer, including manifest verification.
    pub fn copy_to_target<F: FnMut(Progress)>(
        &self,
        plan: &CopyPlan,
        available_bytes: u64,
        cancelled: &AtomicBool,
        mut progress: F,
    ) -> Result<Pointer> {
        check_cancel(cancelled)?;
        self.validate_root(&plan.source, plan.source_mode)?;
        self.validate_root(&plan.target.root, plan.target.mode)?;
        if available_bytes < plan.manifest.required_free_bytes()? {
            return Err(invalid("less than 110% of copy size available"));
        }
        if !self.copy_target_available(&plan.target)? {
            return Err(Error::AlreadyExists(plan.target.root.clone()));
        }
        if scan(&plan.source, cancelled)? != plan.manifest {
            return Err(Error::SourceChanged(plan.source.clone()));
        }
        let incoming = incoming_path(&plan.target.root)?;
        checked_path(&incoming)?;
        // create_dir is exclusive: never adopt, remove or overwrite somebody else's .incoming.
        fs::create_dir(&incoming).map_err(|e| {
            if e.kind() == io::ErrorKind::AlreadyExists {
                Error::AlreadyExists(incoming.clone())
            } else {
                Error::Io(e)
            }
        })?;
        let owner = IncomingMarker {
            version: 1,
            application: "RapidRAW".into(),
            operation: Uuid::new_v4(),
            target: plan.target.root.clone(),
            source: plan.source.clone(),
            source_mode: plan.source_mode,
            target_mode: plan.target.mode,
        };
        if let Err(primary) = write_new_json(&incoming.join(INCOMING_MARKER), &owner) {
            // No valid owner marker: only remove an empty directory, never recurse.
            return match fs::remove_dir(&incoming) {
                Ok(()) => Err(primary),
                Err(cleanup) => Err(Error::Rollback {
                    primary: Box::new(primary),
                    cleanup: Box::new(Error::Io(cleanup)),
                }),
            };
        }
        let result = self.copy_owned(plan, &incoming, cancelled, &mut progress);
        match result {
            Ok(pointer) => Ok(pointer),
            Err(published @ (Error::Published { .. } | Error::RestoreInterrupted(_))) => {
                Err(published)
            }
            Err(primary) => match self.remove_owned_incoming(&incoming, &owner) {
                Ok(()) => Err(primary),
                Err(cleanup) => Err(Error::Rollback {
                    primary: Box::new(primary),
                    cleanup: Box::new(cleanup),
                }),
            },
        }
    }

    fn copy_owned<F: FnMut(Progress)>(
        &self,
        plan: &CopyPlan,
        incoming: &Path,
        cancelled: &AtomicBool,
        progress: &mut F,
    ) -> Result<Pointer> {
        let mut bytes = 0;
        let report = |phase, relative_path: PathBuf, copied_bytes, completed_files| Progress {
            phase,
            relative_path,
            copied_bytes,
            total_bytes: plan.manifest.bytes,
            completed_files,
            total_files: plan.manifest.files.len(),
        };
        for dir in &plan.manifest.directories {
            check_cancel(cancelled)?;
            let dest = incoming.join(dir);
            checked_path(&dest)?;
            fs::create_dir(&dest)?;
        }
        for (index, entry) in plan.manifest.files().iter().enumerate() {
            check_cancel(cancelled)?;
            let source = plan.source.join(&entry.relative_path);
            let dest = incoming.join(&entry.relative_path);
            let mut input = open_regular(&source)?;
            let before = input.metadata()?;
            check_snapshot(&source, &before, entry)?;
            let mut output = create_new_regular(&dest)?;
            let mut hasher = blake3::Hasher::new();
            let mut copied = 0u64;
            let mut buffer = vec![0; BUFFER_SIZE];
            loop {
                check_cancel(cancelled)?;
                let len = input.read(&mut buffer)?;
                if len == 0 {
                    break;
                }
                copied += len as u64;
                if copied > entry.bytes {
                    return Err(Error::SourceChanged(source));
                }
                output.write_all(&buffer[..len])?;
                hasher.update(&buffer[..len]);
                bytes += len as u64;
                progress(report(
                    Phase::Copying,
                    entry.relative_path.clone(),
                    bytes,
                    index,
                ));
            }
            output.sync_all()?;
            check_snapshot(&source, &input.metadata()?, entry)?;
            if copied != entry.bytes || hasher.finalize().to_hex().as_str() != entry.blake3 {
                return Err(Error::SourceChanged(source));
            }
            progress(report(
                Phase::Verifying,
                entry.relative_path.clone(),
                bytes,
                index,
            ));
            verify_file(&dest, entry, cancelled)?;
        }
        progress(report(
            Phase::CheckingSource,
            PathBuf::new(),
            bytes,
            plan.manifest.files.len(),
        ));
        // Detect additions, removals, renames and changes to already copied files, not just size.
        if scan(&plan.source, cancelled)? != plan.manifest {
            return Err(Error::SourceChanged(plan.source.clone()));
        }
        progress(report(
            Phase::Publishing,
            PathBuf::new(),
            bytes,
            plan.manifest.files.len(),
        ));
        check_cancel(cancelled)?;
        // Callbacks may invalidate files. Recheck both trees after the last callback.
        if scan(&plan.source, cancelled)? != plan.manifest {
            return Err(Error::SourceChanged(plan.source.clone()));
        }
        let copied = scan(incoming, cancelled)?;
        if !same_content(&copied, &plan.manifest) {
            return Err(Error::Verification(incoming.to_path_buf()));
        }
        if plan.target.mode == Mode::Custom {
            let marker = DataMarker {
                version: 1,
                application: "RapidRAW".into(),
                id: Uuid::new_v4(),
            };
            write_new_json(&incoming.join(DATA_MARKER), &marker)?;
        }
        for relative in plan.manifest.directories.iter().rev() {
            sync_directory(&incoming.join(relative))?;
        }
        sync_directory(incoming)?;
        checked_path(incoming)?;
        checked_path(&plan.target.root)?;
        check_cancel(cancelled)?;
        // Keep incoming ownership marker through rename: a crash before publication is recoverable.
        if plan.target.state == TargetState::PointerOnly {
            self.publish_default(incoming, &plan.target.root)?;
        } else {
            rename_directory_noreplace(incoming, &plan.target.root)?;
        }
        // A sync failure after rename is distinct from a staging failure: never attempt rollback
        // against the complete published target. The adapter must reinspect that target.
        if let Err(durability) = sync_directory(
            plan.target
                .root
                .parent()
                .ok_or_else(|| invalid("no parent"))?,
        ) {
            return Err(Error::Published {
                root: plan.target.root.clone(),
                durability: Box::new(durability),
            });
        }
        // The small incoming receipt stays in the published root, is excluded from future copies,
        // and aids diagnostics. It is never itself accepted as a valid data-root marker.
        Ok(Pointer::new(plan.target.mode, plan.target.root.clone()))
    }

    /// Discover only the exact sibling staging path. Malformed/unowned trees fail closed.
    /// Caller must ensure no other migration is running before discarding a stale operation.
    pub fn inspect_stale_incoming(&self, target: &Target) -> Result<Option<StaleIncoming>> {
        self.validate_root(&target.root, target.mode)?;
        let path = incoming_path(&target.root)?;
        checked_path(&path)?;
        if !exists(&path)? {
            return Ok(None);
        }
        require_directory(&path)?;
        let marker: IncomingMarker = read_json(&path.join(INCOMING_MARKER))?;
        self.validate_incoming(&path, &marker)?;
        if marker.target_mode != target.mode {
            return Err(invalid("incoming mode mismatch"));
        }
        Ok(Some(StaleIncoming { path, marker }))
    }

    pub fn discard_stale_incoming(&self, stale: &StaleIncoming) -> Result<()> {
        if exists(&stale.marker.target.join(RESTORE_MARKER))? {
            return Err(invalid(
                "recover default restore before discarding incoming",
            ));
        }
        self.remove_owned_incoming(&stale.path, &stale.marker)
    }

    fn pointer_only(&self, root: &Path) -> Result<bool> {
        require_directory(root)?;
        for entry in fs::read_dir(root)? {
            let path = entry?.path();
            if path != self.pointer_path() {
                return Ok(false);
            }
            open_regular(&path)?;
        }
        Ok(true)
    }

    fn copy_target_available(&self, target: &Target) -> Result<bool> {
        match target.state {
            TargetState::New => Ok(!exists(&target.root)?),
            TargetState::PointerOnly => Ok(target.mode == Mode::Default
                && same_path(&target.root, &self.defaults.data)
                && self.pointer_only(&target.root)?),
            _ => Ok(false),
        }
    }

    /// The fixed pointer cannot be moved with its directory. Stage and verify first, then
    /// publish individual top-level entries under an exclusive durable receipt. A crash leaves
    /// that receipt, which prevents selection/commit of a half-published default directory.
    fn publish_default(&self, incoming: &Path, root: &Path) -> Result<()> {
        if !self.pointer_only(root)? {
            return Err(Error::AlreadyExists(root.into()));
        }
        let owner: IncomingMarker = read_json(&incoming.join(INCOMING_MARKER))?;
        self.validate_incoming(incoming, &owner)?;
        let mut entries = Vec::new();
        for entry in fs::read_dir(incoming)? {
            let name = PathBuf::from(entry?.file_name());
            if name != Path::new(INCOMING_MARKER) {
                entries.push(name);
            }
        }
        entries.sort();
        let receipt = RestoreReceipt {
            owner,
            entries,
            manifest: scan(incoming, &AtomicBool::new(false))?,
        };
        let mut temp = tempfile::NamedTempFile::new_in(root)?;
        serde_json::to_writer(&mut temp, &receipt).map_err(|e| invalid(e.to_string()))?;
        temp.as_file().sync_all()?;
        temp.persist_noclobber(root.join(RESTORE_MARKER))
            .map_err(|e| Error::Io(e.error))?;
        // Once a receipt exists, the caller must not remove incoming on any error.
        let result = (|| {
            sync_directory(root)?;
            for entry in &receipt.entries {
                let from = incoming.join(entry);
                let to = root.join(entry);
                checked_path(&from)?;
                checked_path(&to)?;
                // Both files and directories use the platform's no-replace rename.
                rename_directory_noreplace(&from, &to)?;
            }
            sync_directory(root)?;
            self.remove_owned_incoming(incoming, &receipt.owner)?;
            fs::remove_file(root.join(RESTORE_MARKER))?;
            sync_directory(root)
        })();
        result.map_err(|e| Error::RestoreInterrupted(Box::new(e)))
    }

    /// Retry recovery is allowed only while the original custom pointer is still active.
    /// Move owned entries back into staging, then discard it. No user files are overwritten.
    /// Repeated recovery after a crash is safe; unknown files or ownership changes fail closed.
    pub fn recover_default_restore(&self) -> Result<()> {
        let root = &self.defaults.data;
        let marker_path = root.join(RESTORE_MARKER);
        if !exists(&marker_path)? {
            return Ok(());
        }
        let receipt: RestoreReceipt = read_json(&marker_path)?;
        let incoming = incoming_path(root)?;
        self.validate_incoming(&incoming, &receipt.owner)?;
        if receipt.owner.target_mode != Mode::Default || !same_path(&receipt.owner.target, root) {
            return Err(invalid("invalid default restore receipt"));
        }
        let live = self
            .read_pointer()?
            .ok_or_else(|| invalid("restore pointer missing"))?;
        if live.value.mode != Mode::Custom || !same_path(&live.value.root, &receipt.owner.source) {
            return Err(invalid("restore source is no longer active"));
        }
        for name in &receipt.entries {
            if name.components().count() != 1
                || !matches!(name.components().next(), Some(Component::Normal(_)))
                || excluded(name)
                || name == Path::new(RESTORE_MARKER)
            {
                return Err(invalid("unsafe restore entry"));
            }
        }
        for entry in fs::read_dir(root)? {
            let path = entry?.path();
            if path != self.pointer_path()
                && path != marker_path
                && !receipt.entries.iter().any(|n| path == root.join(n))
            {
                return Err(invalid("default restore directory has unexpected data"));
            }
        }
        if exists(&incoming)? {
            let owner: IncomingMarker = read_json(&incoming.join(INCOMING_MARKER))?;
            if owner != receipt.owner {
                return Err(invalid("restore ownership changed"));
            }
            for entry in fs::read_dir(&incoming)? {
                let name = PathBuf::from(entry?.file_name());
                if name != Path::new(INCOMING_MARKER) && !receipt.entries.contains(&name) {
                    return Err(invalid("restore staging has unexpected data"));
                }
            }
            for name in &receipt.entries {
                let from = root.join(name);
                let to = incoming.join(name);
                checked_path(&from)?;
                checked_path(&to)?;
                if exists(&from)? {
                    // Preflight the entire subtree; never move a symlink/junction.
                    let metadata = fs::symlink_metadata(&from)?;
                    if metadata.is_dir() {
                        deletion_inventory(&from, None)?;
                    } else {
                        open_regular(&from)?;
                    }
                    rename_directory_noreplace(&from, &to)?;
                }
            }
            sync_directory(root)?;
            self.remove_owned_incoming(&incoming, &receipt.owner)?;
        } else if receipt.entries.iter().any(|n| root.join(n).exists()) {
            // Publication completed and staging was removed. Retain the verified full target;
            // the user can explicitly select the existing default data after clearing receipt.
            if !same_content(&scan(root, &AtomicBool::new(false))?, &receipt.manifest) {
                return Err(invalid(
                    "restore staging missing with incomplete published data",
                ));
            }
        }
        fs::remove_file(marker_path)?;
        sync_directory(root)
    }

    fn validate_incoming(&self, path: &Path, marker: &IncomingMarker) -> Result<()> {
        if marker.version != 1
            || marker.application != "RapidRAW"
            || marker.operation.is_nil()
            || !same_path(path, &incoming_path(&marker.target)?)
        {
            return Err(invalid("unowned incoming directory"));
        }
        self.validate_root(&marker.target, marker.target_mode)?;
        self.validate_root(&marker.source, marker.source_mode)?;
        if overlaps(&marker.source, path) || overlaps(&marker.source, &marker.target) {
            return Err(invalid("incoming overlaps source"));
        }
        Ok(())
    }

    fn remove_owned_incoming(&self, path: &Path, expected: &IncomingMarker) -> Result<()> {
        self.validate_incoming(path, expected)?;
        let actual: IncomingMarker = read_json(&path.join(INCOMING_MARKER))?;
        if &actual != expected {
            return Err(invalid("incoming ownership changed"));
        }
        remove_tree_checked(path, None)
    }

    /// Create cleanup metadata only from a previously read active pointer, or OS defaults.
    /// `bytes` is a display estimate, never an authority for deletion. Retains older pending roots.
    pub fn attach_previous_cleanup(
        &self,
        next: &mut Pointer,
        previous: Option<&ReadPointer>,
        bytes: u64,
        ask: bool,
    ) -> Result<()> {
        self.validate_pointer(next)?;
        let mut paths = Vec::new();
        let mut custom_markers = BTreeMap::new();
        if let Some(previous) = previous {
            if !same_path(&previous.origin, &self.pointer_path())
                || self.read_pointer()?.as_ref().map(|p| &p.value) != Some(&previous.value)
            {
                return Err(invalid(
                    "previous pointer does not match the current fixed pointer",
                ));
            }
            self.validate_pointer(&previous.value)?;
            if let Some(pending) = &previous.value.pending_cleanup {
                paths.extend(pending.paths.clone());
                custom_markers = pending.custom_markers.clone();
            }
            match previous.value.mode {
                Mode::Default => paths.extend(self.default_roots()),
                Mode::Custom => {
                    let root = &previous.value.root;
                    custom_markers.insert(root.clone(), self.read_data_marker(root)?.id);
                    paths.push(root.clone());
                }
            }
        } else {
            if self.read_pointer()?.is_some() {
                return Err(invalid("previous pointer must be read first"));
            }
            paths.extend(self.default_roots());
        }
        let mut filtered: Vec<PathBuf> = Vec::new();
        for p in paths {
            let active = if next.mode == Mode::Default {
                self.default_roots()
            } else {
                vec![next.root.clone()]
            };
            if active.iter().any(|root| lexical_overlaps(root, &p)) {
                // Old pending data that is now active must not become a deletion candidate.
                continue;
            }
            if !filtered.contains(&p) {
                filtered.push(p);
            }
        }
        custom_markers.retain(|path, _| filtered.contains(path));
        let mut candidate = next.clone();
        candidate.pending_cleanup = Some(PendingCleanup {
            paths: filtered,
            custom_markers,
            bytes,
            ask,
            automatic: false,
        });
        self.validate_pointer(&candidate)?;
        *next = candidate;
        Ok(())
    }

    fn reject_active_overlap(&self, path: &Path, pointer: &Pointer) -> Result<()> {
        let active = if pointer.mode == Mode::Default {
            self.default_roots()
        } else {
            vec![pointer.root.clone()]
        };
        if active.iter().any(|p| overlaps(path, p)) {
            return Err(invalid("cleanup overlaps active data"));
        }
        Ok(())
    }

    /// Takes no frontend paths. All entries come from the fixed, validated pointer's history.
    pub fn plan_cleanup(&self, pointer: &ReadPointer) -> Result<CleanupPlan> {
        if !same_path(&pointer.origin, &self.pointer_path()) {
            return Err(invalid(
                "pointer belongs to a different configuration directory",
            ));
        }
        self.validate_pointer(&pointer.value)?;
        let mut entries = Vec::new();
        if let Some(pending) = &pointer.value.pending_cleanup {
            for path in &pending.paths {
                self.safe_location(path)?;
                self.reject_active_overlap(path, &pointer.value)?;
                let expected = if self.is_default(path) {
                    None
                } else {
                    Some(pending.custom_markers.get(path).ok_or_else(|| {
                        invalid("legacy custom cleanup path has no historical ownership proof; keep the old data")
                    })?)
                };
                if !exists(path)? {
                    continue;
                }
                require_directory(path)?;
                let marker = if let Some(expected) = expected {
                    let marker = self.read_data_marker(path)?;
                    if &marker.id != expected {
                        return Err(invalid("cleanup ownership differs from historical dataset"));
                    }
                    Some(marker)
                } else {
                    None
                };
                let preserve_pointer = same_path(path, &self.pointer_directory);
                // Preflight the whole set before deleting anything, including links deep inside.
                deletion_inventory(path, preserve_pointer.then_some(POINTER_FILE))?;
                entries.push(CleanupEntry {
                    root: path.clone(),
                    marker,
                    preserve_pointer,
                });
            }
        }
        Ok(CleanupPlan {
            pointer: pointer.value.clone(),
            entries,
        })
    }

    /// Only after successful startup + consent. Revalidates the live pointer and all ownership.
    /// Does not clear pendingCleanup: persist that separately after success. Repeated cleanup is safe.
    /// Partial I/O failure is reported; it cannot restore files already deleted.
    pub fn execute_cleanup(&self, plan: &CleanupPlan) -> Result<()> {
        let live = self
            .read_pointer()?
            .ok_or_else(|| invalid("pointer disappeared"))?;
        if live.value != plan.pointer {
            return Err(invalid("pointer changed since cleanup planning"));
        }
        for entry in &plan.entries {
            self.safe_location(&entry.root)?;
            self.reject_active_overlap(&entry.root, &live.value)?;
            if !exists(&entry.root)? {
                continue;
            }
            if let Some(marker) = &entry.marker {
                if &self.read_data_marker(&entry.root)? != marker {
                    return Err(invalid("cleanup ownership changed"));
                }
            } else if !self.is_default(&entry.root) {
                return Err(invalid("not an OS default directory"));
            }
            deletion_inventory(&entry.root, entry.preserve_pointer.then_some(POINTER_FILE))?;
        }
        for entry in &plan.entries {
            if exists(&entry.root)? {
                // Recheck immediately before each destructive traversal as well as preflighting
                // the entire set, so a replacement between the two passes is never adopted.
                self.safe_location(&entry.root)?;
                if let Some(marker) = &entry.marker
                    && &self.read_data_marker(&entry.root)? != marker
                {
                    return Err(invalid("cleanup ownership changed"));
                }
                remove_tree_checked(&entry.root, entry.preserve_pointer.then_some(POINTER_FILE))?;
            }
        }
        Ok(())
    }
}

fn check_cancel(cancelled: &AtomicBool) -> Result<()> {
    if cancelled.load(Ordering::Relaxed) {
        Err(Error::Cancelled)
    } else {
        Ok(())
    }
}

fn exists(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

fn lexical_path(path: &Path) -> Result<()> {
    let text = path.to_string_lossy();
    if !path.is_absolute()
        || text.starts_with("\\\\")
        || text.starts_with("//")
        || text.contains('\0')
        || text.contains("://")
    {
        return Err(invalid(
            "absolute local path required (no UNC/device/network paths)",
        ));
    }
    if path
        .components()
        .any(|c| matches!(c, Component::ParentDir | Component::CurDir))
    {
        return Err(invalid("dot path components are forbidden"));
    }
    #[cfg(windows)]
    for component in path.components() {
        if let Component::Normal(name) = component {
            let name = name.to_string_lossy();
            let stem = name.split('.').next().unwrap_or("").to_ascii_uppercase();
            if name.ends_with(['.', ' '])
                || name.contains(':')
                || matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
                || (stem.len() == 4
                    && (stem.starts_with("COM") || stem.starts_with("LPT"))
                    && stem.as_bytes()[3].is_ascii_digit())
            {
                return Err(invalid("ambiguous Windows path component"));
            }
        }
    }
    Ok(())
}

fn is_link(metadata: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        metadata.file_type().is_symlink() || metadata.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    {
        metadata.file_type().is_symlink()
    }
}

fn checked_path(path: &Path) -> Result<()> {
    lexical_path(path)?;
    let mut current = PathBuf::new();
    for component in path.components() {
        current.push(component.as_os_str());
        match fs::symlink_metadata(&current) {
            Ok(metadata) => {
                if is_link(&metadata) {
                    return Err(invalid(format!(
                        "symlink/reparse path: {}",
                        current.display()
                    )));
                }
                if current != path && !metadata.is_dir() {
                    return Err(invalid("non-directory ancestor"));
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => break,
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}
pub fn validate_local_path(path: &Path) -> Result<()> {
    checked_path(path)
}

// Conservatively fold case on macOS too: refusing an otherwise valid case-distinct location is
// safer than treating an APFS/HFS case-insensitive alias as a different root.
fn path_key(path: &Path) -> OsString {
    // Resolve existing filesystem names (notably Windows 8.3 aliases) before comparing.
    // This is identity comparison only: checked_path still rejects all symlink traversal.
    let mut ancestor = path;
    let mut suffix = Vec::new();
    let mut resolved = loop {
        if let Ok(canonical) = fs::canonicalize(ancestor) {
            break canonical;
        }
        if let (Some(name), Some(parent)) = (ancestor.file_name(), ancestor.parent()) {
            suffix.push(name.to_os_string());
            ancestor = parent;
        } else {
            break path.to_path_buf();
        }
    };
    for name in suffix.into_iter().rev() {
        resolved.push(name);
    }
    #[cfg(windows)]
    {
        // canonicalize returns a verbatim drive path; normalize it for comparisons with
        // not-yet-existing paths. UNC/device paths were already rejected by lexical_path.
        use std::path::Prefix;
        if let Some(Component::Prefix(prefix)) = resolved.components().next()
            && let Prefix::VerbatimDisk(drive) = prefix.kind()
        {
            let rest: PathBuf = resolved.components().skip(1).collect();
            resolved = PathBuf::from(format!("{}:", drive as char)).join(rest);
        }
    }
    #[cfg(any(windows, target_os = "macos"))]
    {
        resolved.to_string_lossy().to_lowercase().into()
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        resolved.into_os_string()
    }
}
fn same_path(a: &Path, b: &Path) -> bool {
    path_key(a) == path_key(b)
}
pub fn same_location(a: &Path, b: &Path) -> bool {
    same_path(a, b)
}
pub fn paths_overlap(a: &Path, b: &Path) -> bool {
    overlaps(a, b)
}
pub fn path_is_within(path: &Path, parent: &Path) -> bool {
    PathBuf::from(path_key(path)).starts_with(PathBuf::from(path_key(parent)))
}

/// RFD/Windows APIs may return a verbatim drive path. Strip only that prefix, retaining
/// all subsequent lexical/reparse/network checks. UNC and device paths remain forbidden.
pub fn local_path(path: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        if let Some(Component::Prefix(prefix)) = path.components().next()
            && let std::path::Prefix::VerbatimDisk(drive) = prefix.kind()
        {
            return PathBuf::from(format!("{}:\\", drive as char))
                .join(path.components().skip(2).collect::<PathBuf>());
        }
    }
    path.to_path_buf()
}
fn overlaps(a: &Path, b: &Path) -> bool {
    let a = PathBuf::from(path_key(a));
    let b = PathBuf::from(path_key(b));
    a.starts_with(&b) || b.starts_with(&a)
}
fn lexical_overlaps(a: &Path, b: &Path) -> bool {
    #[cfg(any(windows, target_os = "macos"))]
    let (a, b) = (
        PathBuf::from(a.to_string_lossy().to_lowercase()),
        PathBuf::from(b.to_string_lossy().to_lowercase()),
    );
    #[cfg(any(windows, target_os = "macos"))]
    let (a, b) = (a.as_path(), b.as_path());
    a.starts_with(b) || b.starts_with(a)
}
fn require_directory(path: &Path) -> Result<()> {
    checked_path(path)?;
    if !fs::symlink_metadata(path)?.is_dir() {
        return Err(invalid("expected directory"));
    }
    Ok(())
}

fn open_regular(path: &Path) -> Result<File> {
    checked_path(path)?;
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        #[cfg(target_os = "linux")]
        options.custom_flags(0x20000); // O_NOFOLLOW
        #[cfg(target_os = "macos")]
        options.custom_flags(0x100); // O_NOFOLLOW
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(0x00200000); // FILE_FLAG_OPEN_REPARSE_POINT
    }
    let file = options.open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || is_link(&metadata) {
        return Err(invalid("expected regular non-link file"));
    }
    Ok(file)
}
fn create_new_regular(path: &Path) -> Result<File> {
    checked_path(path)?;
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // Settings can contain credentials. Do not widen access via the caller's umask.
        options.mode(0o600);
    }
    Ok(options.open(path)?)
}
fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T> {
    let file = open_regular(path)?;
    if file.metadata()?.len() > MAX_JSON_SIZE {
        return Err(invalid("metadata file too large"));
    }
    serde_json::from_reader(file.take(MAX_JSON_SIZE + 1))
        .map_err(|e| invalid(format!("{}: {e}", path.display())))
}
fn write_new_json<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    let mut file = create_new_regular(path)?;
    serde_json::to_writer(&mut file, value).map_err(|e| invalid(e.to_string()))?;
    file.write_all(b"\n")?;
    file.sync_all()?;
    Ok(())
}
fn incoming_path(target: &Path) -> Result<PathBuf> {
    let mut name = target
        .file_name()
        .ok_or_else(|| invalid("target has no name"))?
        .to_os_string();
    name.push(".incoming");
    Ok(target.with_file_name(name))
}

fn excluded(relative: &Path) -> bool {
    let first = relative
        .components()
        .next()
        .map(|c| c.as_os_str().to_string_lossy().to_ascii_lowercase());
    // Default copies only defaults.data, not the separate disposable roots. Custom copies its
    // combined root. Skip known generated directories when present in either layout, retaining
    // models, LUTs, presets and all unknown user data (including a directory named `cache`).
    matches!(
        first.as_deref(),
        Some(
            "data-location.json"
                | ".rapidraw-data"
                | ".rapidraw-incoming"
                | ".rapidraw-restore"
                | "caches"
                | "logs"
                | "ebwebview"
        )
    ) || first.is_some_and(|name| name.starts_with(".rapidraw-pointer-") && name.ends_with(".tmp"))
}

fn scan(root: &Path, cancelled: &AtomicBool) -> Result<Manifest> {
    require_directory(root)?;
    let mut files = BTreeMap::new();
    let mut directories = Vec::new();
    let mut bytes = 0u64;
    let walker = WalkDir::new(root)
        .follow_links(false)
        .sort_by_file_name()
        .into_iter()
        .filter_entry(|e| {
            e.path() == root || !excluded(e.path().strip_prefix(root).unwrap_or(e.path()))
        });
    for item in walker {
        check_cancel(cancelled)?;
        let item = item.map_err(|e| invalid(e.to_string()))?;
        if item.path() == root {
            continue;
        }
        checked_path(item.path())?;
        let relative = item
            .path()
            .strip_prefix(root)
            .map_err(|e| invalid(e.to_string()))?
            .to_path_buf();
        let metadata = fs::symlink_metadata(item.path())?;
        if is_link(&metadata) {
            return Err(invalid("link in data tree"));
        }
        if metadata.is_dir() {
            directories.push(relative);
        } else if metadata.is_file() {
            let mut file = open_regular(item.path())?;
            let before = file.metadata()?;
            let (size, hash) = hash_reader(&mut file, cancelled)?;
            let after = file.metadata()?;
            if size != before.len()
                || before.len() != after.len()
                || before.modified()? != after.modified()?
            {
                return Err(Error::SourceChanged(item.path().to_path_buf()));
            }
            bytes = bytes
                .checked_add(size)
                .ok_or_else(|| invalid("size overflow"))?;
            files.insert(
                relative.clone(),
                ManifestFile {
                    relative_path: relative,
                    bytes: size,
                    blake3: hash,
                    modified: before.modified()?,
                },
            );
        } else {
            return Err(invalid("special file in data tree"));
        }
    }
    directories.sort_by(|a, b| {
        a.components()
            .count()
            .cmp(&b.components().count())
            .then(a.cmp(b))
    });
    Ok(Manifest {
        files: files.into_values().collect(),
        directories,
        bytes,
    })
}

fn hash_reader(file: &mut File, cancelled: &AtomicBool) -> Result<(u64, String)> {
    let mut hasher = blake3::Hasher::new();
    let mut buffer = vec![0; BUFFER_SIZE];
    let mut bytes = 0u64;
    loop {
        check_cancel(cancelled)?;
        let len = file.read(&mut buffer)?;
        if len == 0 {
            break;
        }
        bytes += len as u64;
        hasher.update(&buffer[..len]);
    }
    Ok((bytes, hasher.finalize().to_hex().to_string()))
}
fn check_snapshot(path: &Path, metadata: &Metadata, entry: &ManifestFile) -> Result<()> {
    checked_path(path)?;
    if metadata.len() != entry.bytes || metadata.modified()? != entry.modified {
        return Err(Error::SourceChanged(path.to_path_buf()));
    }
    Ok(())
}
fn verify_file(path: &Path, entry: &ManifestFile, cancelled: &AtomicBool) -> Result<()> {
    let mut file = open_regular(path)?;
    let (bytes, hash) = hash_reader(&mut file, cancelled)?;
    if bytes != entry.bytes || hash != entry.blake3 {
        return Err(Error::Verification(path.to_path_buf()));
    }
    Ok(())
}
fn same_content(a: &Manifest, b: &Manifest) -> bool {
    a.directories == b.directories
        && a.bytes == b.bytes
        && a.files.len() == b.files.len()
        && a.files.iter().zip(&b.files).all(|(a, b)| {
            a.relative_path == b.relative_path && a.bytes == b.bytes && a.blake3 == b.blake3
        })
}

fn deletion_inventory(root: &Path, preserve: Option<&str>) -> Result<Vec<PathBuf>> {
    require_directory(root)?;
    let mut entries = Vec::new();
    for item in WalkDir::new(root).follow_links(false).min_depth(1) {
        let item = item.map_err(|e| invalid(e.to_string()))?;
        checked_path(item.path())?;
        let metadata = fs::symlink_metadata(item.path())?;
        if is_link(&metadata) || (!metadata.is_file() && !metadata.is_dir()) {
            return Err(invalid(
                "cleanup refuses links/reparse points/special files",
            ));
        }
        if preserve.is_some_and(|name| item.path() == root.join(name)) {
            if !metadata.is_file() {
                return Err(invalid("preserved pointer is not a regular file"));
            }
            continue;
        }
        entries.push(item.path().to_path_buf());
    }
    entries.sort_by_key(|p| std::cmp::Reverse(p.components().count()));
    Ok(entries)
}
fn remove_tree_checked(root: &Path, preserve: Option<&str>) -> Result<()> {
    let mut entries = deletion_inventory(root, preserve)?;
    // Preserve the ownership proof until all payload has been removed. An ordinary deletion
    // failure must leave an owned, retryable tree rather than an unmarked partial custom root.
    let ownership = [root.join(INCOMING_MARKER), root.join(DATA_MARKER)];
    let mut markers = Vec::new();
    entries.retain(|entry| {
        if ownership.contains(entry) {
            markers.push(entry.clone());
            false
        } else {
            true
        }
    });
    // Retain the exact proof bytes before removing any markers. In particular, final rmdir
    // can fail because its parent is read-only even though deleting the contents succeeded.
    let mut proofs = Vec::new();
    for marker in &markers {
        let file = open_regular(marker)?;
        if file.metadata()?.len() > MAX_JSON_SIZE {
            return Err(invalid("ownership marker too large"));
        }
        let mut bytes = Vec::new();
        file.take(MAX_JSON_SIZE + 1).read_to_end(&mut bytes)?;
        proofs.push((marker.clone(), bytes));
    }
    entries.extend(markers);
    let result = (|| {
        // No remove_dir_all: every component is checked again and links are never traversed.
        for entry in entries {
            checked_path(&entry)?;
            let metadata = fs::symlink_metadata(&entry)?;
            if is_link(&metadata) {
                return Err(invalid("cleanup tree changed to a link"));
            }
            if metadata.is_dir() {
                fs::remove_dir(&entry)?;
            } else if metadata.is_file() {
                fs::remove_file(&entry)?;
            } else {
                return Err(invalid("cleanup tree changed to a special file"));
            }
        }
        checked_path(root)?;
        if preserve.is_none() {
            fs::remove_dir(root)?;
        }
        Ok(())
    })();
    if let Err(primary) = result {
        let restore = (|| {
            require_directory(root)?;
            for (path, bytes) in proofs {
                if !exists(&path)? {
                    let mut file = create_new_regular(&path)?;
                    file.write_all(&bytes)?;
                    file.sync_all()?;
                }
            }
            sync_directory(root)
        })();
        return match restore {
            Ok(()) => Err(primary),
            Err(cleanup) => Err(Error::Rollback {
                primary: Box::new(primary),
                cleanup: Box::new(cleanup),
            }),
        };
    }
    Ok(())
}

fn sync_directory(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        File::open(path)?.sync_all()?;
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
    Ok(())
}

fn platform_forbidden() -> Vec<PathBuf> {
    #[cfg(windows)]
    {
        [
            "SystemRoot",
            "WINDIR",
            "ProgramFiles",
            "ProgramFiles(x86)",
            "ProgramW6432",
            "ProgramData",
        ]
        .into_iter()
        .filter_map(std::env::var_os)
        .map(PathBuf::from)
        .collect()
    }
    #[cfg(not(windows))]
    {
        [
            "/bin",
            "/sbin",
            "/usr",
            "/etc",
            "/dev",
            "/proc",
            "/sys",
            "/boot",
            "/run",
            "/lib",
            "/lib64",
            "/System",
            "/Library",
            "/Applications",
        ]
        .into_iter()
        .map(PathBuf::from)
        .collect()
    }
}

/// Atomic no-replace publication: std::fs::rename alone can replace empty directories on Unix.
fn rename_directory_noreplace(source: &Path, dest: &Path) -> Result<()> {
    if exists(dest)? {
        return Err(Error::AlreadyExists(dest.to_path_buf()));
    }
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        use std::{ffi::CString, os::unix::ffi::OsStrExt};
        let from =
            CString::new(source.as_os_str().as_bytes()).map_err(|e| invalid(e.to_string()))?;
        let to = CString::new(dest.as_os_str().as_bytes()).map_err(|e| invalid(e.to_string()))?;
        #[cfg(target_os = "linux")]
        unsafe extern "C" {
            fn renameat2(
                oldfd: i32,
                old: *const std::ffi::c_char,
                newfd: i32,
                new: *const std::ffi::c_char,
                flags: u32,
            ) -> i32;
        }
        #[cfg(target_os = "macos")]
        unsafe extern "C" {
            fn renamex_np(
                old: *const std::ffi::c_char,
                new: *const std::ffi::c_char,
                flags: u32,
            ) -> i32;
        }
        // SAFETY: NUL-terminated valid path buffers live for the call. Flags request no replacement.
        #[cfg(target_os = "linux")]
        let result = unsafe { renameat2(-100, from.as_ptr(), -100, to.as_ptr(), 1) }; // RENAME_NOREPLACE
        #[cfg(target_os = "macos")]
        let result = unsafe { renamex_np(from.as_ptr(), to.as_ptr(), 4) }; // RENAME_EXCL
        if result != 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::AlreadyExists {
                return Err(Error::AlreadyExists(dest.to_path_buf()));
            }
            return Err(error.into()); // Unsupported filesystem/kernel fails closed; no rename fallback.
        }
        Ok(())
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn MoveFileExW(from: *const u16, to: *const u16, flags: u32) -> i32;
        }
        let from: Vec<u16> = source.as_os_str().encode_wide().chain(Some(0)).collect();
        let to: Vec<u16> = dest.as_os_str().encode_wide().chain(Some(0)).collect();
        // SAFETY: valid NUL-terminated buffers. No MOVEFILE_REPLACE_EXISTING flag.
        if unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), 0x8) } == 0 {
            // WRITE_THROUGH
            return Err(io::Error::last_os_error().into());
        }
        Ok(())
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    {
        let _ = source;
        Err(invalid(
            "atomic no-replace directory publication unsupported on this platform",
        ))
    }
}

fn reject_network_volume(path: &Path) -> Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetDriveTypeW(root: *const u16) -> u32;
        }
        let root: PathBuf = path.components().take(2).collect();
        let wide: Vec<u16> = root.as_os_str().encode_wide().chain(Some(0)).collect();
        // SAFETY: root is an absolute drive root with a terminating NUL.
        let drive_type = unsafe { GetDriveTypeW(wide.as_ptr()) };
        if matches!(drive_type, 0 | 1 | 4) {
            return Err(invalid("network or unavailable destination volume"));
        }
    }
    #[cfg(target_os = "linux")]
    {
        // Reject mounted network filesystems too, not only UNC spellings. Longest mount wins.
        let mounts = fs::read_to_string("/proc/self/mountinfo")?;
        let mut best = (0, false);
        for line in mounts.lines() {
            let Some((left, right)) = line.split_once(" - ") else {
                continue;
            };
            let Some(mount) = left.split_whitespace().nth(4) else {
                continue;
            };
            let mount = mount
                .replace("\\040", " ")
                .replace("\\011", "\t")
                .replace("\\134", "\\");
            let mount = PathBuf::from(mount);
            if path.starts_with(&mount) && mount.components().count() >= best.0 {
                let kind = right.split_whitespace().next().unwrap_or("");
                best = (
                    mount.components().count(),
                    matches!(
                        kind,
                        "nfs" | "nfs4" | "cifs" | "smb3" | "smbfs" | "9p" | "ceph" | "afs"
                    ) || kind.starts_with("fuse.sshfs")
                        || kind.starts_with("fuse.rclone"),
                );
            }
        }
        if best.1 {
            return Err(invalid("network-mounted data directory"));
        }
    }
    #[cfg(target_os = "macos")]
    {
        use std::{
            ffi::{CString, c_char},
            os::unix::ffi::OsStrExt,
        };
        #[repr(C)]
        struct StatFs {
            bsize: u32,
            iosize: i32,
            blocks: u64,
            bfree: u64,
            bavail: u64,
            files: u64,
            ffree: u64,
            fsid: [i32; 2],
            owner: u32,
            kind: u32,
            flags: u32,
            subtype: u32,
            typename: [c_char; 16],
            mount: [c_char; 1024],
            from: [c_char; 1024],
            flags_ext: u32,
            reserved: [u32; 7],
        }
        unsafe extern "C" {
            #[cfg_attr(
                any(target_arch = "x86", target_arch = "x86_64"),
                link_name = "statfs$INODE64"
            )]
            fn statfs(path: *const c_char, buf: *mut StatFs) -> i32;
        }
        let mut ancestor = path;
        while !exists(ancestor)? {
            ancestor = ancestor
                .parent()
                .ok_or_else(|| invalid("no volume ancestor"))?;
        }
        let name =
            CString::new(ancestor.as_os_str().as_bytes()).map_err(|e| invalid(e.to_string()))?;
        let mut info = std::mem::MaybeUninit::<StatFs>::uninit();
        // SAFETY: Darwin statfs layout, writable output buffer and valid path pointer.
        if unsafe { statfs(name.as_ptr(), info.as_mut_ptr()) } != 0 {
            return Err(io::Error::last_os_error().into());
        }
        // SAFETY: statfs succeeded and initialized the structure.
        if unsafe { info.assume_init() }.flags & 0x1000 == 0 {
            return Err(invalid("non-local data volume"));
        } // MNT_LOCAL
    }
    let _ = path;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    struct Fixture {
        _temp: TempDir,
        base: PathBuf,
        data: PathBuf,
        local: PathBuf,
        core: StorageLocationCore,
    }
    impl Fixture {
        fn new() -> Self {
            let temp = tempfile::tempdir().unwrap();
            // macOS tempdir's /var alias must be canonicalized before applying the strict policy.
            #[cfg(not(windows))]
            let base = fs::canonicalize(temp.path()).unwrap();
            #[cfg(windows)]
            let base = temp.path().to_path_buf();
            let data = base.join("config/id");
            let local = base.join("local/id");
            fs::create_dir_all(&data).unwrap();
            fs::create_dir_all(&local).unwrap();
            fs::create_dir(base.join("destination")).unwrap();
            let core = StorageLocationCore::new(
                DefaultDirectories {
                    data: data.clone(),
                    disposable: vec![local.clone(), local.clone()],
                },
                vec![base.join("install")],
                vec![base.join("system")],
            )
            .unwrap();
            Self {
                _temp: temp,
                base,
                data,
                local,
                core,
            }
        }
        fn target(&self) -> Target {
            self.core
                .select_custom_target(
                    &self.base.join("destination"),
                    std::slice::from_ref(&self.data),
                )
                .unwrap()
        }
        fn put(&self, relative: &str, data: &[u8]) {
            let path = self.data.join(relative);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, data).unwrap();
        }
        fn plan(&self) -> CopyPlan {
            self.core
                .plan_copy(
                    &self.data,
                    Mode::Default,
                    &self.target(),
                    &AtomicBool::new(false),
                )
                .unwrap()
        }
        fn copy(&self) -> Pointer {
            self.core
                .copy_to_target(&self.plan(), u64::MAX, &AtomicBool::new(false), |_| {})
                .unwrap()
        }
        fn custom(&self, name: &str) -> PathBuf {
            let root = self.base.join(name);
            fs::create_dir(&root).unwrap();
            write_new_json(
                &root.join(DATA_MARKER),
                &DataMarker {
                    version: 1,
                    application: "RapidRAW".into(),
                    id: Uuid::new_v4(),
                },
            )
            .unwrap();
            root
        }
        fn retire_custom(&self, old: &Path) -> Pointer {
            self.core
                .write_pointer(&Pointer::new(Mode::Custom, old.to_path_buf()))
                .unwrap();
            let previous = self.core.read_pointer().unwrap().unwrap();
            let mut next = Pointer::new(Mode::Default, self.data.clone());
            self.core
                .attach_previous_cleanup(&mut next, Some(&previous), 3, true)
                .unwrap();
            self.core.write_pointer(&next).unwrap();
            next
        }
        fn owned_incoming(&self, target: &Target) -> StaleIncoming {
            let path = incoming_path(target.root()).unwrap();
            fs::create_dir(&path).unwrap();
            let marker = IncomingMarker {
                version: 1,
                application: "RapidRAW".into(),
                operation: Uuid::new_v4(),
                target: target.root.clone(),
                source: self.data.clone(),
                source_mode: Mode::Default,
                target_mode: target.mode,
            };
            write_new_json(&path.join(INCOMING_MARKER), &marker).unwrap();
            fs::write(path.join("partial"), "partial bytes").unwrap();
            StaleIncoming { path, marker }
        }
    }

    #[test]
    fn selected_container_can_contain_install_or_default_roots_but_actual_target_cannot() {
        let f = Fixture::new();
        // Models selecting a whole drive without probing or writing outside the temporary tree.
        let target = f
            .core
            .select_custom_target(&f.base, std::slice::from_ref(&f.data))
            .unwrap();
        assert_eq!(target.root(), f.base.join(DATA_FOLDER));
        assert_eq!(target.state(), TargetState::New);
        fs::create_dir(f.base.join("install")).unwrap();
        assert!(
            f.core
                .select_custom_target(&f.base.join("install"), std::slice::from_ref(&f.data))
                .is_err()
        );
        assert!(
            f.core
                .select_custom_target(&f.data, std::slice::from_ref(&f.data))
                .is_err()
        );
    }

    #[test]
    fn startup_only_cleanup_is_disabled_when_user_data_appears() {
        let f = Fixture::new();
        assert!(
            f.core
                .only_startup_settings(&f.data, Mode::Default)
                .unwrap()
        );
        f.put("settings.json", b"generated settings");
        f.put("window_state.json", b"startup geometry");
        fs::create_dir(f.data.join("presets")).unwrap();
        fs::create_dir(f.data.join("albums")).unwrap();
        fs::create_dir(f.data.join("luts")).unwrap();
        assert!(
            f.core
                .only_startup_settings(&f.data, Mode::Default)
                .unwrap()
        );
        f.put("presets/presets.json", b"user preset");
        assert!(
            !f.core
                .only_startup_settings(&f.data, Mode::Default)
                .unwrap()
        );
    }

    #[test]
    fn existing_target_changed_after_prepare_cannot_be_used() {
        let f = Fixture::new();
        let custom = f.custom("source");
        f.put("settings.json", b"old default");
        let target = f
            .core
            .default_target(std::slice::from_ref(&custom))
            .unwrap();
        f.put("settings.json", b"changed default");
        assert!(f.core.use_existing_target(&target, true).is_err());
        let existing = f
            .core
            .select_custom_target(&custom, std::slice::from_ref(&f.data))
            .unwrap();
        fs::remove_file(custom.join(DATA_MARKER)).unwrap();
        write_new_json(
            &custom.join(DATA_MARKER),
            &DataMarker {
                version: 1,
                application: "RapidRAW".into(),
                id: Uuid::new_v4(),
            },
        )
        .unwrap();
        assert!(f.core.use_existing_target(&existing, true).is_err());
    }

    #[test]
    fn unavailable_fixed_config_commit_retains_old_pointer_and_complete_target_for_retry() {
        let f = Fixture::new();
        f.put("settings.json", b"settings");
        let config = f.base.join("fixed/id");
        fs::create_dir_all(&config).unwrap();
        let core = f
            .core
            .clone()
            .with_pointer_directory(config.clone())
            .unwrap();
        let previous = Pointer::new(Mode::Default, f.data.clone());
        core.write_pointer(&previous).unwrap();
        let read = core.read_pointer().unwrap().unwrap();
        let next = f.copy();
        let offline = f.base.join("offline-config");
        fs::rename(&config, &offline).unwrap();
        fs::write(&config, "unavailable configuration volume").unwrap();
        assert!(core.write_pointer_checked(&next, Some(&read)).is_err());
        assert_eq!(
            read_json::<Pointer>(&offline.join(POINTER_FILE)).unwrap(),
            previous
        );
        assert_eq!(
            fs::read(next.root.join("settings.json")).unwrap(),
            b"settings"
        );
        assert_eq!(fs::read(f.data.join("settings.json")).unwrap(), b"settings");
        fs::remove_file(&config).unwrap();
        fs::rename(&offline, &config).unwrap();
        core.write_pointer_checked(&next, Some(&read)).unwrap();
        assert_eq!(core.read_pointer().unwrap().unwrap().value(), &next);
    }

    #[test]
    fn restore_receipt_after_completed_publication_requires_full_manifest_validation() {
        for corrupt in [false, true] {
            let f = Fixture::new();
            let custom = f.custom("source");
            let old = Pointer::new(Mode::Custom, custom.clone());
            f.core.write_pointer(&old).unwrap();
            let incoming = incoming_path(&f.data).unwrap();
            fs::create_dir(&incoming).unwrap();
            let owner = IncomingMarker {
                version: 1,
                application: "RapidRAW".into(),
                operation: Uuid::new_v4(),
                target: f.data.clone(),
                source: custom.clone(),
                source_mode: Mode::Custom,
                target_mode: Mode::Default,
            };
            write_new_json(&incoming.join(INCOMING_MARKER), &owner).unwrap();
            fs::write(incoming.join("settings.json"), "complete settings").unwrap();
            let receipt = RestoreReceipt {
                owner: owner.clone(),
                entries: vec!["settings.json".into()],
                manifest: scan(&incoming, &AtomicBool::new(false)).unwrap(),
            };
            write_new_json(&f.data.join(RESTORE_MARKER), &receipt).unwrap();
            fs::rename(incoming.join("settings.json"), f.data.join("settings.json")).unwrap();
            f.core.remove_owned_incoming(&incoming, &owner).unwrap();
            if corrupt {
                f.put("settings.json", b"partial");
            }
            assert!(
                f.core
                    .default_target(std::slice::from_ref(&custom))
                    .is_err()
            );
            let result = f.core.recover_default_restore();
            if corrupt {
                assert!(result.is_err());
                assert!(f.data.join(RESTORE_MARKER).is_file());
            } else {
                result.unwrap();
                let target = f
                    .core
                    .default_target(std::slice::from_ref(&custom))
                    .unwrap();
                assert_eq!(target.state(), TargetState::ExistingDefault);
                assert!(f.core.use_existing_target(&target, false).is_err());
            }
            assert_eq!(f.core.read_pointer().unwrap().unwrap().value(), &old);
        }
    }

    #[test]
    fn linux_style_pointer_directory_is_fixed_and_cleanup_does_not_delete_it() {
        let f = Fixture::new();
        let config = f.base.join("xdg-config/id");
        fs::create_dir_all(&config).unwrap();
        let core = f
            .core
            .clone()
            .with_pointer_directory(config.clone())
            .unwrap();
        f.put("settings.json", b"user settings");
        let mut next = f.copy();
        core.attach_previous_cleanup(&mut next, None, 13, true)
            .unwrap();
        core.write_pointer(&next).unwrap();
        let read = core.read_pointer().unwrap().unwrap();
        let cleanup = core.plan_cleanup(&read).unwrap();
        core.execute_cleanup(&cleanup).unwrap();
        assert!(!f.data.exists());
        assert!(config.join(POINTER_FILE).is_file());
        assert_eq!(core.read_pointer().unwrap().unwrap().value(), &next);
    }

    #[test]
    fn legacy_pending_cleanup_never_implies_automatic_deletion() {
        let pending: PendingCleanup =
            serde_json::from_str(r#"{"paths":[],"bytes":0,"ask":false}"#).unwrap();
        assert!(!pending.automatic);
        assert!(!pending.ask);
    }

    #[test]
    fn pointer_only_restore_copies_data_and_keeps_old_pointer_until_commit() {
        let f = Fixture::new();
        let custom = f.custom("source");
        fs::write(custom.join("settings.json"), "custom settings").unwrap();
        fs::create_dir(custom.join("presets")).unwrap();
        fs::write(custom.join("presets/one"), "preset").unwrap();
        let old = Pointer::new(Mode::Custom, custom.clone());
        f.core.write_pointer(&old).unwrap();
        let read = f.core.read_pointer().unwrap().unwrap();
        let target = f
            .core
            .default_target(std::slice::from_ref(&custom))
            .unwrap();
        assert_eq!(target.state(), TargetState::PointerOnly);
        assert!(f.core.use_existing_target(&target, true).is_err());
        let plan = f
            .core
            .plan_copy(&custom, Mode::Custom, &target, &AtomicBool::new(false))
            .unwrap();
        let mut next = f
            .core
            .copy_to_target(&plan, u64::MAX, &AtomicBool::new(false), |_| {
                assert_eq!(f.core.read_pointer().unwrap().unwrap().value(), &old);
            })
            .unwrap();
        assert_eq!(f.core.read_pointer().unwrap().unwrap().value(), &old);
        assert_eq!(fs::read(f.data.join("presets/one")).unwrap(), b"preset");
        assert!(!f.data.join(RESTORE_MARKER).exists());
        assert!(!incoming_path(&f.data).unwrap().exists());
        f.core
            .attach_previous_cleanup(&mut next, Some(&read), 1, true)
            .unwrap();
        f.core.write_pointer_checked(&next, Some(&read)).unwrap();
        assert_eq!(f.core.read_pointer().unwrap().unwrap().value(), &next);
        assert!(custom.join("settings.json").is_file());
    }

    #[test]
    fn pointer_only_restore_cancel_and_late_user_file_leave_pointer_unchanged() {
        for cancel in [true, false] {
            let f = Fixture::new();
            let custom = f.custom("source");
            fs::write(custom.join("settings.json"), "custom settings").unwrap();
            let old = Pointer::new(Mode::Custom, custom.clone());
            f.core.write_pointer(&old).unwrap();
            let target = f
                .core
                .default_target(std::slice::from_ref(&custom))
                .unwrap();
            let plan = f
                .core
                .plan_copy(&custom, Mode::Custom, &target, &AtomicBool::new(false))
                .unwrap();
            let cancelled = AtomicBool::new(false);
            let result = f.core.copy_to_target(&plan, u64::MAX, &cancelled, |p| {
                if p.phase == Phase::Publishing {
                    if cancel {
                        cancelled.store(true, Ordering::Release);
                    } else {
                        f.put("new-user-data", b"never overwrite");
                    }
                }
            });
            assert!(result.is_err());
            assert_eq!(f.core.read_pointer().unwrap().unwrap().value(), &old);
            assert!(!f.data.join("settings.json").exists());
            assert!(!incoming_path(&f.data).unwrap().exists());
            if !cancel {
                assert_eq!(
                    fs::read(f.data.join("new-user-data")).unwrap(),
                    b"never overwrite"
                );
            }
        }
    }

    #[test]
    fn interrupted_pointer_only_restore_is_blocked_and_recoverable() {
        let f = Fixture::new();
        let custom = f.custom("source");
        let old = Pointer::new(Mode::Custom, custom.clone());
        f.core.write_pointer(&old).unwrap();
        let incoming = incoming_path(&f.data).unwrap();
        fs::create_dir(&incoming).unwrap();
        let owner = IncomingMarker {
            version: 1,
            application: "RapidRAW".into(),
            operation: Uuid::new_v4(),
            target: f.data.clone(),
            source: custom.clone(),
            source_mode: Mode::Custom,
            target_mode: Mode::Default,
        };
        write_new_json(&incoming.join(INCOMING_MARKER), &owner).unwrap();
        fs::write(incoming.join("first"), "first").unwrap();
        fs::write(incoming.join("second"), "second").unwrap();
        let receipt = RestoreReceipt {
            owner,
            entries: vec!["first".into(), "second".into()],
            manifest: scan(&incoming, &AtomicBool::new(false)).unwrap(),
        };
        write_new_json(&f.data.join(RESTORE_MARKER), &receipt).unwrap();
        fs::rename(incoming.join("first"), f.data.join("first")).unwrap();
        assert!(
            f.core
                .default_target(std::slice::from_ref(&custom))
                .is_err()
        );
        assert!(
            f.core
                .write_pointer(&Pointer::new(Mode::Default, f.data.clone()))
                .is_err()
        );
        assert_eq!(f.core.read_pointer().unwrap().unwrap().value(), &old);
        f.core.recover_default_restore().unwrap();
        f.core.recover_default_restore().unwrap();
        assert!(f.core.pointer_only(&f.data).unwrap());
        assert!(!incoming.exists());
        assert_eq!(f.core.read_pointer().unwrap().unwrap().value(), &old);
    }

    #[test]
    fn checked_pointer_commit_rejects_concurrent_change_and_retains_complete_target() {
        let f = Fixture::new();
        f.put("settings.json", b"settings");
        let old = Pointer::new(Mode::Default, f.data.clone());
        f.core.write_pointer(&old).unwrap();
        let read = f.core.read_pointer().unwrap().unwrap();
        let next = f.copy();
        let mut concurrent = old.clone();
        concurrent.pending_cleanup = Some(PendingCleanup {
            paths: vec![],
            custom_markers: BTreeMap::new(),
            bytes: 7,
            ask: false,
            automatic: false,
        });
        f.core.write_pointer(&concurrent).unwrap();
        assert!(f.core.write_pointer_checked(&next, Some(&read)).is_err());
        assert_eq!(
            fs::read(next.root.join("settings.json")).unwrap(),
            b"settings"
        );
        assert_eq!(f.core.read_pointer().unwrap().unwrap().value(), &concurrent);
    }

    #[test]
    fn cleanup_rejects_arbitrary_existing_path_before_any_deletion() {
        let f = Fixture::new();
        let active = f.custom("active");
        let other = f.base.join("photos");
        fs::create_dir(&other).unwrap();
        fs::write(other.join("keep.raw"), "original").unwrap();
        f.put("keep", b"old config");
        let mut pointer = Pointer::new(Mode::Custom, active);
        pointer.pending_cleanup = Some(PendingCleanup {
            paths: vec![f.data.clone(), other.clone()],
            custom_markers: BTreeMap::new(),
            bytes: 1,
            ask: true,
            automatic: false,
        });
        // Even forged raw pointer JSON cannot authorize an unmarked non-default directory.
        fs::write(f.core.pointer_path(), serde_json::to_vec(&pointer).unwrap()).unwrap();
        let read = f.core.read_pointer().unwrap().unwrap();
        assert!(f.core.plan_cleanup(&read).is_err());
        assert!(f.data.join("keep").exists());
        assert_eq!(fs::read(other.join("keep.raw")).unwrap(), b"original");
    }

    #[test]
    fn cleanup_rejects_active_root_and_ancestors_and_descendants() {
        let f = Fixture::new();
        let active = f.custom("active");
        fs::create_dir(active.join("nested")).unwrap();
        for path in [active.clone(), f.base.clone(), active.join("nested")] {
            let mut p = Pointer::new(Mode::Custom, active.clone());
            p.pending_cleanup = Some(PendingCleanup {
                paths: vec![path],
                custom_markers: BTreeMap::new(),
                bytes: 0,
                ask: false,
                automatic: false,
            });
            assert!(f.core.write_pointer(&p).is_err());
        }
        let mut p = Pointer::new(Mode::Default, f.data.clone());
        p.pending_cleanup = Some(PendingCleanup {
            paths: vec![f.local.clone()],
            custom_markers: BTreeMap::new(),
            bytes: 0,
            ask: false,
            automatic: false,
        });
        assert!(f.core.write_pointer(&p).is_err());
    }

    #[test]
    fn pointer_roundtrip_replacement_and_strict_schema() {
        let f = Fixture::new();
        assert!(f.core.read_pointer().unwrap().is_none());
        let default = Pointer::new(Mode::Default, f.data.clone());
        f.core.write_pointer(&default).unwrap();
        assert_eq!(f.core.read_pointer().unwrap().unwrap().value(), &default);
        let custom = Pointer::new(Mode::Custom, f.custom("中文 [data]"));
        f.core.write_pointer(&custom).unwrap();
        assert_eq!(f.core.read_pointer().unwrap().unwrap().value(), &custom);
        assert!(
            fs::read_to_string(f.core.pointer_path())
                .unwrap()
                .contains("\"version\": 1")
        );
        assert_eq!(fs::read_dir(&f.data).unwrap().count(), 1);
        let mut bad = custom.clone();
        bad.version = 2;
        assert!(f.core.write_pointer(&bad).is_err());
        assert_eq!(f.core.read_pointer().unwrap().unwrap().value(), &custom);
        for json in [
            r#"{"version":2,"mode":"default","root":"/x"}"#,
            "{broken",
            r#"{"version":1,"mode":"other","root":"/x"}"#,
        ] {
            fs::write(f.core.pointer_path(), json).unwrap();
            assert!(f.core.read_pointer().is_err());
        }
    }

    #[test]
    fn pointer_directory_is_never_replaced_and_invalid_update_keeps_old_pointer() {
        let f = Fixture::new();
        let pointer = Pointer::new(Mode::Default, f.data.clone());
        f.core.write_pointer(&pointer).unwrap();
        let mut invalid_pointer = pointer.clone();
        invalid_pointer.root = f.base.join("arbitrary");
        assert!(f.core.write_pointer(&invalid_pointer).is_err());
        assert_eq!(f.core.read_pointer().unwrap().unwrap().value(), &pointer);
        fs::remove_file(f.core.pointer_path()).unwrap();
        fs::create_dir(f.core.pointer_path()).unwrap();
        fs::write(f.core.pointer_path().join("keep"), "sentinel").unwrap();
        assert!(f.core.write_pointer(&pointer).is_err());
        assert_eq!(
            fs::read(f.core.pointer_path().join("keep")).unwrap(),
            b"sentinel"
        );
    }

    #[test]
    fn missing_custom_media_never_falls_back_or_recreates() {
        let f = Fixture::new();
        let root = f.custom("external");
        f.core
            .write_pointer(&Pointer::new(Mode::Custom, root.clone()))
            .unwrap();
        fs::rename(&root, f.base.join("unplugged")).unwrap();
        assert!(f.core.read_pointer().is_err());
        assert!(!root.exists());
        assert!(f.core.pointer_path().exists());
    }

    #[test]
    fn marker_is_validated_and_relocated_data_can_be_reselected() {
        let f = Fixture::new();
        let root = f.custom("marked");
        assert!(f.core.has_data_marker(&root).unwrap());
        let relocated = f.base.join("relocated");
        fs::rename(root, &relocated).unwrap();
        assert!(f.core.has_data_marker(&relocated).unwrap());
        let target = f.core.select_custom_target(&relocated, &[]).unwrap();
        assert!(f.core.use_existing_target(&target, false).is_err());
        assert_eq!(
            f.core.use_existing_target(&target, true).unwrap().root,
            relocated
        );
        fs::write(relocated.join(DATA_MARKER), "").unwrap();
        assert!(f.core.has_data_marker(&relocated).is_err());
        assert!(f.core.select_custom_target(&relocated, &[]).is_err());
    }

    #[test]
    fn selection_dedicated_child_or_confirmed_marked_root() {
        let f = Fixture::new();
        let target = f.target();
        assert_eq!(target.root(), f.base.join("destination/RapidRAW Data"));
        assert_eq!(target.state(), TargetState::New);
        assert!(!target.root().exists());
        let root = f.custom("existing");
        fs::write(root.join("settings.json"), "keep").unwrap();
        let existing = f
            .core
            .select_custom_target(&root, std::slice::from_ref(&f.data))
            .unwrap();
        assert_eq!(existing.root(), root);
        assert_eq!(existing.state(), TargetState::ExistingData);
        assert!(f.core.use_existing_target(&existing, false).is_err());
        let p = f.core.use_existing_target(&existing, true).unwrap();
        assert_eq!(p.root, root);
        assert_eq!(fs::read(root.join("settings.json")).unwrap(), b"keep");
        assert!(
            f.core
                .plan_copy(&f.data, Mode::Default, &existing, &AtomicBool::new(false))
                .is_err()
        );
    }

    #[test]
    fn strict_paths_reject_relative_network_system_install_and_overlap() {
        let f = Fixture::new();
        for path in [
            PathBuf::from("relative"),
            PathBuf::from("\\\\server\\share"),
            PathBuf::from("//server/share"),
            f.base.join("system/child"),
            f.base.join("install/data"),
            f.base.join("a/../b"),
        ] {
            assert!(
                f.core.select_custom_target(&path, &[]).is_err(),
                "{}",
                path.display()
            );
        }
        fs::create_dir_all(f.data.join("nested")).unwrap();
        assert!(
            f.core
                .select_custom_target(&f.data.join("nested"), std::slice::from_ref(&f.data))
                .is_err()
        );
        assert!(
            f.core
                .inspect_target(f.base.clone(), Mode::Custom, std::slice::from_ref(&f.data))
                .is_err()
        );
        assert!(
            f.core
                .validate_root(&f.base.join("not-default"), Mode::Default)
                .is_err()
        );
    }

    #[test]
    fn unmarked_existing_directory_and_file_are_never_overwritten() {
        for directory in [false, true] {
            let f = Fixture::new();
            let root = f.target().root;
            if directory {
                fs::create_dir(&root).unwrap();
            } else {
                fs::write(&root, "sentinel").unwrap();
            }
            assert!(
                f.core
                    .select_custom_target(
                        &f.base.join("destination"),
                        std::slice::from_ref(&f.data)
                    )
                    .is_err()
            );
            if directory {
                assert!(root.is_dir());
            } else {
                assert_eq!(fs::read(&root).unwrap(), b"sentinel");
            }
        }
    }

    #[test]
    fn successful_copy_preserves_source_excludes_metadata_and_disposable_data() {
        let f = Fixture::new();
        f.put("settings.json", b"settings");
        f.put("models/model.bin", &[7; 10000]);
        f.put("edits/中文 [1].json", b"edits");
        f.put("history.json", b"history");
        f.put("caches/excluded", b"cache");
        f.put("logs/excluded", b"log");
        f.put("EBWebView/excluded", b"webview");
        f.put(DATA_MARKER, b"not migrated");
        fs::create_dir_all(f.data.join("empty/sub")).unwrap();
        let default = Pointer::new(Mode::Default, f.data.clone());
        f.core.write_pointer(&default).unwrap();
        fs::write(f.local.join("local-cache"), "cache").unwrap();
        let plan = f.plan();
        assert_eq!(plan.manifest.files.len(), 4);
        let mut phases = Vec::new();
        let p = f
            .core
            .copy_to_target(&plan, u64::MAX, &AtomicBool::new(false), |p| {
                phases.push(p.phase)
            })
            .unwrap();
        for path in [
            "settings.json",
            "models/model.bin",
            "edits/中文 [1].json",
            "history.json",
        ] {
            assert_eq!(
                fs::read(p.root.join(path)).unwrap(),
                fs::read(f.data.join(path)).unwrap()
            );
        }
        assert!(p.root.join("empty/sub").is_dir());
        for path in ["caches", "logs", "EBWebView", POINTER_FILE, "local-cache"] {
            assert!(!p.root.join(path).exists());
        }
        assert!(f.core.has_data_marker(&p.root).unwrap());
        assert!(f.data.join("settings.json").exists());
        assert!(!incoming_path(&p.root).unwrap().exists());
        assert_eq!(f.core.read_pointer().unwrap().unwrap().value(), &default);
        assert!(
            phases.contains(&Phase::Copying)
                && phases.contains(&Phase::Verifying)
                && phases.contains(&Phase::Publishing)
        );
    }

    #[test]
    fn existing_default_requires_confirmed_direct_use_without_merge() {
        let f = Fixture::new();
        let custom = f.custom("source");
        fs::write(custom.join("source-only"), "source").unwrap();
        f.put("settings.json", b"default existing");
        let target = f
            .core
            .default_target(std::slice::from_ref(&custom))
            .unwrap();
        assert_eq!(target.state(), TargetState::ExistingDefault);
        assert!(f.core.use_existing_target(&target, false).is_err());
        assert!(
            f.core
                .plan_copy(&custom, Mode::Custom, &target, &AtomicBool::new(false))
                .is_err()
        );
        let p = f.core.use_existing_target(&target, true).unwrap();
        assert_eq!(p.mode, Mode::Default);
        assert!(!f.data.join("source-only").exists());
        assert_eq!(
            fs::read(f.data.join("settings.json")).unwrap(),
            b"default existing"
        );
    }

    #[test]
    fn restore_default_without_marker_when_target_does_not_exist() {
        let f = Fixture::new();
        let custom = f.custom("source");
        fs::write(custom.join("settings.json"), "settings").unwrap();
        fs::create_dir_all(custom.join("caches")).unwrap();
        fs::write(custom.join("caches/cache"), "cache").unwrap();
        fs::remove_dir(&f.data).unwrap();
        let target = f
            .core
            .default_target(std::slice::from_ref(&custom))
            .unwrap();
        let plan = f
            .core
            .plan_copy(&custom, Mode::Custom, &target, &AtomicBool::new(false))
            .unwrap();
        let p = f
            .core
            .copy_to_target(&plan, u64::MAX, &AtomicBool::new(false), |_| {})
            .unwrap();
        assert_eq!(p.mode, Mode::Default);
        assert_eq!(p.root, f.data);
        assert!(!p.root.join(DATA_MARKER).exists());
        assert!(!p.root.join("caches").exists());
        assert_eq!(fs::read(p.root.join("settings.json")).unwrap(), b"settings");
        f.core.write_pointer(&p).unwrap();
    }

    #[test]
    fn cancellation_before_and_during_copy_removes_only_owned_staging() {
        let f = Fixture::new();
        f.put("large", &vec![5; BUFFER_SIZE * 4]);
        let plan = f.plan();
        let cancel = AtomicBool::new(true);
        assert!(matches!(
            f.core.copy_to_target(&plan, u64::MAX, &cancel, |_| {}),
            Err(Error::Cancelled)
        ));
        assert!(!incoming_path(plan.target()).unwrap().exists());
        cancel.store(false, Ordering::Relaxed);
        let result = f.core.copy_to_target(&plan, u64::MAX, &cancel, |p| {
            if p.phase == Phase::Copying {
                cancel.store(true, Ordering::Relaxed);
            }
        });
        assert!(matches!(result, Err(Error::Cancelled)), "{result:?}");
        assert!(!plan.target().exists());
        assert!(!incoming_path(plan.target()).unwrap().exists());
        assert_eq!(
            fs::metadata(f.data.join("large")).unwrap().len(),
            (BUFFER_SIZE * 4) as u64
        );
        assert!(f.core.read_pointer().unwrap().is_none());
    }

    #[test]
    fn ownership_change_during_cancellation_is_reported_and_never_deleted() {
        let f = Fixture::new();
        f.put("a", b"source");
        let plan = f.plan();
        let incoming = incoming_path(plan.target()).unwrap();
        let cancel = AtomicBool::new(false);
        let result = f.core.copy_to_target(&plan, u64::MAX, &cancel, |p| {
            if p.phase == Phase::Copying {
                fs::write(incoming.join(INCOMING_MARKER), "replaced ownership").unwrap();
                cancel.store(true, Ordering::Relaxed);
            }
        });
        assert!(matches!(result, Err(Error::Rollback { .. })), "{result:?}");
        assert!(incoming.join("a").is_file());
        assert!(!plan.target().exists());
        assert_eq!(fs::read(f.data.join("a")).unwrap(), b"source");
        assert!(f.core.inspect_stale_incoming(&plan.target).is_err());
    }

    #[test]
    fn insufficient_space_never_creates_incoming() {
        let f = Fixture::new();
        f.put("data", &[1; 11]);
        let plan = f.plan();
        assert_eq!(plan.manifest.required_free_bytes().unwrap(), 13);
        assert!(
            f.core
                .copy_to_target(&plan, 12, &AtomicBool::new(false), |_| {})
                .is_err()
        );
        assert!(!incoming_path(plan.target()).unwrap().exists());
    }

    #[test]
    fn stale_pointer_temp_is_excluded_but_unknown_user_data_is_retained() {
        let f = Fixture::new();
        f.put(".rapidraw-pointer-interrupted.tmp", b"stale pointer");
        f.put("cache/user-data", b"unknown data must survive");
        f.put(".data-location.lock", b"unknown file");
        let pointer = f.copy();
        assert!(
            !pointer
                .root
                .join(".rapidraw-pointer-interrupted.tmp")
                .exists()
        );
        assert!(pointer.root.join("cache/user-data").is_file());
        assert!(pointer.root.join(".data-location.lock").is_file());
    }

    #[cfg(unix)]
    #[test]
    fn copied_credentials_are_not_made_group_or_world_readable() {
        use std::os::unix::fs::PermissionsExt;
        let f = Fixture::new();
        f.put("settings.json", b"sensitive settings");
        let pointer = f.copy();
        assert_eq!(
            fs::metadata(pointer.root.join("settings.json"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
    }

    #[test]
    fn source_changes_before_copy_are_rejected() {
        let f = Fixture::new();
        f.put("a", b"before");
        let plan = f.plan();
        f.put("a", b"changed");
        assert!(matches!(
            f.core
                .copy_to_target(&plan, u64::MAX, &AtomicBool::new(false), |_| {}),
            Err(Error::SourceChanged(_))
        ));
        assert!(!plan.target().exists());
    }

    #[test]
    fn cancellation_during_verification_and_publication_removes_owned_incoming() {
        for phase in [Phase::Verifying, Phase::Publishing] {
            let f = Fixture::new();
            f.put("a", b"source");
            let plan = f.plan();
            let cancel = AtomicBool::new(false);
            let result = f.core.copy_to_target(&plan, u64::MAX, &cancel, |p| {
                if p.phase == phase {
                    cancel.store(true, Ordering::Relaxed);
                }
            });
            assert!(matches!(result, Err(Error::Cancelled)), "{result:?}");
            assert!(!plan.target().exists());
            assert!(!incoming_path(plan.target()).unwrap().exists());
            assert_eq!(fs::read(f.data.join("a")).unwrap(), b"source");
        }
    }

    #[test]
    fn source_change_in_already_copied_file_or_membership_fails() {
        for change in [0, 1, 2] {
            let f = Fixture::new();
            f.put("a", b"aaaa");
            f.put("b", b"bbbb");
            let plan = f.plan();
            let result = f
                .core
                .copy_to_target(&plan, u64::MAX, &AtomicBool::new(false), |p| {
                    if p.phase == Phase::CheckingSource {
                        match change {
                            0 => f.put("a", b"zzzz"),
                            1 => f.put("new", b"new"),
                            _ => fs::remove_file(f.data.join("a")).unwrap(),
                        }
                    }
                });
            assert!(result.is_err());
            assert!(!plan.target().exists());
            assert!(!incoming_path(plan.target()).unwrap().exists());
        }
    }

    #[test]
    fn source_change_during_buffer_copy_fails() {
        let f = Fixture::new();
        f.put("large", &vec![5; BUFFER_SIZE * 3]);
        let plan = f.plan();
        let mut changed = false;
        let result = f
            .core
            .copy_to_target(&plan, u64::MAX, &AtomicBool::new(false), |p| {
                if p.phase == Phase::Copying && !changed {
                    fs::write(f.data.join("large"), "truncated").unwrap();
                    changed = true;
                }
            });
        assert!(result.is_err());
        assert!(!plan.target().exists());
        assert!(!incoming_path(plan.target()).unwrap().exists());
    }

    #[test]
    fn per_file_hash_detects_same_size_corruption_and_cleans_staging() {
        let f = Fixture::new();
        f.put("a", b"aaaa");
        let plan = f.plan();
        let incoming = incoming_path(plan.target()).unwrap();
        let result = f
            .core
            .copy_to_target(&plan, u64::MAX, &AtomicBool::new(false), |p| {
                if p.phase == Phase::Verifying {
                    fs::write(incoming.join("a"), "zzzz").unwrap();
                }
            });
        assert!(matches!(result, Err(Error::Verification(_))), "{result:?}");
        assert!(!incoming.exists());
        assert_eq!(fs::read(f.data.join("a")).unwrap(), b"aaaa");
    }

    #[test]
    fn last_callback_corruption_is_also_detected() {
        let f = Fixture::new();
        f.put("a", b"aaaa");
        let plan = f.plan();
        let incoming = incoming_path(plan.target()).unwrap();
        let result = f
            .core
            .copy_to_target(&plan, u64::MAX, &AtomicBool::new(false), |p| {
                if p.phase == Phase::Publishing {
                    fs::write(incoming.join("a"), "zzzz").unwrap();
                }
            });
        assert!(matches!(result, Err(Error::Verification(_))));
        assert!(!plan.target().exists());
    }

    #[test]
    fn target_appearing_during_copy_is_never_overwritten_even_empty_directory() {
        for directory in [false, true] {
            let f = Fixture::new();
            f.put("a", b"data");
            let plan = f.plan();
            let result = f
                .core
                .copy_to_target(&plan, u64::MAX, &AtomicBool::new(false), |p| {
                    if p.phase == Phase::Publishing {
                        if directory {
                            fs::create_dir(plan.target()).unwrap();
                        } else {
                            fs::write(plan.target(), "sentinel").unwrap();
                        }
                    }
                });
            assert!(matches!(result, Err(Error::AlreadyExists(_))), "{result:?}");
            if directory {
                assert_eq!(fs::read_dir(plan.target()).unwrap().count(), 0);
            } else {
                assert_eq!(fs::read(plan.target()).unwrap(), b"sentinel");
            }
            assert!(!incoming_path(plan.target()).unwrap().exists());
        }
    }

    #[test]
    fn unrelated_incoming_is_neither_overwritten_nor_deleted() {
        for directory in [false, true] {
            let f = Fixture::new();
            f.put("a", b"data");
            let plan = f.plan();
            let incoming = incoming_path(plan.target()).unwrap();
            if directory {
                fs::create_dir(&incoming).unwrap();
                fs::write(incoming.join("keep"), "sentinel").unwrap();
            } else {
                fs::write(&incoming, "sentinel").unwrap();
            }
            assert!(
                f.core
                    .copy_to_target(&plan, u64::MAX, &AtomicBool::new(false), |_| {})
                    .is_err()
            );
            assert!(f.core.inspect_stale_incoming(&plan.target).is_err());
            assert_eq!(
                fs::read(if directory {
                    incoming.join("keep")
                } else {
                    incoming
                })
                .unwrap(),
                b"sentinel"
            );
        }
    }

    #[test]
    fn interrupted_owned_incoming_is_validated_discarded_and_can_retry() {
        let f = Fixture::new();
        f.put("a", b"data");
        let target = f.target();
        let stale = f.owned_incoming(&target);
        let found = f.core.inspect_stale_incoming(&target).unwrap().unwrap();
        assert_eq!(found.path, stale.path);
        assert!(f.core.read_pointer().unwrap().is_none());
        f.core.discard_stale_incoming(&found).unwrap();
        assert!(!stale.path.exists());
        let p = f.copy();
        assert_eq!(fs::read(p.root.join("a")).unwrap(), b"data");
    }

    #[test]
    fn stale_marker_wrong_target_or_changed_owner_cannot_delete() {
        let f = Fixture::new();
        let target = f.target();
        let stale = f.owned_incoming(&target);
        let mut forged = stale.marker.clone();
        forged.operation = Uuid::new_v4();
        fs::write(
            stale.path.join(INCOMING_MARKER),
            serde_json::to_vec(&forged).unwrap(),
        )
        .unwrap();
        assert!(f.core.discard_stale_incoming(&stale).is_err());
        assert!(stale.path.join("partial").exists());
        forged.target = f.base.join("some-other-target");
        fs::write(
            stale.path.join(INCOMING_MARKER),
            serde_json::to_vec(&forged).unwrap(),
        )
        .unwrap();
        assert!(f.core.inspect_stale_incoming(&target).is_err());
        assert!(stale.path.join("partial").exists());
    }

    #[test]
    fn interrupted_copy_leaves_owned_staging_and_old_pointer_intact() {
        let f = Fixture::new();
        f.put("a", &vec![3; BUFFER_SIZE * 3]);
        let old = Pointer::new(Mode::Default, f.data.clone());
        f.core.write_pointer(&old).unwrap();
        let plan = f.plan();
        let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = f
                .core
                .copy_to_target(&plan, u64::MAX, &AtomicBool::new(false), |p| {
                    if p.phase == Phase::Copying {
                        panic!("simulated abrupt interruption");
                    }
                });
        }));
        assert!(panic.is_err());
        assert!(!plan.target().exists());
        assert_eq!(f.core.read_pointer().unwrap().unwrap().value(), &old);
        let stale = f
            .core
            .inspect_stale_incoming(&plan.target)
            .unwrap()
            .unwrap();
        f.core.discard_stale_incoming(&stale).unwrap();
        let copied = f
            .core
            .copy_to_target(&plan, u64::MAX, &AtomicBool::new(false), |_| {})
            .unwrap();
        assert!(copied.root.join("a").exists());
    }

    #[test]
    fn foreign_or_stale_pointer_cannot_supply_cleanup_history() {
        let f = Fixture::new();
        let other = Fixture::new();
        let old = Pointer::new(Mode::Default, other.data.clone());
        other.core.write_pointer(&old).unwrap();
        let foreign = other.core.read_pointer().unwrap().unwrap();
        let mut next = f.copy();
        assert!(
            f.core
                .attach_previous_cleanup(&mut next, Some(&foreign), 0, false)
                .is_err()
        );
        assert!(f.core.plan_cleanup(&foreign).is_err());
        let original = Pointer::new(Mode::Default, f.data.clone());
        f.core.write_pointer(&original).unwrap();
        let stale = f.core.read_pointer().unwrap().unwrap();
        f.core.write_pointer(&next).unwrap();
        assert!(
            f.core
                .attach_previous_cleanup(&mut next, Some(&stale), 0, false)
                .is_err()
        );
    }

    #[test]
    fn cleanup_defaults_preserves_fixed_pointer_and_unrelated_files() {
        let f = Fixture::new();
        f.put("old/settings", b"settings");
        fs::write(f.local.join("cache"), "cache").unwrap();
        let unrelated = f.base.join("photos.raw");
        fs::write(&unrelated, "original").unwrap();
        let mut next = f.copy();
        f.core
            .attach_previous_cleanup(&mut next, None, 100, true)
            .unwrap();
        f.core.write_pointer(&next).unwrap();
        let read = f.core.read_pointer().unwrap().unwrap();
        let cleanup = f.core.plan_cleanup(&read).unwrap();
        assert_eq!(cleanup.paths().count(), 2);
        assert_eq!(cleanup.bytes(), 100);
        assert!(cleanup.ask());
        f.core.execute_cleanup(&cleanup).unwrap();
        assert_eq!(fs::read_dir(&f.data).unwrap().count(), 1);
        assert!(f.core.pointer_path().is_file());
        assert!(!f.local.exists());
        assert!(next.root.join("old/settings").exists());
        assert_eq!(fs::read(unrelated).unwrap(), b"original");
        f.core.execute_cleanup(&cleanup).unwrap();
    }

    #[test]
    fn custom_cleanup_requires_historical_pointer_and_matching_marker() {
        let f = Fixture::new();
        let old = f.custom("old");
        fs::write(old.join("user-data"), "old").unwrap();
        f.core
            .write_pointer(&Pointer::new(Mode::Custom, old.clone()))
            .unwrap();
        let previous = f.core.read_pointer().unwrap().unwrap();
        let mut next = Pointer::new(Mode::Default, f.data.clone());
        f.core
            .attach_previous_cleanup(&mut next, Some(&previous), 3, false)
            .unwrap();
        f.core.write_pointer(&next).unwrap();
        let live = f.core.read_pointer().unwrap().unwrap();
        let cleanup = f.core.plan_cleanup(&live).unwrap();
        let original = fs::read(old.join(DATA_MARKER)).unwrap();
        fs::remove_file(old.join(DATA_MARKER)).unwrap();
        assert!(f.core.execute_cleanup(&cleanup).is_err());
        assert!(old.join("user-data").exists());
        fs::write(old.join(DATA_MARKER), original).unwrap();
        f.core.execute_cleanup(&cleanup).unwrap();
        assert!(!old.exists());
        assert!(f.data.is_dir());
    }

    #[test]
    fn replacement_before_cleanup_planning_is_never_adopted_across_migrations() {
        let f = Fixture::new();
        let old = f.custom("old");
        fs::write(old.join("original"), "historical data").unwrap();
        let original = f.core.read_data_marker(&old).unwrap();
        let retired = f.retire_custom(&old);
        assert_eq!(
            retired.pending_cleanup.as_ref().unwrap().custom_markers[&old],
            original.id
        );
        fs::rename(&old, f.base.join("kept-original")).unwrap();
        let replacement = f.custom("old");
        fs::write(replacement.join("irreplaceable"), "dataset B").unwrap();
        assert_ne!(
            f.core.read_data_marker(&replacement).unwrap().id,
            original.id
        );

        // Startup and a later migration must retain A's UUID without consulting B's marker.
        let live = f.core.read_pointer().unwrap().unwrap();
        assert!(f.core.plan_cleanup(&live).is_err());
        let mut next = Pointer::new(Mode::Custom, f.custom("next"));
        f.core
            .attach_previous_cleanup(&mut next, Some(&live), 3, true)
            .unwrap();
        assert_eq!(
            next.pending_cleanup.as_ref().unwrap().custom_markers[&old],
            original.id
        );
        f.core.write_pointer_checked(&next, Some(&live)).unwrap();
        let restarted = f.core.read_pointer().unwrap().unwrap();
        assert!(f.core.plan_cleanup(&restarted).is_err());
        assert_eq!(
            fs::read(replacement.join("irreplaceable")).unwrap(),
            b"dataset B"
        );
        assert_eq!(
            fs::read(f.base.join("kept-original/original")).unwrap(),
            b"historical data"
        );
    }

    #[test]
    fn legacy_version_one_custom_cleanup_is_readable_but_never_adopts_a_marker() {
        let f = Fixture::new();
        let old = f.custom("legacy");
        fs::write(old.join("keep"), "legacy data").unwrap();
        let raw = serde_json::json!({
            "version": 1, "mode": "default", "root": f.data,
            "pendingCleanup": { "paths": [old], "bytes": 3, "ask": false, "automatic": true }
        });
        fs::write(f.core.pointer_path(), serde_json::to_vec(&raw).unwrap()).unwrap();
        let live = f.core.read_pointer().unwrap().unwrap();
        assert!(
            live.value()
                .pending_cleanup
                .as_ref()
                .unwrap()
                .custom_markers
                .is_empty()
        );
        assert!(f.core.plan_cleanup(&live).is_err()); // Applies even with automatic=true.
        let mut next = Pointer::new(Mode::Custom, f.custom("next"));
        f.core
            .attach_previous_cleanup(&mut next, Some(&live), 3, true)
            .unwrap();
        assert!(
            next.pending_cleanup
                .as_ref()
                .unwrap()
                .custom_markers
                .is_empty()
        );
        f.core.write_pointer_checked(&next, Some(&live)).unwrap();
        assert!(
            f.core
                .plan_cleanup(&f.core.read_pointer().unwrap().unwrap())
                .is_err()
        );
        assert_eq!(fs::read(old.join("keep")).unwrap(), b"legacy data");
    }

    #[test]
    fn inactive_missing_marker_or_empty_partial_cleanup_never_blocks_active_restart_or_keep() {
        for empty in [false, true] {
            let f = Fixture::new();
            let old = f.custom("old");
            let mut pointer = f.retire_custom(&old);
            fs::remove_file(old.join(DATA_MARKER)).unwrap();
            if !empty {
                fs::write(old.join("keep"), "unproven remaining data").unwrap();
            }
            f.core.validate_active_root(&f.data, Mode::Default).unwrap();
            let restarted = f.core.read_pointer().unwrap().unwrap();
            assert!(f.core.plan_cleanup(&restarted).is_err());
            // The normal Keep action remains possible even if marker recovery failed.
            pointer.pending_cleanup.as_mut().unwrap().ask = false;
            f.core
                .write_pointer_checked(&pointer, Some(&restarted))
                .unwrap();
            assert_eq!(f.core.read_pointer().unwrap().unwrap().value(), &pointer);
            if !empty {
                assert_eq!(
                    fs::read(old.join("keep")).unwrap(),
                    b"unproven remaining data"
                );
            }
        }
    }

    #[test]
    fn unavailable_inactive_drive_does_not_block_active_restart_or_later_migration() {
        let f = Fixture::new();
        let drive = f.base.join("old-drive");
        fs::create_dir(&drive).unwrap();
        let old = f.custom("old-drive/data");
        let retired = f.retire_custom(&old);
        fs::rename(&drive, f.base.join("offline-drive")).unwrap();
        // A failed mount/non-directory ancestor makes any actual old-root probe fail.
        fs::write(&drive, "offline volume").unwrap();
        assert!(checked_path(&old).is_err());
        let restarted = f.core.read_pointer().unwrap().unwrap();
        assert_eq!(restarted.value(), &retired);
        f.core.validate_active_root(&f.data, Mode::Default).unwrap();
        assert!(f.core.plan_cleanup(&restarted).is_err());
        let mut next = Pointer::new(Mode::Custom, f.custom("next"));
        f.core
            .attach_previous_cleanup(&mut next, Some(&restarted), 3, true)
            .unwrap();
        assert_eq!(
            next.pending_cleanup.as_ref().unwrap().custom_markers,
            retired.pending_cleanup.unwrap().custom_markers
        );
        f.core
            .write_pointer_checked(&next, Some(&restarted))
            .unwrap();
        assert_eq!(f.core.read_pointer().unwrap().unwrap().value(), &next);
    }

    #[cfg(unix)]
    #[test]
    fn inactive_path_replaced_by_link_to_active_is_readable_but_cleanup_is_refused() {
        let f = Fixture::new();
        let old = f.custom("old");
        let pointer = f.retire_custom(&old);
        fs::rename(&old, f.base.join("kept-old")).unwrap();
        std::os::unix::fs::symlink(&f.data, &old).unwrap();
        let restarted = f.core.read_pointer().unwrap().unwrap();
        assert_eq!(restarted.value(), &pointer);
        assert!(f.core.plan_cleanup(&restarted).is_err());
        assert!(f.core.pointer_path().is_file());
    }

    #[test]
    fn cleanup_plan_becomes_invalid_after_pointer_change() {
        let f = Fixture::new();
        f.put("old", b"old");
        let mut next = f.copy();
        f.core
            .attach_previous_cleanup(&mut next, None, 3, true)
            .unwrap();
        f.core.write_pointer(&next).unwrap();
        let cleanup = f
            .core
            .plan_cleanup(&f.core.read_pointer().unwrap().unwrap())
            .unwrap();
        f.core
            .write_pointer(&Pointer::new(Mode::Default, f.data.clone()))
            .unwrap();
        assert!(f.core.execute_cleanup(&cleanup).is_err());
        assert!(f.data.join("old").exists());
    }

    #[test]
    fn cleanup_rejects_replaced_marker_and_overlapping_pending_entries() {
        let f = Fixture::new();
        let old = f.custom("old");
        fs::write(old.join("keep"), "sentinel").unwrap();
        f.core
            .write_pointer(&Pointer::new(Mode::Custom, old.clone()))
            .unwrap();
        let previous = f.core.read_pointer().unwrap().unwrap();
        let mut next = Pointer::new(Mode::Default, f.data.clone());
        f.core
            .attach_previous_cleanup(&mut next, Some(&previous), 0, true)
            .unwrap();
        f.core.write_pointer(&next).unwrap();
        let plan = f
            .core
            .plan_cleanup(&f.core.read_pointer().unwrap().unwrap())
            .unwrap();
        fs::write(
            old.join(DATA_MARKER),
            serde_json::to_vec(&DataMarker {
                version: 1,
                application: "RapidRAW".into(),
                id: Uuid::new_v4(),
            })
            .unwrap(),
        )
        .unwrap();
        assert!(f.core.execute_cleanup(&plan).is_err());
        assert_eq!(fs::read(old.join("keep")).unwrap(), b"sentinel");
        next.pending_cleanup.as_mut().unwrap().paths.push(old);
        assert!(f.core.write_pointer(&next).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn symlink_ancestor_source_pointer_marker_incoming_and_cleanup_are_refused() {
        use std::os::unix::fs::symlink;
        let f = Fixture::new();
        let outside = f.base.join("outside");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("keep"), "sentinel").unwrap();
        let alias = f.base.join("alias");
        symlink(&outside, &alias).unwrap();
        assert!(
            f.core
                .select_custom_target(&alias.join("missing"), &[])
                .is_err()
        );
        symlink(outside.join("keep"), f.data.join("link")).unwrap();
        assert!(
            f.core
                .plan_copy(&f.data, Mode::Default, &f.target(), &AtomicBool::new(false))
                .is_err()
        );
        fs::remove_file(f.data.join("link")).unwrap();
        symlink(outside.join("keep"), f.core.pointer_path()).unwrap();
        assert!(f.core.read_pointer().is_err());
        assert!(
            f.core
                .write_pointer(&Pointer::new(Mode::Default, f.data.clone()))
                .is_err()
        );
        fs::remove_file(f.core.pointer_path()).unwrap();
        let custom = f.custom("custom");
        fs::remove_file(custom.join(DATA_MARKER)).unwrap();
        symlink(outside.join("keep"), custom.join(DATA_MARKER)).unwrap();
        assert!(f.core.has_data_marker(&custom).is_err());
        let incoming = incoming_path(f.target().root()).unwrap();
        symlink(&outside, &incoming).unwrap();
        assert!(f.core.inspect_stale_incoming(&f.target()).is_err());
        assert!(
            f.core
                .copy_to_target(&f.plan(), u64::MAX, &AtomicBool::new(false), |_| {})
                .is_err()
        );
        fs::remove_file(&incoming).unwrap();
        let mut next = f.copy();
        f.core
            .attach_previous_cleanup(&mut next, None, 0, true)
            .unwrap();
        f.core.write_pointer(&next).unwrap();
        symlink(&outside, f.local.join("junction-like")).unwrap();
        assert!(
            f.core
                .plan_cleanup(&f.core.read_pointer().unwrap().unwrap())
                .is_err()
        );
        assert_eq!(fs::read(outside.join("keep")).unwrap(), b"sentinel");
    }

    #[cfg(unix)]
    #[test]
    fn link_added_after_cleanup_preflight_still_fails_without_deleting_other_roots() {
        use std::os::unix::fs::symlink;
        let f = Fixture::new();
        f.put("keep", b"old");
        let mut next = f.copy();
        f.core
            .attach_previous_cleanup(&mut next, None, 0, false)
            .unwrap();
        f.core.write_pointer(&next).unwrap();
        let cleanup = f
            .core
            .plan_cleanup(&f.core.read_pointer().unwrap().unwrap())
            .unwrap();
        symlink(&next.root, f.local.join("link")).unwrap();
        assert!(f.core.execute_cleanup(&cleanup).is_err());
        assert!(f.data.join("keep").exists());
        assert!(next.root.join("keep").exists());
    }

    #[cfg(unix)]
    #[test]
    fn owned_stale_with_link_never_traverses_or_deletes_external_data() {
        use std::os::unix::fs::symlink;
        let f = Fixture::new();
        let stale = f.owned_incoming(&f.target());
        let outside = f.base.join("outside");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("keep"), "sentinel").unwrap();
        symlink(&outside, stale.path.join("link")).unwrap();
        assert!(f.core.discard_stale_incoming(&stale).is_err());
        assert!(stale.path.join("partial").exists());
        assert_eq!(fs::read(outside.join("keep")).unwrap(), b"sentinel");
    }

    #[cfg(windows)]
    #[test]
    fn windows_aliases_devices_and_case_overlap_are_rejected() {
        let f = Fixture::new();
        for name in ["NUL", "CON.txt", "name.", "name ", "file:stream", "COM1"] {
            assert!(checked_path(&f.base.join(name)).is_err());
        }
        assert!(checked_path(Path::new(r"\\?\C:\data")).is_err());
        assert!(overlaps(Path::new(r"C:\Data"), Path::new(r"c:\DATA\child")));
    }
}
