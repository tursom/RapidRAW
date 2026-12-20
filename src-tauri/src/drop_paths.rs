//! Receive disk-backed HTML5 drops without reading file bytes or replacing Wry's IPC handler.
use std::cell::RefCell;
use std::rc::{Rc, Weak};

use tauri::{AppHandle, Emitter, Manager};
use webview2_com::{
    CoTaskMemPWSTR,
    Microsoft::Web::WebView2::Win32::{
        ICoreWebView2File, ICoreWebView2WebMessageReceivedEventArgs,
        ICoreWebView2WebMessageReceivedEventArgs2,
    },
    WebMessageReceivedEventHandler,
};
use windows::core::{Interface, PWSTR};

const MAIN: &str = "main";
const EVENT: &str = "intake-drop-paths";

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct DropRequest<'a> {
    #[serde(rename = "type")]
    kind: &'a str,
    id: String,
}

#[derive(Clone, serde::Serialize)]
struct DropPaths {
    id: String,
    paths: Option<Vec<String>>,
}

fn trusted_page(source: &str) -> bool {
    let Ok(url) = tauri::Url::parse(source) else {
        return false;
    };
    if url.scheme() != "http" || !url.username().is_empty() || url.password().is_some() {
        return false;
    }
    match (url.host_str(), url.port()) {
        (Some("tauri.localhost"), None) => true,
        #[cfg(debug_assertions)]
        (Some("localhost"), Some(1420)) => true,
        _ => false,
    }
}

fn string_property(get: impl FnOnce(*mut PWSTR) -> windows::core::Result<()>) -> Option<String> {
    let mut raw = PWSTR::null();
    let result = get(&mut raw);
    // Free even on failure. Unlike take_pwstr, never silently replace invalid UTF-16 in a path.
    let _owner = CoTaskMemPWSTR::from(raw);
    result.ok()?;
    if raw.is_null() {
        return None;
    }
    // WebView2 returns a NUL-terminated string owned by the guard above.
    unsafe { raw.to_string() }.ok()
}

fn file_paths(args: &ICoreWebView2WebMessageReceivedEventArgs) -> Option<Vec<String>> {
    let args = args
        .cast::<ICoreWebView2WebMessageReceivedEventArgs2>()
        .ok()?;
    let objects = unsafe { args.AdditionalObjects() }.ok()?;
    let mut count = 0;
    unsafe { objects.Count(&mut count) }.ok()?;
    // Preserve File[] order; a partial list would misalign paths and files.
    (0..count)
        .map(|index| {
            let object = unsafe { objects.GetValueAtIndex(index) }.ok()?;
            let file = object.cast::<ICoreWebView2File>().ok()?;
            string_property(|out| unsafe { file.Path(out) }).filter(|path| !path.is_empty())
        })
        .collect()
}

fn receive(args: ICoreWebView2WebMessageReceivedEventArgs) -> Option<DropPaths> {
    let source = string_property(|out| unsafe { args.Source(out) })?;
    if !trusted_page(&source) {
        return None;
    }
    // Wry shares this event. Only handle our JSON.stringify message, ignoring normal IPC.
    let text = string_property(|out| unsafe { args.TryGetWebMessageAsString(out) })?;
    // Reject arrays (which serde can also decode as structs) and unrelated IPC envelopes.
    if !text.trim_start().starts_with('{') {
        return None;
    }
    let DropRequest { kind, id } = serde_json::from_str(&text).ok()?;
    if kind != "rapidraw-drop" {
        return None;
    }
    Some(DropPaths {
        id,
        paths: file_paths(&args),
    })
}

fn install(webview: tauri::webview::PlatformWebview, app: AppHandle) -> Result<(), String> {
    // UI-thread serialization covers concurrent StrictMode calls. Only the main WebView's
    // handler owns this Rc, so releasing the handler also permits a new window to register.
    thread_local! {
        static SUBSCRIPTION: RefCell<Weak<AppHandle>> = const { RefCell::new(Weak::new()) };
    }

    let core = unsafe { webview.controller().CoreWebView2() }.map_err(|err| err.to_string())?;
    if !string_property(|out| unsafe { core.Source(out) })
        .as_deref()
        .is_some_and(trusted_page)
    {
        return Err("Cannot register drop paths for an untrusted page".into());
    }
    if SUBSCRIPTION.with_borrow(|subscription| subscription.strong_count() != 0) {
        return Ok(());
    }

    let app = Rc::new(app);
    let subscription = Rc::downgrade(&app);
    let handler = WebMessageReceivedEventHandler::create(Box::new(move |_, args| {
        if let Some(payload) = args.and_then(receive)
            && let Err(err) = app.emit_to(MAIN, EVENT, payload)
        {
            log::warn!("Failed to emit {EVENT}: {err}");
        }
        Ok(())
    }));
    let mut token = 0;
    unsafe { core.add_WebMessageReceived(&handler, &mut token) }.map_err(|err| err.to_string())?;
    SUBSCRIPTION.set(subscription);
    Ok(())
}

#[tauri::command]
pub async fn register_drop_paths(window: tauri::WebviewWindow) -> Result<(), String> {
    if window.label() != MAIN {
        return Err("Drop paths are only available in the main window".into());
    }
    // with_webview only confirms dispatch. Await actual registration before JS can post files.
    let app = window.app_handle().clone();
    let (tx, rx) = tokio::sync::oneshot::channel();
    window
        .with_webview(move |webview| {
            let _ = tx.send(install(webview, app));
        })
        .map_err(|err| err.to_string())?;
    rx.await
        .map_err(|_| "Drop path registration cancelled".to_string())?
}
