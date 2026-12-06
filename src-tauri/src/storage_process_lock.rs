//! Process-shared admission for desktop data use, including headless exports.
//! The lock is a sibling of the identifier directory so default-root cleanup never unlinks it.
use std::fs::{File, OpenOptions};
use std::path::Path;
use std::sync::{Mutex, MutexGuard};

struct Lease {
    file: File,
    exclusive: bool,
}
static LEASE: Mutex<Option<Lease>> = Mutex::new(None);

fn lease() -> MutexGuard<'static, Option<Lease>> {
    LEASE.lock().unwrap_or_else(|error| error.into_inner())
}

/// Acquire before reading the pointer. All GUI/headless processes retain a shared lease.
pub fn initialize(path: &Path) -> Result<(), String> {
    let mut state = lease();
    if state.is_some() {
        return Err("Data-use lock was already initialized".into());
    }
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    let file = options
        .open(path)
        .map_err(|error| format!("Cannot open data-use lock: {error}"))?;
    file.try_lock_shared()
        .map_err(|error| format!("Data migration or cleanup is in progress: {error}"))?;
    *state = Some(Lease {
        file,
        exclusive: false,
    });
    Ok(())
}

pub struct ExclusiveLease;

/// Call after freezing local writers for migration. Cleanup also excludes other processes.
/// A busy headless process is never cancelled or waited out: report it to the user.
pub fn exclusive() -> Result<ExclusiveLease, String> {
    let mut state = lease();
    let active = state.as_mut().ok_or("Data-use lock is unavailable")?;
    if active.exclusive {
        return Err("Another data migration or cleanup is in progress".into());
    }
    active.file.unlock().map_err(|error| error.to_string())?;
    if let Err(error) = active.file.try_lock() {
        // Restore our shared lease before allowing the old process to resume writes.
        if let Err(restore) = active.file.lock_shared() {
            log::error!("Cannot restore data-use lock: {restore}");
            std::process::exit(2);
        }
        return Err(format!(
            "Wait for other RapidRAW processes or headless exports to finish: {error}"
        ));
    }
    active.exclusive = true;
    Ok(ExclusiveLease)
}

impl Drop for ExclusiveLease {
    fn drop(&mut self) {
        let mut state = lease();
        if let Some(active) = state.as_mut()
            && active.exclusive
        {
            // No competing migrator can enter until unlock; ordinary readers then use the
            // unchanged pointer, or the newly committed pointer after a successful restart.
            if let Err(error) = active
                .file
                .unlock()
                .and_then(|()| active.file.lock_shared())
            {
                log::error!("Cannot restore shared data-use lock: {error}");
                // Continuing without admission would permit data loss.
                std::process::exit(2);
            }
            active.exclusive = false;
        }
    }
}

/// Tauri launches the replacement after Exit cleanup. Old writers remain frozen, and the new
/// process must acquire admission before it reads the committed pointer.
pub fn release_for_restart() {
    if let Some(active) = lease().take() {
        let _ = active.file.unlock();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, Write};

    #[test]
    fn hold_shared_for_parent() {
        let Some(path) = std::env::var_os("RAPIDRAW_TEST_PROCESS_LOCK") else {
            return;
        };
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(path)
            .unwrap();
        file.lock_shared().unwrap();
        println!("DATA_LOCK_READY");
        std::io::stdout().flush().unwrap();
        let _ = std::io::stdin().lock().read_line(&mut String::new());
        file.unlock().unwrap();
    }

    #[test]
    fn independent_handle_reader_blocks_exclusive_until_released() {
        let temp = tempfile::tempdir().unwrap();
        let result = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "storage_process_lock::tests::exercise_global_lock",
                "--nocapture",
            ])
            .env("RAPIDRAW_TEST_PROCESS_LOCK_SUITE", temp.path())
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stdout)
        );
    }

    #[test]
    fn exercise_global_lock() {
        let Some(base) = std::env::var_os("RAPIDRAW_TEST_PROCESS_LOCK_SUITE") else {
            return;
        };
        let path = Path::new(&base).join("data-use.lock");
        initialize(&path).unwrap();
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "storage_process_lock::tests::hold_shared_for_parent",
                "--nocapture",
            ])
            .env("RAPIDRAW_TEST_PROCESS_LOCK", &path)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let mut output = std::io::BufReader::new(child.stdout.take().unwrap());
        loop {
            let mut line = String::new();
            assert_ne!(
                output.read_line(&mut line).unwrap(),
                0,
                "reader child failed before admission"
            );
            if line.contains("DATA_LOCK_READY") {
                break;
            }
        }
        let rejected = exclusive().is_err();
        drop(child.stdin.take());
        assert!(child.wait().unwrap().success());
        assert!(
            rejected,
            "a separate headless-style reader must block migration"
        );
        let other = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .unwrap();
        other.try_lock_shared().unwrap();
        assert!(exclusive().is_err());
        other.unlock().unwrap();
        let exclusive_lease = exclusive().unwrap();
        let newcomer = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .unwrap();
        assert!(newcomer.try_lock_shared().is_err());
        drop(exclusive_lease);
        newcomer.try_lock_shared().unwrap();
        newcomer.unlock().unwrap();
        let exclusive_lease = exclusive().unwrap();
        std::mem::forget(exclusive_lease);
        release_for_restart();
        newcomer.try_lock_shared().unwrap();
        newcomer.unlock().unwrap();
    }
}
