//! Desktop sidecars. Path/key conversion must also work with the source drive offline.
use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::OnceLock,
};

use unicode_normalization::UnicodeNormalization;

static ROOT: OnceLock<PathBuf> = OnceLock::new();

pub(crate) fn init(root: PathBuf) {
    let _ = ROOT.set(root);
}

pub(crate) fn root() -> Option<&'static Path> {
    ROOT.get().map(PathBuf::as_path)
}

/// Transitional gallery commands must not bypass the desktop data location.
pub(crate) fn require_legacy_mode() -> Result<(), String> {
    if root().is_some() {
        return Err("This operation is unavailable in history mode".into());
    }
    Ok(())
}

fn valid_id(id: &str) -> bool {
    id.len() == 6 && id.bytes().all(|b| b.is_ascii_hexdigit())
}

pub(crate) fn split_copy(path: &str) -> (&str, Option<&str>) {
    let Some((base, id)) = path.rsplit_once("?vc=") else {
        return (path, None);
    };
    // A literal marker is legal in Unix photo names. A virtual suffix never ends
    // in a supported image extension. Keep malformed IDs distinct from the main edit.
    #[cfg(all(unix, not(target_os = "android")))]
    if !windows_path(path) && crate::formats::is_supported_image_file(path) {
        return (path, None);
    }
    (base, Some(id))
}

fn windows_path(path: &str) -> bool {
    path.starts_with(r"\\")
        || path.starts_with("//")
        || matches!(
            path.as_bytes(),
            [b'a'..=b'z' | b'A'..=b'Z', b':', b'/' | b'\\', ..]
        )
}

// Keep the spelling of the relative part for round trips, including decomposed names.
// Do not treat a literal backslash in a Unix filename as a path separator.
fn lexical(path: &str) -> String {
    let mut path = if cfg!(windows) || windows_path(path) {
        path.replace('\\', "/")
    } else {
        path.to_owned()
    };
    if let Some(rest) = path.strip_prefix("//?/") {
        path = if rest
            .get(..4)
            .is_some_and(|s| s.eq_ignore_ascii_case("unc/"))
        {
            format!("//{}", &rest[4..])
        } else {
            rest.to_owned()
        };
    }
    let (prefix, anchor) = if path.starts_with("//") {
        ("//", 2) // UNC server and share
    } else if path.starts_with('/') {
        ("/", 0)
    } else {
        (
            "",
            usize::from(windows_path(&path) || path.starts_with("@data/")),
        )
    };
    let mut parts = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => (),
            ".." if parts.len() > anchor && parts.last() != Some(&"..") => {
                parts.pop();
            }
            _ => parts.push(part),
        }
    }
    format!("{prefix}{}", parts.join("/"))
}

fn fold(path: &str, insensitive: bool) -> String {
    if insensitive {
        path.to_lowercase().nfc().collect()
    } else {
        path.nfc().collect()
    }
}

fn insensitive(path: &str) -> bool {
    cfg!(any(windows, target_os = "macos")) || windows_path(path)
}

pub(crate) fn to_stored_path(root: &Path, path: &str) -> String {
    let (source, copy) = split_copy(path);
    let root = lexical(&root.to_string_lossy());
    let source = lexical(source);
    let mut parts = source.split('/');
    let insensitive = insensitive(&root);
    // Compare components, not byte offsets: case conversion and NFC can change length.
    for component in root.trim_end_matches('/').split('/') {
        let Some(part) = parts.next() else {
            return path.to_owned();
        };
        if part != component && fold(part, insensitive) != fold(component, insensitive) {
            return path.to_owned();
        }
    }
    let mut stored = String::from("@data");
    for part in parts {
        stored.push('/');
        stored.push_str(part);
    }
    if let Some(id) = copy {
        stored.push_str("?vc=");
        stored.push_str(id);
    }
    stored
}

pub(crate) fn from_stored_path(root: &Path, path: &str) -> Result<String, String> {
    let (source, copy) = split_copy(path);
    if path.contains('\0')
        || (copy.is_some() && split_copy(source).1.is_some())
        || copy.is_some_and(|id| !valid_id(id))
    {
        return Err("Invalid history path or virtual copy ID".into());
    }
    let Some(relative) = source.strip_prefix("@data/") else {
        if !Path::new(source).is_absolute() && !windows_path(source) {
            return Err("Expected an absolute path or @data/ path".into());
        }
        return Ok(path.to_owned());
    };
    let mut absolute = root.to_path_buf();
    for part in relative.split('/') {
        // Reject Windows drive prefixes, alternate streams and separators on every host.
        if matches!(part.trim_end_matches(' '), "" | "." | "..") || part.contains(['\\', ':']) {
            return Err("Invalid @data/ path component".into());
        }
        absolute.push(part);
    }
    if let Some(id) = copy {
        absolute.as_mut_os_string().push("?vc=");
        absolute.as_mut_os_string().push(id);
    }
    absolute
        .into_os_string()
        .into_string()
        .map_err(|_| "Invalid data root".into())
}

/// History and thumbnails distinguish copies; all of them share one source directory.
pub(crate) fn normalized(root: &Path, path: &str) -> String {
    let stored = to_stored_path(root, path);
    let (base, copy) = split_copy(&stored);
    let ignore_case =
        insensitive(base) || (base.starts_with("@data/") && insensitive(&root.to_string_lossy()));
    let mut key = fold(&lexical(base), ignore_case);
    if let Some(id) = copy {
        key.push_str("?vc=");
        key.push_str(&id.to_ascii_lowercase());
    }
    key
}

pub(crate) fn source_key(root: &Path, path: &str) -> String {
    blake3::hash(normalized(root, split_copy(path).0).as_bytes()).to_string()
}

fn directory(root: &Path, source: &Path) -> PathBuf {
    root.join("edits")
        .join(source_key(root, &source.to_string_lossy()))
}

fn sidecar_at(root: &Path, source: &Path, copy_id: Option<&str>) -> PathBuf {
    let dir = directory(root, source);
    match copy_id {
        None => dir.join("main.rrdata"),
        Some(id) if valid_id(id) => dir.join(format!("{}.rrdata", id.to_ascii_lowercase())),
        // None would enable adjacent writes. NUL makes every native file operation fail,
        // without aliasing main, another copy, or accepting any user-supplied component.
        Some(_) => dir.join("\0invalid-copy"),
    }
}

pub(crate) fn sidecar_path(source: &Path, copy_id: Option<&str>) -> Option<PathBuf> {
    root().map(|root| sidecar_at(root, source, copy_id))
}

fn copies_at(root: &Path, source: &Path) -> Vec<String> {
    let Ok(entries) = fs::read_dir(directory(root, source)) else {
        return vec![];
    };
    let mut ids: Vec<_> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name();
            let id = name.to_str()?.strip_suffix(".rrdata")?;
            (valid_id(id) && entry.file_type().ok()?.is_file()).then(|| id.to_ascii_lowercase())
        })
        .collect();
    ids.sort_unstable();
    ids.dedup();
    ids
}

pub(crate) fn list_copies(source: &Path) -> Vec<String> {
    root().map_or_else(Vec::new, |root| copies_at(root, source))
}

// A default reset can unlink even the last .rrdata. Keep this in the same directory
// so publication, rekey and data-root migration carry the decision with the records.
const IMPORTED: &str = ".adjacent-imported";

fn directory_exists(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => Ok(true),
        Ok(_) => Err(io::Error::other(format!(
            "Not an edit directory: {}",
            path.display()
        ))),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

fn adjacent_name(name: &str, expected: &str, ignore_case: bool) -> Option<String> {
    let (base, extension) = name.rsplit_once('.')?;
    if !extension.eq_ignore_ascii_case("rrdata") {
        return None;
    }
    if fold(base, ignore_case) == expected {
        return Some("main.rrdata".into());
    }
    let (source, id) = base.rsplit_once('.')?;
    (valid_id(id) && fold(source, ignore_case) == expected)
        .then(|| format!("{}.rrdata", id.to_ascii_lowercase()))
}

fn import_at(root: &Path, source: &Path) -> io::Result<()> {
    let source = source
        .to_str()
        .ok_or_else(|| io::Error::other("Invalid source name"))?;
    let source = Path::new(split_copy(source).0);
    let name = source
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(|| io::Error::other("Missing source name"))?;
    let parent = source
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| io::Error::other("Missing source directory"))?;
    let edits = root.join("edits");
    let target = directory(root, source);
    let target_exists = directory_exists(&edits)? && directory_exists(&target)?;
    let mut occupied = false;
    if target_exists {
        if target.join(IMPORTED).try_exists()? {
            return Ok(());
        }
        for entry in fs::read_dir(&target)? {
            let entry = entry?;
            occupied = true;
            if let Some(stem) = entry
                .file_name()
                .to_str()
                .and_then(|s| s.strip_suffix(".rrdata"))
                && (stem == "main" || valid_id(stem))
                && entry.file_type()?.is_file()
            {
                // Pre-marker central records are authoritative, including copy-only sets.
                fs::File::create_new(target.join(IMPORTED))?;
                return Ok(());
            }
        }
    }

    let ignore_case = insensitive(&source.to_string_lossy());
    let expected = fold(name, ignore_case);
    let mut records = Vec::new();
    for entry in fs::read_dir(parent)? {
        let entry = entry?;
        if let Some(name) = entry.file_name().to_str()
            && let Some(dest) = adjacent_name(name, &expected, ignore_case)
            && entry.file_type()?.is_file()
        {
            records.push((entry.path(), dest));
        }
    }
    if records.is_empty() {
        return Ok(());
    }
    if occupied {
        return Err(io::Error::other(
            "Cannot publish edits into a non-empty directory",
        ));
    }
    fs::create_dir_all(&edits)?;
    publish(&target, target_exists, records)
}

fn publish(target: &Path, empty_dir: bool, records: Vec<(PathBuf, String)>) -> io::Result<()> {
    let staging = tempfile::Builder::new()
        .prefix(".import-")
        .tempdir_in(target.parent().unwrap())?;
    for (path, name) in records {
        // Copy bytes, not read-only attributes. Duplicate canonical IDs fail closed.
        let mut src = fs::File::open(path)?;
        let mut dest = fs::File::create_new(staging.path().join(name))?;
        let len = src.metadata()?.len();
        if io::copy(&mut src, &mut dest)? != len {
            return Err(io::Error::other("Sidecar changed during import"));
        }
        dest.sync_all()?;
    }
    fs::File::create_new(staging.path().join(IMPORTED))?;
    // remove_dir fails if a writer populated this directory during the scan. A
    // directory rename cannot replace a non-empty destination on Unix or Windows.
    if empty_dir {
        fs::remove_dir(target)?;
    }
    fs::rename(staging.path(), target)?;
    let _ = staging.keep();
    Ok(())
}

pub(crate) fn import_adjacent(source: &Path) -> Result<(), String> {
    let Some(root) = root() else { return Ok(()) };
    #[cfg(not(target_os = "android"))]
    let _write = crate::storage_location::data_write_guard()?;
    // The gallery scan and direct open can discover the same legacy set concurrently.
    let _guard = crate::exif_processing::lock_sidecar(&sidecar_at(root, source, None));
    import_at(root, source)
        .map_err(|e| format!("Failed to import edits for {}: {e}", source.display()))
}

fn rekey_at(root: &Path, old: &Path, new: &Path) -> io::Result<()> {
    let old = directory(root, old);
    let new = directory(root, new);
    if old == new || !directory_exists(&root.join("edits"))? || !directory_exists(&old)? {
        return Ok(());
    }
    if directory_exists(&new)? {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "Destination edits already exist",
        ));
    }
    fs::rename(old, new)
}

pub(crate) fn rekey(old: &Path, new: &Path) -> Result<(), String> {
    let Some(root) = root() else { return Ok(()) };
    #[cfg(not(target_os = "android"))]
    let _write = crate::storage_location::data_write_guard()?;
    rekey_at(root, old, new).map_err(|e| format!("Failed to move edits: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offline_keys_normalize_windows_prefixes_case_and_unicode() {
        let root = Path::new(r"D:\RapidRAW Data");
        let raw = "\\\\?\\C:\\PHOTOS\\.\\old\\..\\カ\u{3099}.NEF";
        let canonical = "c:/photos/ガ.nef";
        assert_eq!(normalized(root, raw), canonical);
        assert_eq!(
            source_key(root, raw),
            blake3::hash(canonical.as_bytes()).to_string()
        );
        assert_eq!(
            normalized(root, r"\\?\UNC\Host\Share\A.jpg"),
            normalized(root, "//host/share/a.JPG")
        );
        assert_ne!(source_key(root, raw), source_key(root, "c:/other/ガ.nef"));
        assert_eq!(
            normalized(root, "/山/カ\u{3099}.jpg"),
            normalized(root, "/山/ガ.jpg")
        );
        #[cfg(target_os = "macos")]
        assert_eq!(normalized(root, "/A.JPG"), normalized(root, "/a.jpg"));
        #[cfg(target_os = "linux")]
        assert_ne!(normalized(root, "/A.JPG"), normalized(root, "/a.jpg"));
    }

    #[test]
    fn copy_history_keys_are_distinct_but_source_hashes_are_shared() {
        let root = Path::new(r"D:\Data");
        let main = "d:/DATA/history/imported/A.JPG";
        let one = format!("{main}?vc=AB0123");
        let two = "@data/history/imported/A.JPG?vc=abcdef";
        assert_eq!(
            normalized(root, &one),
            "@data/history/imported/a.jpg?vc=ab0123"
        );
        assert_ne!(normalized(root, &one), normalized(root, two));
        assert_ne!(normalized(root, main), normalized(root, two));
        assert_eq!(source_key(root, main), source_key(root, &one));
        assert_eq!(source_key(root, main), source_key(root, two));
    }

    #[test]
    fn component_boundaries_and_external_spelling_are_preserved() {
        let root = Path::new("D:/ガ/Data/");
        assert_eq!(
            to_stored_path(root, "\\\\?\\d:\\カ\u{3099}\\DATA\\A.JPG?vc=ABCDEF"),
            "@data/A.JPG?vc=ABCDEF"
        );
        for path in [
            r"D:\ガ\Data2\A.jpg",
            r"D:\ガ\Data\..\A.jpg",
            r"\\?\C:\a.jpg?vc=ABCDEF",
        ] {
            assert_eq!(to_stored_path(root, path), path);
            assert_eq!(from_stored_path(root, path).unwrap(), path);
        }
    }

    #[test]
    fn reject_invalid_stored_paths() {
        for path in [
            "@data",
            "@data/",
            "@data/../file",
            "@data/.. /file",
            "@data/a/./b",
            "@data/a//b",
            "@data//etc/file",
            "@data/C:/file",
            r"@data/a\..\file",
            "@data/a:b",
            "@data/a\0b",
            "@data/a?vc=",
            "@data/a?vc=../b",
            "@data/a?vc=000001?vc=000002",
            "relative.jpg",
        ] {
            assert!(
                from_stored_path(Path::new("/data"), path).is_err(),
                "{path:?}"
            );
        }
    }

    // Explicit roots only: never set the process-wide OnceLock, even temporarily.
    fn fixture() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("[旧] Data");
        let source = tmp.path().join("photos/a.1.NEF");
        fs::create_dir(source.parent().unwrap()).unwrap();
        fs::write(&source, b"original").unwrap();
        (tmp, root, source)
    }

    #[test]
    fn data_move_preserves_spelling_history_and_edit_keys() {
        let (tmp, old, _) = fixture();
        let new = tmp.path().join("[新] Data");
        let relative = "history/imported/カ\u{3099} [1].JPG";
        let source = old
            .join("history")
            .join("imported")
            .join("カ\u{3099} [1].JPG");
        let virtual_path = format!("{}?vc=ABCDEF", source.display());
        let stored = to_stored_path(&old, &virtual_path);
        assert_eq!(stored, format!("@data/{relative}?vc=ABCDEF"));
        assert_eq!(from_stored_path(&old, &stored).unwrap(), virtual_path);
        let copy = sidecar_at(&old, &source, Some("abcdef"));
        fs::create_dir_all(copy.parent().unwrap()).unwrap();
        fs::write(copy, b"edit").unwrap();
        fs::rename(&old, &new).unwrap();
        let moved = from_stored_path(&new, &stored).unwrap();
        assert_eq!(normalized(&old, &virtual_path), normalized(&new, &moved));
        assert_eq!(source_key(&old, &virtual_path), source_key(&new, &moved));
        assert_eq!(
            fs::read(sidecar_at(&new, Path::new(&moved), Some("ABCDEF"))).unwrap(),
            b"edit"
        );
    }

    #[test]
    fn pure_lookup_and_no_matching_sidecars_leave_no_directories() {
        let (_tmp, root, source) = fixture();
        for suffix in [
            ".xmp",
            ".rrdata.bak",
            ".gggggg.rrdata",
            ".abc.rrdata",
            ".extra.abcdef.rrdata",
        ] {
            fs::write(source.with_file_name(format!("a.1.NEF{suffix}")), b"other").unwrap();
        }
        let main = sidecar_at(&root, &source, None);
        assert_eq!(main.file_name().unwrap(), "main.rrdata");
        assert!(main.starts_with(root.join("edits")));
        assert!(copies_at(&root, &source).is_empty());
        import_at(&root, &source).unwrap();
        rekey_at(&root, &source, Path::new("missing.jpg")).unwrap();
        assert!(!root.exists());
    }

    #[test]
    fn malformed_ids_cannot_target_primary_or_escape() {
        let (_tmp, root, source) = fixture();
        let main = sidecar_at(&root, &source, None);
        fs::create_dir_all(main.parent().unwrap()).unwrap();
        for id in [
            "", "main", "../abc", r"C:\abc", "/abcde", "a/1234", "abcdeg", "abcdef0", "中文",
        ] {
            let path = sidecar_at(&root, &source, Some(id));
            assert_eq!(path.parent(), main.parent());
            assert_ne!(path, main);
            assert!(fs::write(path, b"bad").is_err());
        }
        assert!(
            fs::read_dir(main.parent().unwrap())
                .unwrap()
                .next()
                .is_none()
        );
    }

    #[test]
    fn import_is_read_only_and_lists_only_real_copy_ids() {
        let (_tmp, root, source) = fixture();
        let parent = source.parent().unwrap();
        let records = [
            ("a.1.NEF.rrdata", "primary"),
            ("a.1.NEF.FF0a0C.rrdata", "first"),
            ("a.1.NEF.010203.rrdata", "second"),
        ];
        for (name, data) in records {
            fs::write(parent.join(name), data).unwrap();
        }
        let modified = |name: &str| fs::metadata(parent.join(name)).unwrap().modified().unwrap();
        let before = records.map(|(name, _)| modified(name));
        import_at(&root, &source).unwrap();
        let dir = directory(&root, &source);
        fs::create_dir(dir.join("012abc.rrdata")).unwrap();
        fs::write(dir.join("xxabcd.rrdata"), b"noise").unwrap();
        assert_eq!(copies_at(&root, &source), ["010203", "ff0a0c"]);
        assert_eq!(
            fs::read_to_string(dir.join("main.rrdata")).unwrap(),
            "primary"
        );
        assert_eq!(
            fs::read_to_string(dir.join("ff0a0c.rrdata")).unwrap(),
            "first"
        );
        fs::write(dir.join("010203.rrdata"), b"new").unwrap();
        import_at(&root, &source).unwrap();
        assert_eq!(fs::read(dir.join("010203.rrdata")).unwrap(), b"new");
        assert_eq!(fs::read(&source).unwrap(), b"original");
        assert_eq!(fs::read_dir(parent).unwrap().count(), 4);
        assert_eq!(before, records.map(|(name, _)| modified(name)));
        for (name, data) in records {
            assert_eq!(fs::read_to_string(parent.join(name)).unwrap(), data);
        }
    }

    #[test]
    fn old_empty_directory_imports_once_and_reset_survives_rekey() {
        let (_tmp, root, source) = fixture();
        let dir = directory(&root, &source);
        fs::create_dir_all(&dir).unwrap();
        fs::write(source.with_file_name("a.1.NEF.rrdata"), b"old").unwrap();
        import_at(&root, &source).unwrap();
        fs::remove_file(dir.join("main.rrdata")).unwrap();
        import_at(&root, &source).unwrap();
        assert!(!dir.join("main.rrdata").exists());
        let renamed = source.with_file_name("renamed.NEF");
        fs::write(source.with_file_name("renamed.NEF.rrdata"), b"stale").unwrap();
        rekey_at(&root, &source, &renamed).unwrap();
        import_at(&root, &renamed).unwrap();
        assert!(!sidecar_at(&root, &renamed, None).exists());
        assert!(!dir.exists());
    }

    #[test]
    fn pre_marker_copy_only_store_wins_over_adjacent_main() {
        let (_tmp, root, source) = fixture();
        let copy = sidecar_at(&root, &source, Some("012abc"));
        fs::create_dir_all(copy.parent().unwrap()).unwrap();
        fs::write(&copy, b"central").unwrap();
        fs::write(source.with_file_name("a.1.NEF.rrdata"), b"old").unwrap();
        import_at(&root, &source).unwrap();
        assert_eq!(fs::read(&copy).unwrap(), b"central");
        fs::remove_file(copy).unwrap();
        import_at(&root, &source).unwrap();
        assert!(!sidecar_at(&root, &source, None).exists());
    }

    #[test]
    fn unrelated_files_do_not_suppress_a_later_import() {
        let (_tmp, root, source) = fixture();
        let dir = directory(&root, &source);
        fs::create_dir_all(&dir).unwrap();
        let pending = dir.join(".rr-pending.tmp");
        fs::write(&pending, b"pending").unwrap();
        fs::write(source.with_file_name("a.1.NEF.rrdata"), b"legacy").unwrap();
        assert!(import_at(&root, &source).is_err());
        assert!(!dir.join(IMPORTED).exists());
        assert_eq!(fs::read(&pending).unwrap(), b"pending");
        fs::remove_file(pending).unwrap();
        import_at(&root, &source).unwrap();
        assert_eq!(fs::read(dir.join("main.rrdata")).unwrap(), b"legacy");
    }

    #[test]
    fn partial_copy_is_never_visible_and_retry_is_complete() {
        let (_tmp, root, source) = fixture();
        let target = directory(&root, &source);
        let edits = target.parent().unwrap();
        fs::create_dir_all(edits).unwrap();
        let main = source.with_file_name("a.1.NEF.rrdata");
        let missing = source.with_file_name("a.1.NEF.abcdef.rrdata");
        fs::write(&main, b"main").unwrap();
        let records = vec![
            (main, "main.rrdata".into()),
            (missing.clone(), "abcdef.rrdata".into()),
        ];
        assert_eq!(
            publish(&target, false, records).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
        assert!(fs::read_dir(edits).unwrap().next().is_none());
        fs::write(missing, b"copy").unwrap();
        import_at(&root, &source).unwrap();
        assert_eq!(fs::read(target.join("main.rrdata")).unwrap(), b"main");
        assert_eq!(fs::read(target.join("abcdef.rrdata")).unwrap(), b"copy");
    }

    #[test]
    fn rekey_moves_whole_set_and_refuses_conflicts() {
        let (_tmp, root, source) = fixture();
        fs::write(source.with_file_name("a.1.NEF.abcdef.rrdata"), b"copy only").unwrap();
        import_at(&root, &source).unwrap();
        let new = source.with_file_name("new.NEF");
        rekey_at(&root, &source, &source).unwrap();
        rekey_at(&root, &source, &new).unwrap();
        assert_eq!(copies_at(&root, &new), ["abcdef"]);
        assert!(!directory(&root, &source).exists());
        let main = sidecar_at(&root, &source, None);
        fs::create_dir_all(main.parent().unwrap()).unwrap();
        fs::write(&main, b"existing").unwrap();
        assert_eq!(
            rekey_at(&root, &new, &source).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(fs::read(main).unwrap(), b"existing");
        assert_eq!(
            fs::read(sidecar_at(&root, &new, Some("abcdef"))).unwrap(),
            b"copy only"
        );
    }

    #[cfg(unix)]
    #[test]
    fn does_not_follow_adjacent_links_or_publish_into_linked_edits() {
        use std::os::unix::fs::symlink;
        let (_tmp, root, source) = fixture();
        symlink(&source, source.with_file_name("a.1.NEF.rrdata")).unwrap();
        import_at(&root, &source).unwrap();
        assert!(!root.exists());
        fs::create_dir(&root).unwrap();
        symlink(source.parent().unwrap(), root.join("edits")).unwrap();
        fs::write(source.with_file_name("a.1.NEF.abc123.rrdata"), b"copy").unwrap();
        assert!(import_at(&root, &source).is_err());
        assert_eq!(fs::read_dir(source.parent().unwrap()).unwrap().count(), 3);
    }
}
