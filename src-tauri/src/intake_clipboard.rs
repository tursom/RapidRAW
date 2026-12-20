//! Only confirmed plain text / empty snapshots may authorize adjustment paste.
use crate::history::imports::ValidatedPng;
#[cfg(any(windows, target_os = "macos", test))]
use crate::history::imports::{MAX_BYTES, MAX_EDGE, MAX_PIXELS};
use clipboard_rs::{Clipboard, ClipboardContext};
use std::sync::{Mutex, TryLockError};
use std::time::{Duration, Instant};

const MARKER: &str = "RapidRAW:adjustments";
const FOCUS_GUARD: Duration = Duration::from_millis(500);
const OPEN_RETRY: Duration = Duration::from_millis(50);
const REREAD: Duration = Duration::from_millis(200);
const TIMEOUT: Duration = Duration::from_secs(3);
static FOCUS: Mutex<Option<Instant>> = Mutex::new(None);
static READING: Mutex<()> = Mutex::new(());

pub(crate) fn on_focus() {
    *FOCUS.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
}

fn last_focus() -> Option<Instant> {
    *FOCUS.lock().unwrap_or_else(|e| e.into_inner())
}

#[derive(Debug, serde::Serialize, PartialEq)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub(crate) enum ClipboardResult {
    Files { paths: Vec<String> },
    Image { path: String },
    Marker,
    None,
    Busy,
    Failed,
}

// Keep bytes private until the post-decode revision check. No speculative imports.
#[derive(Debug, PartialEq)]
enum Sample {
    Files(Vec<String>),
    Png(ValidatedPng),
    Marker,
    Text,
    Empty,
    Failed,
    Busy,
}

fn files(paths: Vec<String>) -> Sample {
    if paths.is_empty()
        || paths
            .iter()
            .any(|p| !std::path::Path::new(p).is_absolute() || p.contains('\0'))
    {
        Sample::Failed
    } else {
        Sample::Files(paths)
    }
}

fn text(value: &str) -> Sample {
    match value {
        MARKER => Sample::Marker,
        "" => Sample::Empty,
        _ => Sample::Text,
    }
}

fn png(bytes: Vec<u8>) -> Sample {
    ValidatedPng::new(bytes).map_or(Sample::Failed, Sample::Png)
}

// clipboard-rs get_image() has no way to set limits before it allocates pixels.
// Decode the same DIB/TIFF data under the import budget, then encode as RGBA PNG.
#[cfg(any(windows, target_os = "macos", test))]
fn bitmap(mut decoder: impl image::ImageDecoder) -> Sample {
    use image::ImageEncoder;
    use std::io::{self, Write};

    struct LimitedPng(Vec<u8>);
    impl Write for LimitedPng {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            if buf.len() > MAX_BYTES - self.0.len() {
                return Err(io::Error::other("Clipboard PNG exceeds import limit"));
            }
            self.0.extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    let (w, h) = decoder.dimensions();
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_EDGE);
    limits.max_image_height = Some(MAX_EDGE);
    if w == 0
        || h == 0
        || u64::from(w) * u64::from(h) > MAX_PIXELS
        || limits.reserve(decoder.total_bytes()).is_err()
        || decoder.set_limits(limits).is_err()
    {
        return Sample::Failed;
    }
    let Ok(image) = image::DynamicImage::from_decoder(decoder) else {
        return Sample::Failed;
    };
    let mut output = LimitedPng(Vec::new());
    if image::codecs::png::PngEncoder::new(&mut output)
        .write_image(&image.into_rgba8(), w, h, image::ExtendedColorType::Rgba8)
        .is_err()
    {
        return Sample::Failed;
    }
    png(output.0)
}

fn stable_read(
    mut revision: impl FnMut() -> Option<i64>,
    mut read: impl FnMut() -> Sample,
    mut wait: impl FnMut(Duration) -> bool,
) -> Sample {
    let mut previous = None;
    loop {
        let Some(before) = revision() else {
            return Sample::Failed;
        };
        let sample = read();
        if revision() != Some(before) {
            previous = None;
        } else if sample != Sample::Busy {
            if matches!(sample, Sample::Files(_) | Sample::Png(_)) {
                return sample;
            }
            // Never turn a failed image/file probe into a text fallback on the
            // same revision, even if the next probe can read a marker.
            if let Some((version, first)) = previous
                && version == before
            {
                return if first == sample {
                    sample
                } else {
                    Sample::Failed
                };
            }
            if sample == Sample::Marker {
                return sample;
            }
            previous = Some((before, sample));
            if !wait(REREAD) {
                return Sample::Busy;
            }
            continue;
        }
        if !wait(OPEN_RETRY) {
            return Sample::Busy;
        }
    }
}

fn read_blocking() -> ClipboardResult {
    let _reading = match READING.try_lock() {
        Ok(guard) => guard,
        Err(TryLockError::WouldBlock) => return ClipboardResult::Busy,
        Err(TryLockError::Poisoned(_)) => return ClipboardResult::Failed,
    };
    let focus = loop {
        let focus = last_focus();
        let Some(remaining) = focus.and_then(|t| FOCUS_GUARD.checked_sub(t.elapsed())) else {
            break focus;
        };
        std::thread::sleep(remaining);
    };
    let deadline = Instant::now() + TIMEOUT;
    let sample = stable_read(platform::revision, platform::read, |delay| {
        std::thread::sleep(delay.min(deadline.saturating_duration_since(Instant::now())));
        Instant::now() < deadline && last_focus() == focus
    });
    if last_focus() != focus {
        return ClipboardResult::Busy;
    }
    match sample {
        Sample::Files(paths) => ClipboardResult::Files { paths },
        Sample::Png(bytes) => bytes
            .store()
            .map(|path| ClipboardResult::Image { path })
            .unwrap_or(ClipboardResult::Failed),
        Sample::Marker => ClipboardResult::Marker,
        Sample::Text | Sample::Empty => ClipboardResult::None,
        Sample::Busy => ClipboardResult::Busy,
        Sample::Failed => ClipboardResult::Failed,
    }
}

#[tauri::command]
pub(crate) async fn read_system_clipboard(window: tauri::WebviewWindow) -> ClipboardResult {
    if window.label() != "main" {
        return ClipboardResult::Failed;
    }
    tauri::async_runtime::spawn_blocking(read_blocking)
        .await
        .unwrap_or(ClipboardResult::Failed)
}

#[cfg(not(target_os = "linux"))]
fn write_marker() -> Result<(), String> {
    ClipboardContext::new()
        .and_then(|ctx| ctx.set_text(MARKER.to_owned()))
        .map_err(|e| e.to_string())
}

fn retry_write(
    mut write: impl FnMut() -> Result<(), String>,
    wait: impl Fn(Duration),
) -> Result<(), String> {
    for delay in [OPEN_RETRY, REREAD] {
        if write().is_ok() {
            return Ok(());
        }
        wait(delay);
    }
    write()
}

#[tauri::command]
pub(crate) async fn write_adjustments_marker(window: tauri::WebviewWindow) -> Result<(), String> {
    if window.label() != "main" {
        return Err("Clipboard access is limited to the main window".into());
    }
    tauri::async_runtime::spawn_blocking(|| retry_write(write_marker, std::thread::sleep))
        .await
        .map_err(|e| e.to_string())?
}

#[cfg(windows)]
mod platform {
    use super::*;
    use clipboard_win::{Clipboard as NativeClipboard, formats::*, get, is_format_avail};

    pub(super) fn revision() -> Option<i64> {
        clipboard_win::seq_num().map(|n| i64::from(n.get()))
    }

    // Same RawData as clipboard-rs get_buffer("PNG"), but keep the single
    // successful open through the size check and copy. Its get_clipboard()
    // would reopen with new_attempts(10), racing the owner and our deadline.
    fn buffer(format: u32) -> Result<Option<Vec<u8>>, ()> {
        match clipboard_win::size(format) {
            Some(n) if n.get() <= MAX_BYTES => get(RawData(format)).map(Some).map_err(|_| ()),
            None if !is_format_avail(format) => Ok(None),
            _ => Err(()),
        }
    }

    pub(super) fn read() -> Sample {
        let Ok(clip) = NativeClipboard::new() else {
            return Sample::Busy;
        };
        if is_format_avail(CF_HDROP) {
            return get(FileList).map(files).unwrap_or(Sample::Failed);
        }
        let Some(id) = clipboard_win::register_format("PNG") else {
            return Sample::Failed;
        };
        for format in [id.get(), CF_DIBV5, CF_DIB] {
            let bytes = match buffer(format) {
                Ok(Some(bytes)) => bytes,
                Ok(None) => continue,
                Err(()) => return Sample::Failed,
            };
            drop(clip);
            if format == id.get() {
                return png(bytes);
            }
            return image::codecs::bmp::BmpDecoder::new_without_file_header(std::io::Cursor::new(
                bytes,
            ))
            .map(bitmap)
            .unwrap_or(Sample::Failed);
        }
        // CountClipboardFormats distinguishes zero from error via last-error.
        // Never infer empty from a failed read or an empty enumeration.
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn SetLastError(code: u32);
        }
        // SAFETY: only resets the current worker thread's last-error slot.
        unsafe { SetLastError(0) };
        match clipboard_win::count_formats() {
            Some(0) => Sample::Empty,
            Some(count) if is_format_avail(CF_UNICODETEXT) => {
                // Veto unrecognized representations alongside text (e.g. JPEG).
                let plain = clipboard_win::EnumFormats::new()
                    .filter(|f| matches!(*f, CF_TEXT | CF_OEMTEXT | CF_UNICODETEXT | CF_LOCALE))
                    .count();
                if plain != count {
                    return Sample::Failed;
                }
                get::<String, _>(Unicode)
                    .map(|s| text(&s))
                    .unwrap_or(Sample::Failed)
            }
            _ => Sample::Failed,
        }
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use super::*;
    use clipboard_rs::ContentFormat;
    use objc2_app_kit::NSPasteboard;
    use objc2_foundation::NSString;

    pub(super) fn revision() -> Option<i64> {
        Some(NSPasteboard::generalPasteboard().changeCount() as i64)
    }

    pub(super) fn read() -> Sample {
        objc2::rc::autoreleasepool(|_| {
            let Ok(ctx) = ClipboardContext::new() else {
                return Sample::Failed;
            };
            if let Ok(paths) = ctx.get_files() {
                return files(paths);
            }
            if ctx.has(ContentFormat::Files) {
                return Sample::Failed;
            }
            let board = NSPasteboard::generalPasteboard();
            // dataForType is get_buffer's underlying call. Check NSData length
            // before copying, and never ask NSImage to expand untrusted data.
            for format in ["public.png", "public.tiff"] {
                if let Some(data) = board.dataForType(&NSString::from_str(format)) {
                    if data.length() > MAX_BYTES {
                        return Sample::Failed;
                    }
                    if format == "public.png" {
                        return png(data.to_vec());
                    }
                    return image::codecs::tiff::TiffDecoder::new(std::io::Cursor::new(
                        data.to_vec(),
                    ))
                    .map(bitmap)
                    .unwrap_or(Sample::Failed);
                }
                if ctx.has(ContentFormat::Other(format.into())) {
                    return Sample::Failed;
                }
            }
            if ctx.has(ContentFormat::Image) {
                return Sample::Failed;
            }
            let Some(items) = board.pasteboardItems() else {
                return Sample::Failed;
            };
            if items.is_empty() {
                return Sample::Empty;
            }
            // get_text() alone may select just one representation of one item.
            if items.count() != 1
                || items.objectAtIndex(0).types().iter().any(|ty| {
                    !matches!(
                        ty.to_string().as_str(),
                        "public.utf8-plain-text"
                            | "public.utf16-plain-text"
                            | "public.utf16-external-plain-text"
                            | "NSStringPboardType"
                    )
                })
            {
                return Sample::Failed;
            }
            ctx.get_text().map(|s| text(&s)).unwrap_or(Sample::Failed)
        })
    }
}

#[cfg(target_os = "linux")]
use platform::write_marker;

#[cfg(target_os = "linux")]
mod platform {
    use super::*;

    // X11 starts an owner thread per context. Keep one alive and serialize
    // requests on its connection. There is no portable revision in clipboard-rs.
    static CONTEXT: Mutex<Option<ClipboardContext>> = Mutex::new(None);
    fn with_context<T>(f: impl FnOnce(&ClipboardContext) -> T) -> Result<T, String> {
        let mut slot = CONTEXT.lock().map_err(|_| "Clipboard lock poisoned")?;
        if slot.is_none() {
            *slot = Some(ClipboardContext::new().map_err(|e| e.to_string())?);
        }
        Ok(f(slot.as_ref().unwrap()))
    }

    pub(super) fn write_marker() -> Result<(), String> {
        with_context(|ctx| ctx.set_text(MARKER.to_owned()).map_err(|e| e.to_string()))?
    }

    pub(super) fn revision() -> Option<i64> {
        Some(0)
    }

    pub(super) fn read() -> Sample {
        with_context(|ctx| {
            if let Ok(bytes) = ctx.get_buffer("text/uri-list")
                && !bytes.is_empty()
            {
                let Ok(list) = std::str::from_utf8(&bytes) else {
                    return Sample::Failed;
                };
                let paths = list
                    .lines()
                    .filter(|s| !s.is_empty() && !s.starts_with('#'))
                    .map(|s| {
                        tauri::Url::parse(s)
                            .ok()?
                            .to_file_path()
                            .ok()?
                            .into_os_string()
                            .into_string()
                            .ok()
                    })
                    .collect::<Option<Vec<_>>>();
                return paths.map(files).unwrap_or(Sample::Failed);
            }
            if let Ok(bytes) = ctx.get_buffer("image/png")
                && !bytes.is_empty()
            {
                return png(bytes);
            }
            // X11 get_text() returns Ok("") on errors. Require actual UTF-8
            // data and veto mixed/unknown targets, never infer an empty board.
            let Ok(bytes) = ctx.get_buffer("UTF8_STRING") else {
                return Sample::Failed;
            };
            let Ok(s) = std::str::from_utf8(&bytes) else {
                return Sample::Failed;
            };
            let Ok(targets) = ctx.available_formats() else {
                return Sample::Failed;
            };
            if s.is_empty()
                || !targets.iter().any(|t| t == "UTF8_STRING")
                || targets.iter().any(|t| {
                    !matches!(
                        t.as_str(),
                        "UTF8_STRING"
                            | "STRING"
                            | "TEXT"
                            | "COMPOUND_TEXT"
                            | "text/plain"
                            | "text/plain;charset=utf-8"
                    )
                })
            {
                return Sample::Failed;
            }
            text(s)
        })
        .unwrap_or(Sample::Failed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::io::Cursor;

    #[test]
    fn ipc_never_exposes_image_bytes() {
        use ClipboardResult::*;
        for (result, expected) in [
            (
                Files {
                    paths: vec!["a".into(), "b".into()],
                },
                json!({"kind":"files","paths":["a","b"]}),
            ),
            (
                Image { path: "a".into() },
                json!({"kind":"image","path":"a"}),
            ),
            (Marker, json!({"kind":"marker"})),
            (None, json!({"kind":"none"})),
            (Busy, json!({"kind":"busy"})),
            (Failed, json!({"kind":"failed"})),
        ] {
            assert_eq!(serde_json::to_value(result).unwrap(), expected);
        }
    }

    fn sequence(samples: impl IntoIterator<Item = Sample>) -> (Sample, Vec<Duration>) {
        let mut samples = samples.into_iter();
        let mut waits = vec![];
        let result = stable_read(
            || Some(7),
            || samples.next().unwrap(),
            |d| {
                waits.push(d);
                waits.iter().sum::<Duration>() < TIMEOUT
            },
        );
        (result, waits)
    }

    #[test]
    fn short_lock_recovers_and_long_lock_never_falls_back() {
        use Sample::*;
        assert_eq!(
            sequence([Busy, Busy, Marker]),
            (Marker, vec![OPEN_RETRY; 2])
        );
        assert_eq!(
            sequence(std::iter::repeat_with(|| Busy)),
            (Busy, vec![OPEN_RETRY; 60])
        );
        assert_eq!(stable_read(|| None, || Marker, |_| true), Failed);
    }

    #[test]
    fn only_confirmed_text_or_empty_can_fall_back() {
        use Sample::*;
        assert_eq!(sequence([text(MARKER)]), (Marker, vec![]));
        assert_eq!(
            sequence([text("RapidRAW:adjustments "), Text]),
            (Text, vec![REREAD])
        );
        assert_eq!(sequence([Empty, Empty]), (Empty, vec![REREAD]));
        assert_eq!(
            sequence([Failed, Busy, Marker]),
            (Failed, vec![REREAD, OPEN_RETRY])
        );
        assert_eq!(sequence([Failed, Text]).0, Failed);
        assert_eq!(sequence([Text, Failed]).0, Failed);
        assert_eq!(sequence([Failed, Failed]).0, Failed);
        assert_eq!(sequence([Failed, png(test_png())]).0, png(test_png()));
        assert_eq!(files(vec![]), Failed);
        assert_eq!(files(vec!["relative.png".into()]), Failed);
    }

    #[test]
    fn revision_change_discards_stale_results_and_restarts_confirmation() {
        use Sample::*;
        let mut revisions = [1, 2, 2, 3, 3, 3, 4, 4, 4, 4].into_iter();
        let mut reads = [Marker, png(test_png()), Empty, Text, Text].into_iter();
        let mut waits = vec![];
        let result = stable_read(
            || revisions.next(),
            || reads.next().unwrap(),
            |delay| {
                waits.push(delay);
                true
            },
        );
        assert_eq!(result, Text);
        assert_eq!(waits, [OPEN_RETRY, OPEN_RETRY, REREAD, REREAD]);
    }

    #[test]
    fn marker_write_stops_on_success_or_reports_last_error() {
        let mut attempts = [Err("locked".to_owned()), Ok(())].into_iter();
        assert_eq!(retry_write(|| attempts.next().unwrap(), |_| {}), Ok(()));
        let mut n = 0;
        let result = retry_write(
            || {
                n += 1;
                Err(n.to_string())
            },
            |_| {},
        );
        assert_eq!(result, Err("3".into()));
    }

    fn test_png() -> Vec<u8> {
        let mut out = Cursor::new(Vec::new());
        image::DynamicImage::new_rgba8(2, 1)
            .write_to(&mut out, image::ImageFormat::Png)
            .unwrap();
        out.into_inner()
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "requires a private Xvfb display and an isolated edit store"]
    fn isolated_x11_clipboard() {
        assert_eq!(std::env::var("RAPIDRAW_XVFB").as_deref(), Ok("1"));
        let tmp = tempfile::tempdir().unwrap();
        crate::edit_store::init(tmp.path().to_path_buf());
        assert_eq!(crate::edit_store::root(), Some(tmp.path()));
        write_marker().unwrap();
        on_focus();
        assert_eq!(read_blocking(), ClipboardResult::Marker);
        assert!(last_focus().unwrap().elapsed() >= FOCUS_GUARD);
        let owner = ClipboardContext::new().unwrap();
        owner.set_text("other text".into()).unwrap();
        assert_eq!(read_blocking(), ClipboardResult::None);
        owner
            .set_buffer(
                "text/uri-list",
                b"file:///tmp/a%20b.jpg\r\nfile:///tmp/2.NEF\r\n".to_vec(),
            )
            .unwrap();
        assert_eq!(
            read_blocking(),
            ClipboardResult::Files {
                paths: vec!["/tmp/a b.jpg".into(), "/tmp/2.NEF".into()]
            }
        );
        owner.set_buffer("image/png", b"broken".to_vec()).unwrap();
        assert_eq!(read_blocking(), ClipboardResult::Failed);
        let bytes = test_png();
        owner.set_buffer("image/png", bytes.clone()).unwrap();
        let ClipboardResult::Image { path } = read_blocking() else {
            panic!("expected imported PNG")
        };
        assert!(std::path::Path::new(&path).starts_with(tmp.path().join("history/imported")));
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        assert_eq!(read_blocking(), ClipboardResult::Image { path });
    }

    #[test]
    fn raw_png_requires_full_decode_and_preserves_original_bytes() {
        let bytes = test_png();
        assert_eq!(png(bytes[..33].to_vec()), Sample::Failed);
        assert_eq!(png(b"not png".to_vec()), Sample::Failed);
        let Sample::Png(image) = png(bytes.clone()) else {
            panic!("expected PNG")
        };
        assert_eq!(image.bytes(), bytes);
    }

    #[test]
    fn dib_fallback_checks_dimensions_before_pixel_allocation() {
        fn dib(w: i32, h: i32) -> Sample {
            let mut bytes = [0u8; 44]; // BITMAPINFOHEADER + one padded BGR pixel
            bytes[0] = 40;
            bytes[4..8].copy_from_slice(&w.to_le_bytes());
            bytes[8..12].copy_from_slice(&h.to_le_bytes());
            bytes[12] = 1;
            bytes[14] = 24;
            bytes[42] = 255;
            bitmap(
                image::codecs::bmp::BmpDecoder::new_without_file_header(Cursor::new(bytes))
                    .unwrap(),
            )
        }
        let Sample::Png(bytes) = dib(1, 1) else {
            panic!("expected PNG")
        };
        assert_eq!(
            image::load_from_memory(bytes.bytes())
                .unwrap()
                .into_rgba8()
                .as_raw(),
            &[255, 0, 0, 255]
        );
        assert_eq!(dib(32_769, 1), Sample::Failed);
        assert_eq!(dib(8_001, 8_000), Sample::Failed);
    }
}
