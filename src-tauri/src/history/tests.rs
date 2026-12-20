use super::*;
use crate::storage_location_core::{DefaultDirectories, Mode, StorageLocationCore, local_path};
use std::sync::atomic::AtomicBool;

fn item(root: &Path, path: &str) -> Item {
    Item::new(root, files::ImageFile::placeholder(path.to_owned(), 1))
}

#[test]
fn intake_keeps_order_ignores_folders_and_rejects_unsupported_paths() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("目录.jpg");
    fs::create_dir(&dir).unwrap();
    let path = |name: &str| tmp.path().join(name).to_string_lossy().into_owned();
    let jpg = path("图 1.JPG");
    let raw = path("2.NEF");
    let text = path("3.txt");
    for p in [&jpg, &raw, &text] {
        fs::write(p, b"path filtering only").unwrap();
    }
    let folder = dir.to_string_lossy().into_owned();
    let (files, counts) = intake_files(vec![
        jpg.clone(),
        folder.clone(),
        raw.clone(),
        text,
        path("absent.jpg"),
        jpg.clone(),
    ]);
    assert_eq!(files, [jpg.clone(), raw, jpg]);
    assert_eq!((counts.folders, counts.unsupported), (1, 2));
    let (files, counts) = intake_files(vec![folder]);
    assert!(files.is_empty() && counts.last_path.is_none());
    assert_eq!((counts.folders, counts.unsupported), (1, 0));
}

#[test]
fn virtual_source_uses_the_last_separator() {
    let base = "/photos/?vc=folder/name?vc=literal.jpg";
    let path = format!("{base}?vc=abcdef");
    assert_eq!(source(&path), base);
    assert_eq!(parse_virtual_path(&path).0, Path::new(base));
    assert_eq!(source("/photos/plain.jpg"), "/photos/plain.jpg");
}

#[cfg(unix)]
#[test]
fn literal_markers_survive_index_reload() {
    let root = Path::new("/data");
    let base = "/data/photos/?vc=folder/name?vc=literal.jpg";
    let copy = format!("{base}?vc=abcdef");
    assert_eq!(source(base), base);
    assert_eq!(parse_virtual_path(base).0, Path::new(base));
    assert_eq!(
        edit_store::source_key(root, base),
        edit_store::source_key(root, &copy)
    );
    assert_ne!(thumbs(root, base), thumbs(root, &copy));
    for path in [base, copy.as_str()] {
        let stored = edit_store::to_stored_path(root, path);
        assert_eq!(edit_store::from_stored_path(root, &stored).unwrap(), path);
    }
}

#[test]
fn deduplicate_and_match_only_unambiguous_missing_sources() {
    let root = Path::new("/data");
    let mut index = Index::empty();
    let mut main = item(root, "C:/Photo/が.jpg");
    main.source_missing = true;
    main.fingerprint = Some("10:abc".into());
    assert!(index.insert(root, main));
    assert!(!index.insert(root, item(root, "c:/photo/か\u{3099}.JPG")));
    assert!(index.insert(root, item(root, "C:/Photo/が.jpg?vc=123abc")));
    assert_eq!(index.missing_match("10:abc"), Some("C:/Photo/が.jpg"));
    assert!(index.missing_match("10:xyz").is_none());
    let mut other = item(root, "C:/Photo/other.jpg");
    other.fingerprint = Some("10:abc".into());
    other.source_missing = true;
    index.insert(root, other);
    assert!(index.missing_match("10:abc").is_none());
}

#[test]
fn fingerprint_includes_length_and_both_ends() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("copy");
    let mut data = vec![3; 3 * 1024 * 1024];
    fs::write(&path, &data).unwrap();
    let fp = fingerprint(&path).unwrap();
    assert!(fp.starts_with("3145728:"));
    data[1500000] = 5;
    fs::write(&path, &data).unwrap();
    assert_eq!(fp, fingerprint(&path).unwrap());
    *data.last_mut().unwrap() = 7;
    fs::write(&path, &data).unwrap();
    assert_ne!(fp, fingerprint(&path).unwrap());
}

#[test]
fn history_storage_roundtrip() {
    // The edit store and the migration service both use process-wide OnceLocks.
    const CHILD: &str = "RAPIDRAW_TEST_HISTORY";
    if std::env::var_os(CHILD).is_none() {
        assert!(
            std::process::Command::new(std::env::current_exe().unwrap())
                .env(CHILD, "1")
                .args([
                    "--exact",
                    std::thread::current().name().unwrap(),
                    "--nocapture"
                ])
                .status()
                .unwrap()
                .success()
        );
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let base = local_path(&tmp.path().canonicalize().unwrap());
    let root = base.join("config/id");
    edit_store::init(root.clone());
    let imported = imports::test_import(&root);
    let copy = format!("{imported}?vc=abc123");
    let fp = fingerprint(Path::new(&imported)).unwrap();
    let dir = directory(&root, Some("thumbs")).unwrap();
    let index_path = root.join("history/history.json");
    fs::write(&index_path, b"broken").unwrap();
    assert!(Index::read(&root).unwrap().items.is_empty());
    assert_eq!(
        fs::read(index_path.with_extension("json.bak")).unwrap(),
        b"broken"
    );
    let offline = base
        .join(if cfg!(unix) {
            "unmounted/?vc=folder/name?vc=literal.jpg?vc=012abc"
        } else {
            "unmounted/image.jpg"
        })
        .to_string_lossy()
        .into_owned();
    for p in [&imported, &copy] {
        let (_, sidecar) = parse_virtual_path(p);
        files::write_file_atomic(&sidecar, b"{\"rating\":3}").unwrap();
        for file in thumbs(&root, p) {
            fs::write(file, p.as_bytes()).unwrap();
        }
        let mut entry = item(&root, p);
        entry.fingerprint = Some(fp.clone());
        entry.thumbnail_ready = true;
        entry.edit_hash = validation::edit_hash(p).unwrap();
        change(|idx| {
            idx.insert(&root, entry);
            Ok(())
        })
        .unwrap();
    }
    change(|idx| {
        idx.last_active_path = Some(copy.clone());
        idx.insert(&root, item(&root, &offline));
        Ok(())
    })
    .unwrap();
    assert!(!index_path.exists());
    flush().unwrap();
    let old = read(|idx| idx.items[0].clone()).unwrap();
    assert_eq!(validation::apply_check(&old, &old).unwrap(), Some(false));
    assert!(access(|s| Ok(s.pending.is_none())).unwrap());
    let mut edited = old.clone();
    edited.image.rating = 4;
    assert_eq!(validation::apply_check(&old, &edited).unwrap(), Some(true));
    assert!(access(|s| Ok(s.pending.is_some())).unwrap());
    flush().unwrap();
    assert_eq!(validation::apply_check(&old, &old).unwrap(), None);
    assert!(access(|s| Ok(s.pending.is_none())).unwrap());
    assert_eq!(read(|idx| idx.items[0].image.rating).unwrap(), 4);
    // Metadata-only writes have no thumbnail event. A fresh history_load and a
    // cold reload must both see the updated copy without touching its original.
    let before = read(|idx| idx.items[1].clone()).unwrap();
    files::save_metadata_for_paths(std::slice::from_ref(&copy), &Default::default(), |m| {
        m.rating = 5;
        m.flag = Some(crate::image_processing::ImageFlag::Pick);
        m.tags = Some(vec!["color:red".into()]);
    })
    .unwrap();
    assert_eq!(validation::apply_check(&before, &before).unwrap(), None);
    let current = tauri::async_runtime::block_on(history_load()).unwrap();
    assert_eq!(current.items[0].image.rating, 4);
    let updated = &current.items[1].image;
    assert_eq!(updated.rating, 5);
    assert_eq!(updated.flag, Some(crate::image_processing::ImageFlag::Pick));
    assert_eq!(updated.tags, Some(vec!["color:red".into()]));
    flush().unwrap();
    assert_eq!(&Index::read(&root).unwrap().items[1].image, updated);
    files::save_metadata_for_paths(std::slice::from_ref(&copy), &Default::default(), |m| {
        m.flag = None;
        m.tags = None;
    })
    .unwrap();
    flush().unwrap();
    let cleared = Index::read(&root).unwrap();
    assert_eq!(cleared.items[1].image.rating, 5);
    assert_eq!(cleared.items[1].image.flag, None);
    assert_eq!(cleared.items[1].image.tags, None);
    let cache = root.join("caches");
    fs::create_dir_all(cache.join("thumbnails")).unwrap();
    fs::write(cache.join("thumbnails/disposable.jpg"), b"cache").unwrap();
    files::remove_cached_thumbnails(&cache).unwrap();
    assert!(!cache.join("thumbnails").exists());
    let json = fs::read_to_string(&index_path).unwrap();
    assert!(!json.contains("config"));
    assert_eq!(json.matches("@data/history/imported/").count(), 5);
    assert!(!json.contains("thumbnailPath"));
    assert_eq!(fs::read_dir(dir).unwrap().count(), 4);
    let destination = base.join("移动 [data]");
    fs::create_dir(&destination).unwrap();
    let core = StorageLocationCore::new(
        DefaultDirectories {
            data: root.clone(),
            disposable: vec![],
        },
        vec![base.join("install")],
        vec![],
    )
    .unwrap();
    let target = core
        .select_custom_target(&destination, std::slice::from_ref(&root))
        .unwrap();
    let cancel = AtomicBool::new(false);
    let plan = core
        .plan_copy(&root, Mode::Default, &target, &cancel)
        .unwrap();
    core.copy_to_target(&plan, u64::MAX, &cancel, |_| {})
        .unwrap();
    let moved = target.root();
    let mut restored = Index::read(moved).unwrap();
    assert_eq!(restored.items.len(), 3);
    assert_eq!(restored.items[2].path, offline);
    assert_eq!(
        restored.last_active_path.as_ref(),
        Some(&restored.items[1].path)
    );
    for (old, entry) in [&imported, &copy].into_iter().zip(&restored.items) {
        assert_eq!(entry.path, entry.image.path);
        assert!(Path::new(&entry.path).starts_with(moved));
        assert_eq!(fingerprint(Path::new(source(&entry.path))).unwrap(), fp);
        let before = parse_virtual_path(old).1;
        let after = moved.join(before.strip_prefix(&root).unwrap());
        assert_eq!(fs::read(after).unwrap(), fs::read(before).unwrap());
        for file in thumbs(moved, &entry.path) {
            assert_eq!(fs::read(file).unwrap(), old.as_bytes());
        }
        let mut touched = entry.clone();
        touched.source_stamp = Some("new timestamp".into());
        assert!(!validation::needs_render(entry, &touched));
        touched.edit_hash = None;
        assert!(validation::needs_render(entry, &touched));
    }
    let old = restored.items[0].path.clone();
    let renamed = base.join("renamed.png").to_string_lossy().into_owned();
    restored.rename(moved, &old, &renamed, false).unwrap();
    let vc = format!("{renamed}?vc=abc123");
    assert_eq!(restored.last_active_path.as_ref(), Some(&vc));
    assert!(thumbs(moved, &vc).iter().all(|p| p.is_file()));
    restored.remove(moved, &HashSet::from([normalized(moved, &vc)]));
    assert!(restored.last_active_path.is_none());
    assert!(thumbs(moved, &vc).iter().all(|p| !p.exists()));
    assert!(thumbs(moved, &renamed).iter().all(|p| p.is_file()));
    assert!(Path::new(&old).is_file());
    assert!(
        moved
            .join(parse_virtual_path(&copy).1.strip_prefix(&root).unwrap())
            .is_file()
    );
}
