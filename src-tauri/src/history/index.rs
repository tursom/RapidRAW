use std::collections::HashSet;
use std::fs;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::directory;
use crate::edit_store::{from_stored_path, normalized, to_stored_path};
use crate::file_management::{ImageFile, write_file_atomic};
use crate::storage_location_core::validate_local_path;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Index {
    version: u32,
    pub(super) last_active_path: Option<String>,
    pub(super) items: Vec<Item>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Item {
    pub(super) path: String,
    kind: Kind,
    added_at: i64,
    pub(super) image: ImageFile,
    pub(super) fingerprint: Option<String>,
    pub(super) source_missing: bool,
    #[serde(default)]
    pub(super) edit_hash: Option<String>,
    #[serde(default)]
    pub(super) source_stamp: Option<String>,
    #[serde(default)]
    pub(super) thumbnail_ready: bool,
    // These two fields are computed for IPC only. Never trust persisted asset paths.
    #[serde(skip_deserializing, skip_serializing_if = "Option::is_none")]
    thumbnail_path: Option<PathBuf>,
    #[serde(skip_deserializing, skip_serializing_if = "Option::is_none")]
    preview_path: Option<PathBuf>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
enum Kind {
    Local,
    Imported,
}

fn kind(root: &Path, path: &str) -> Kind {
    if to_stored_path(root, path).starts_with("@data/history/imported/") {
        Kind::Imported
    } else {
        Kind::Local
    }
}

pub(super) fn source(path: &str) -> &str {
    crate::edit_store::split_copy(path).0
}

pub(super) fn thumbs(root: &Path, path: &str) -> [PathBuf; 2] {
    let key = blake3::hash(normalized(root, path).as_bytes());
    ["small", "medium"].map(|size| root.join(format!("history/thumbs/{key}_{size}.jpg")))
}

impl Item {
    pub(super) fn new(root: &Path, image: ImageFile) -> Self {
        Self {
            path: image.path.clone(),
            kind: kind(root, &image.path),
            added_at: chrono::Utc::now().timestamp(),
            image,
            fingerprint: None,
            source_missing: false,
            edit_hash: None,
            source_stamp: None,
            thumbnail_ready: false,
            thumbnail_path: None,
            preview_path: None,
        }
    }

    pub(super) fn imported(&self) -> bool {
        self.kind == Kind::Imported
    }

    pub(super) fn for_ui(mut self, root: &Path) -> Self {
        if self.thumbnail_ready {
            let [small, medium] = thumbs(root, &self.path);
            self.thumbnail_path = Some(small);
            self.preview_path = Some(medium);
        }
        self
    }

    fn set_path(&mut self, path: String) {
        self.image.path.clone_from(&path);
        self.path = path;
        self.thumbnail_path = None;
        self.preview_path = None;
    }
}

impl Index {
    pub(super) fn empty() -> Self {
        Self {
            version: 1,
            last_active_path: None,
            items: vec![],
        }
    }

    // No canonicalize, metadata probes, thumbnail checks or source access on this path.
    pub(super) fn read(root: &Path) -> Result<Self, String> {
        let path = root.join("history/history.json");
        validate_local_path(&path).map_err(|e| e.to_string())?;
        let bytes = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Self::empty()),
            Err(e) => return Err(e.to_string()),
        };
        match Self::decode(root, &bytes) {
            Ok(index) => Ok(index),
            Err(error) => {
                let _write = crate::storage_location::data_write_guard()?;
                let mut backup = path.with_extension("json.bak");
                if backup.try_exists().map_err(|e| e.to_string())? {
                    backup = path.with_extension(format!("json.{}.bak", uuid::Uuid::new_v4()));
                }
                fs::rename(&path, &backup).map_err(|e| e.to_string())?;
                log::warn!("Invalid history index, kept backup: {error}");
                Ok(Self::empty())
            }
        }
    }

    fn decode(root: &Path, bytes: &[u8]) -> Result<Self, String> {
        let mut index: Self = serde_json::from_slice(bytes).map_err(|e| e.to_string())?;
        if index.version != 1 {
            return Err("Unknown history version".into());
        }
        let mut seen = HashSet::new();
        for item in &mut index.items {
            let path = from_stored_path(root, &item.path)?;
            if !Path::new(source(&path)).is_absolute() {
                return Err("Invalid history path".into());
            }
            item.kind = kind(root, &path);
            item.set_path(path);
        }
        index
            .items
            .retain(|i| seen.insert(normalized(root, &i.path)));
        if let Some(active) = index.last_active_path.take() {
            let active = from_stored_path(root, &active)?;
            index.last_active_path = index.find(root, &active).map(|i| i.path.clone());
        }
        Ok(index)
    }

    pub(super) fn save(&self, root: &Path) -> Result<(), String> {
        let mut stored = self.clone();
        stored.last_active_path = self
            .last_active_path
            .as_ref()
            .map(|p| to_stored_path(root, p));
        for item in &mut stored.items {
            item.set_path(to_stored_path(root, &item.path));
        }
        let path = directory(root, None)?.join("history.json");
        let json = serde_json::to_vec(&stored).map_err(|e| e.to_string())?;
        write_file_atomic(&path, &json).map_err(|e| e.to_string())
    }

    pub(super) fn find(&self, root: &Path, path: &str) -> Option<&Item> {
        let key = normalized(root, path);
        self.items.iter().find(|i| normalized(root, &i.path) == key)
    }

    pub(super) fn insert(&mut self, root: &Path, item: Item) -> bool {
        if self.find(root, &item.path).is_some() {
            return false;
        }
        self.items.push(item);
        true
    }

    pub(super) fn remove(&mut self, root: &Path, keys: &HashSet<String>) {
        self.items.retain(|item| {
            if !keys.contains(&normalized(root, &item.path)) {
                return true;
            }
            for file in thumbs(root, &item.path) {
                if validate_local_path(&file).is_ok()
                    && let Err(e) = fs::remove_file(file)
                    && e.kind() != io::ErrorKind::NotFound
                {
                    log::warn!("Failed to remove history thumbnail: {e}");
                }
            }
            false
        });
        if self
            .last_active_path
            .as_ref()
            .is_some_and(|p| keys.contains(&normalized(root, p)))
        {
            self.last_active_path = None;
        }
    }

    // Never guess between two different missing originals with identical bytes.
    pub(super) fn missing_match(&self, fingerprint: &str) -> Option<&str> {
        let mut matches = self
            .items
            .iter()
            .filter(|i| i.source_missing && i.fingerprint.as_deref() == Some(fingerprint))
            .map(|i| source(&i.path));
        let first = matches.next()?;
        matches.all(|p| p == first).then_some(first)
    }

    pub(super) fn check_destination(
        &self,
        root: &Path,
        old: &str,
        new: &str,
    ) -> Result<(), String> {
        let old_key = normalized(root, old);
        let new_key = normalized(root, new);
        if old_key != new_key
            && self
                .items
                .iter()
                .any(|i| normalized(root, source(&i.path)) == new_key)
        {
            return Err("Destination already has a history entry".into());
        }
        Ok(())
    }

    pub(super) fn rename(
        &mut self,
        root: &Path,
        old: &str,
        new: &str,
        rekey: bool,
    ) -> Result<(), String> {
        self.check_destination(root, old, new)?;
        let old_key = normalized(root, old);
        let new_key = normalized(root, new);
        if rekey {
            crate::edit_store::rekey(Path::new(old), Path::new(new))?;
        }
        for item in &mut self.items {
            let base = source(&item.path);
            if normalized(root, base) != old_key {
                continue;
            }
            let path = format!("{new}{}", &item.path[base.len()..]);
            if item.thumbnail_ready && old_key != new_key {
                for (from, to) in thumbs(root, &item.path)
                    .into_iter()
                    .zip(thumbs(root, &path))
                {
                    if validate_local_path(&from).is_err()
                        || validate_local_path(&to).is_err()
                        || fs::rename(from, to).is_err()
                    {
                        item.thumbnail_ready = false;
                    }
                }
            }
            if self.last_active_path.as_ref() == Some(&item.path) {
                self.last_active_path = Some(path.clone());
            }
            item.kind = kind(root, &path);
            item.set_path(path);
            item.source_missing = false;
        }
        Ok(())
    }
}

pub(super) fn fingerprint(path: &Path) -> io::Result<String> {
    const MIB: u64 = 1024 * 1024;
    let mut file = fs::File::open(path)?;
    let size = file.metadata()?.len();
    let mut hash = blake3::Hasher::new();
    io::copy(&mut file.by_ref().take(MIB), &mut hash)?;
    if size > MIB {
        file.seek(SeekFrom::Start((size - MIB).max(MIB)))?;
        io::copy(&mut file.take(MIB), &mut hash)?;
    }
    Ok(format!("{size}:{}", hash.finalize()))
}
