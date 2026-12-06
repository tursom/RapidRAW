//! Independent, read-only macOS timing probe (build with --release --no-default-features).
//! Stdin/stdout are NDJSON. Sample command (numeric id is required):
//! {"command":"sample","id":1,"mode":"direct","trigger":"change-count","delayMs":0}
//! Modes: direct / observe. Triggers: change-count / external / immediate.
//! Optional waitTimeoutMs=10000 (1..30000), observeMs=3400 (1..10000),
//! delayMs=0 (0..3000, strictly less than observeMs). Unknown fields are errors.
//! After ready, external requires {"command":"go","id":1} within waitTimeoutMs.
//! Its anchor is receipt of dispatch-go, NEVER the actual menu/copy event.
//! Immediate anchors after ready is flushed; change-count anchors at the end of
//! the first sampler query different from the pre-ready baseline (not completion).
//! The observation window ends observeMs after the anchor, independent of delay.
//! Only changeCount is sampled; direct performs exactly one get_buffer(public.png).
//! Full PNG decode and both hashes run after the sampler has stopped. No fallback,
//! format enumeration, files/text reads, clipboard writes, or image-file writes.
//! Native calls are synchronous and cannot be cancelled: on a native timeout the
//! CLI emits an error/result and exits nonzero, abandoning the worker thread.
//! Idle input expires after 60s; native startup/stop waits after 5s, PNG read after
//! 30s from dispatch. These budgets bound our waits, not macOS call execution.
//! macOS build/runtime and browser behaviour still require manual verification.

#[cfg(any(target_os = "macos", test))]
mod logic {
    use clipboard_rs::{RustImageData, common::RustImage};
    use serde_json::{Value, json};
    use sha2::{Digest, Sha256};
    use std::{
        io::{self, BufRead, Write},
        time::{Instant, SystemTime, UNIX_EPOCH},
    };

    pub const MAX_LINE_BYTES: usize = 4096;
    #[cfg(target_os = "macos")]
    pub const NATIVE_WAIT_MS: u64 = 5000;
    #[cfg(target_os = "macos")]
    pub const READ_TIMEOUT_MS: u64 = 30000;
    #[cfg(target_os = "macos")]
    pub const IDLE_TIMEOUT_MS: u64 = 60000;

    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct Config {
        pub id: u64,
        pub mode: String,
        pub trigger: String,
        pub delay_ms: u64,
        pub wait_timeout_ms: u64,
        pub observe_ms: u64,
    }

    fn number(value: &Value, key: &str, default: u64) -> Result<u64, &'static str> {
        value.get(key).map_or(Ok(default), |v| {
            v.as_u64().ok_or("expected unsigned integer")
        })
    }

    impl Config {
        pub fn parse(value: &Value) -> Result<Self, &'static str> {
            let object = value.as_object().ok_or("expected JSON object")?;
            if object.keys().any(|key| {
                ![
                    "command",
                    "id",
                    "mode",
                    "trigger",
                    "delayMs",
                    "waitTimeoutMs",
                    "observeMs",
                ]
                .contains(&key.as_str())
            }) {
                return Err("unknown sample field");
            }
            if value["command"] != "sample" {
                return Err("expected sample command");
            }
            let id = value["id"].as_u64().ok_or("id must be unsigned integer")?;
            let mode = match value.get("mode") {
                None => "direct",
                Some(v) => v.as_str().ok_or("invalid mode")?,
            };
            let trigger = match value.get("trigger") {
                None => "change-count",
                Some(v) => v.as_str().ok_or("invalid trigger")?,
            };
            if !["direct", "observe"].contains(&mode) {
                return Err("mode must be direct or observe");
            }
            if !["change-count", "external", "immediate"].contains(&trigger) {
                return Err("trigger must be change-count, external, or immediate");
            }
            let delay_ms = number(value, "delayMs", 0)?;
            let wait_timeout_ms = number(value, "waitTimeoutMs", 10000)?;
            let observe_ms = number(value, "observeMs", 3400)?;
            if delay_ms > 3000
                || !(1..=30000).contains(&wait_timeout_ms)
                || !(1..=10000).contains(&observe_ms)
                || delay_ms >= observe_ms
            {
                return Err("timing outside bounds (delayMs must be less than observeMs)");
            }
            Ok(Self {
                id,
                mode: mode.into(),
                trigger: trigger.into(),
                delay_ms,
                wait_timeout_ms,
                observe_ms,
            })
        }

        pub fn json(&self) -> Value {
            json!({"id": self.id, "mode": self.mode, "trigger": self.trigger,
                "delayMs": self.delay_ms, "waitTimeoutMs": self.wait_timeout_ms,
                "observeMs": self.observe_ms})
        }
    }

    pub fn check_go(value: &Value, id: u64) -> Result<(), &'static str> {
        if value.as_object().is_some_and(|v| v.len() == 2)
            && value["command"] == "go"
            && value["id"].as_u64() == Some(id)
        {
            Ok(())
        } else {
            Err("expected go command with matching numeric id")
        }
    }

    pub fn go_anchor(
        value: &Value,
        id: u64,
        received_ns: u64,
        ready_before_flush_ns: u64,
        wait_deadline_ns: u64,
    ) -> Result<u64, &'static str> {
        check_go(value, id)?;
        // A controller can see ready and reply while our flush is returning.
        // Reject prequeued input without rejecting that legitimate response.
        if received_ns < ready_before_flush_ns {
            Err("go-received-before-ready")
        } else if received_ns >= wait_deadline_ns {
            Err("trigger-timeout")
        } else {
            Ok(received_ns)
        }
    }

    pub fn change_anchor(first: Option<CountSample>, wait_deadline_ns: u64) -> Option<u64> {
        first
            .filter(|s| s.after_ns < wait_deadline_ns)
            .map(|s| s.after_ns)
    }

    // Bounds allocation even when a producer never terminates a line. Errors
    // deliberately omit the input and serde's diagnostic (no ordinary text logs).
    pub fn read_command(input: &mut impl BufRead) -> Result<Option<Value>, &'static str> {
        let mut bytes = Vec::new();
        std::io::Read::take(input, (MAX_LINE_BYTES + 1) as u64)
            .read_until(b'\n', &mut bytes)
            .map_err(|_| "stdin-read-failed")?;
        if bytes.is_empty() {
            return Ok(None);
        }
        if bytes.len() > MAX_LINE_BYTES {
            return Err("command-line-too-long");
        }
        if bytes.last() != Some(&b'\n') {
            return Err("unterminated-command-line");
        }
        serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(|_| "invalid-json")
    }

    pub fn write_event(out: &mut impl Write, value: &Value) -> io::Result<()> {
        serde_json::to_writer(&mut *out, value)?;
        writeln!(out)?;
        out.flush()
    }

    #[derive(Clone)]
    pub struct Clock {
        origin: Instant,
        pub utc_anchor: Value,
    }

    impl Clock {
        pub fn new() -> Self {
            let origin = Instant::now();
            let before_ns = origin.elapsed().as_nanos() as u64;
            let unix_ns = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .expect("system clock before Unix epoch")
                .as_nanos() as u64;
            let after_ns = origin.elapsed().as_nanos() as u64;
            Self {
                origin,
                utc_anchor: json!({"unixNs": unix_ns, "monoBeforeNs": before_ns,
                    "monoAfterNs": after_ns}),
            }
        }

        pub fn ns(&self) -> u64 {
            self.origin.elapsed().as_nanos() as u64
        }
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct CountSample {
        pub before_ns: u64,
        pub after_ns: u64,
        pub count: isize,
    }

    impl CountSample {
        pub fn json(self) -> Value {
            json!({"queryBeforeNs": self.before_ns, "queryAfterNs": self.after_ns,
                "changeCount": self.count})
        }
    }

    #[derive(Default)]
    pub struct Trace {
        pub changes: Vec<CountSample>, // baseline, then changes only
        pub samples: u64,
        last: Option<CountSample>,
        max_gap_ns: u64,
        max_query_ns: u64,
    }

    impl Trace {
        pub fn record(&mut self, sample: CountSample) {
            if let Some(last) = self.last {
                self.max_gap_ns = self.max_gap_ns.max(sample.after_ns - last.after_ns);
            }
            if self.last.is_none_or(|last| last.count != sample.count) {
                self.changes.push(sample);
            }
            self.max_query_ns = self.max_query_ns.max(sample.after_ns - sample.before_ns);
            self.last = Some(sample);
            self.samples += 1;
        }

        pub fn first_change(&self) -> Option<CountSample> {
            self.changes.get(1).copied()
        }

        pub fn json(&self) -> Value {
            json!({"events": self.changes.iter().map(|s| s.json()).collect::<Vec<_>>(),
                "samples": self.samples, "maxSampleGapNs": self.max_gap_ns,
                "maxQueryNs": self.max_query_ns, "lastSample": self.last.map(CountSample::json)})
        }
    }

    pub fn validate_png(bytes: &[u8]) -> Value {
        let start = Instant::now();
        if !bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
            return json!({"ok": false, "error": "invalid-png-signature", "bytes": bytes.len()});
        }
        let image = match RustImageData::from_bytes(bytes) {
            Ok(image) => image,
            Err(_) => {
                return json!({"ok": false, "error": "png-decode-failed", "bytes": bytes.len()});
            }
        };
        let (width, height) = image.get_size();
        match image.to_rgba8() {
            Ok(rgba) => json!({"ok": true, "width": width, "height": height,
                "bytes": bytes.len(), "sha256": format!("{:x}", Sha256::digest(bytes)),
                "rgba8Sha256": format!("{:x}", Sha256::digest(rgba.as_raw())),
                "elapsedMs": start.elapsed().as_secs_f64() * 1000.0}),
            Err(_) => {
                json!({"ok": false, "error": "rgba8-conversion-failed", "bytes": bytes.len()})
            }
        }
    }
}

#[cfg(target_os = "macos")]
mod macos {
    use super::logic::*;
    use clipboard_rs::{Clipboard, ClipboardContext};
    use objc2::rc::autoreleasepool;
    use objc2_app_kit::NSPasteboard;
    use serde_json::{Value, json};
    use std::{
        io,
        sync::{
            Arc, Mutex,
            atomic::{AtomicBool, Ordering},
            mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TryRecvError},
        },
        thread,
        time::Duration,
    };

    const POLL_MS: u64 = 1;

    fn emit(value: Value) -> io::Result<()> {
        write_event(&mut io::stdout().lock(), &value)
    }

    fn count(pasteboard: &NSPasteboard, clock: &Clock) -> CountSample {
        let before_ns = clock.ns();
        let count = autoreleasepool(|_| pasteboard.changeCount());
        CountSample {
            before_ns,
            after_ns: clock.ns(),
            count,
        }
    }

    struct Input {
        value: Value,
        received_ns: u64,
    }

    fn stdin_reader(clock: Clock) -> Receiver<Result<Input, &'static str>> {
        let (tx, rx) = mpsc::sync_channel(1);
        thread::spawn(move || {
            let mut input = io::stdin().lock();
            loop {
                let value = match read_command(&mut input) {
                    Ok(Some(value)) => value,
                    Ok(None) => break,
                    Err(error) => {
                        let _ = tx.send(Err(error));
                        break;
                    }
                };
                if tx
                    .send(Ok(Input {
                        value,
                        received_ns: clock.ns(),
                    }))
                    .is_err()
                {
                    break;
                }
            }
        });
        rx
    }

    struct ReadResult {
        before: CountSample,
        after: CountSample,
        start_ns: u64,
        end_ns: u64,
        bytes: Option<Vec<u8>>,
        error: Option<String>,
    }

    // Persistent worker: construct the context BEFORE started/ready, keep it on
    // one thread, and permit exactly one native PNG read per direct sample.
    fn reader(clock: Clock) -> Result<SyncSender<mpsc::Sender<ReadResult>>, &'static str> {
        let (ready_tx, ready_rx) = mpsc::sync_channel(1);
        let (request_tx, request_rx) = mpsc::sync_channel::<mpsc::Sender<ReadResult>>(1);
        thread::spawn(move || {
            let initialized = autoreleasepool(|_| {
                ClipboardContext::new().map(|context| (context, NSPasteboard::generalPasteboard()))
            });
            let (context, pasteboard) = match initialized {
                Ok(pair) => pair,
                Err(_) => {
                    let _ = ready_tx.send(false);
                    return;
                }
            };
            if ready_tx.send(true).is_err() {
                return;
            }
            while let Ok(reply) = request_rx.recv() {
                let result = autoreleasepool(|_| {
                    let before = count(&pasteboard, &clock);
                    let start_ns = clock.ns();
                    // FIRST AND ONLY content read; no has/formats/files/text/image probe.
                    let bytes = context.get_buffer("public.png");
                    let end_ns = clock.ns();
                    let after = count(&pasteboard, &clock);
                    let (bytes, error) = match bytes {
                        Ok(bytes) => (Some(bytes), None),
                        Err(error) => (None, Some(error.to_string())),
                    };
                    ReadResult {
                        before,
                        after,
                        start_ns,
                        end_ns,
                        bytes,
                        error,
                    }
                });
                if reply.send(result).is_err() {
                    break;
                }
            }
        });
        match ready_rx.recv_timeout(Duration::from_millis(NATIVE_WAIT_MS)) {
            Ok(true) => Ok(request_tx),
            Ok(false) => Err("context-creation-failed"),
            Err(_) => Err("context-creation-timeout-or-worker-failed"),
        }
    }

    struct Observer {
        trace: Arc<Mutex<Trace>>,
        stop: Arc<AtomicBool>,
        done: Receiver<u64>,
        baseline: CountSample,
    }

    impl Observer {
        fn start(clock: Clock, config: &Config) -> Result<Self, &'static str> {
            let trace = Arc::new(Mutex::new(Trace::default()));
            let stop = Arc::new(AtomicBool::new(false));
            let worker_trace = Arc::clone(&trace);
            let worker_stop = Arc::clone(&stop);
            let (ready_tx, ready_rx) = mpsc::sync_channel(1);
            let (done_tx, done) = mpsc::sync_channel(1);
            // Absolute cap also applies if the controlling code fails to stop us.
            let deadline_ns = clock.ns()
                + (NATIVE_WAIT_MS + config.wait_timeout_ms + config.observe_ms) * 1_000_000;
            thread::spawn(move || {
                let pasteboard = autoreleasepool(|_| NSPasteboard::generalPasteboard());
                let baseline = count(&pasteboard, &clock);
                worker_trace.lock().unwrap().record(baseline);
                if ready_tx.send(baseline).is_err() {
                    return;
                }
                while !worker_stop.load(Ordering::Acquire) && clock.ns() < deadline_ns {
                    thread::sleep(Duration::from_millis(POLL_MS));
                    let sample = count(&pasteboard, &clock);
                    if worker_stop.load(Ordering::Acquire) || sample.after_ns >= deadline_ns {
                        break;
                    }
                    worker_trace.lock().unwrap().record(sample);
                }
                let _ = done_tx.send(clock.ns());
            });
            match ready_rx.recv_timeout(Duration::from_millis(NATIVE_WAIT_MS)) {
                Ok(baseline) => Ok(Self {
                    trace,
                    stop,
                    done,
                    baseline,
                }),
                Err(_) => {
                    stop.store(true, Ordering::Release);
                    Err("observer-start-timeout-or-worker-failed")
                }
            }
        }

        fn finish(&self) -> Result<u64, &'static str> {
            self.stop.store(true, Ordering::Release);
            self.done
                .recv_timeout(Duration::from_millis(NATIVE_WAIT_MS))
                .map_err(|_| "observer-stop-timeout-or-worker-failed")
        }
    }

    // false means a native worker is no longer safe to reuse: exit after result.
    fn sample(
        config: &Config,
        clock: &Clock,
        input: &Receiver<Result<Input, &'static str>>,
        reader: &SyncSender<mpsc::Sender<ReadResult>>,
    ) -> io::Result<bool> {
        let observer = match Observer::start(clock.clone(), config) {
            Ok(observer) => observer,
            Err(error) => {
                emit(json!({"event": "result", "id": config.id, "ok": false, "error": error}))?;
                return Ok(false);
            }
        };
        let ready_ns = clock.ns();
        if let Err(error) = emit(
            json!({"event": "ready", "config": config.json(), "id": config.id,
            "readyBeforeFlushNs": ready_ns, "baseline": observer.baseline.json(),
            "utcAnchor": clock.utc_anchor}),
        ) {
            let _ = observer.finish();
            return Err(error);
        }
        let ready_flushed_ns = clock.ns();
        let wait_deadline_ns = ready_flushed_ns + config.wait_timeout_ms * 1_000_000;
        let mut error = None;
        let mut anchor_ns = (config.trigger == "immediate").then_some(ready_flushed_ns);
        while anchor_ns.is_none() && error.is_none() {
            if config.trigger == "change-count" {
                anchor_ns = change_anchor(
                    observer.trace.lock().unwrap().first_change(),
                    wait_deadline_ns,
                );
            } else {
                match input.try_recv() {
                    Ok(Ok(go)) => {
                        match go_anchor(
                            &go.value,
                            config.id,
                            go.received_ns,
                            ready_ns,
                            wait_deadline_ns,
                        ) {
                            Ok(ns) => anchor_ns = Some(ns),
                            Err(reason) => error = Some(reason),
                        }
                    }
                    Ok(Err(reason)) => error = Some(reason),
                    Err(TryRecvError::Disconnected) => error = Some("stdin-eof-before-go"),
                    Err(TryRecvError::Empty) => {}
                }
            }
            if anchor_ns.is_none() && clock.ns() >= wait_deadline_ns {
                error = Some("trigger-timeout");
            }
            if anchor_ns.is_none() && error.is_none() {
                thread::sleep(Duration::from_millis(POLL_MS));
            }
        }

        let (read_tx, read_rx) = mpsc::channel();
        let mut read_dispatched_ns = None;
        let mut reader_failed = false;
        let observation_deadline_ns = anchor_ns.map(|ns| ns + config.observe_ms * 1_000_000);
        if let Some(anchor) = anchor_ns {
            let read_due_ns = anchor + config.delay_ms * 1_000_000;
            let end_ns = observation_deadline_ns.unwrap();
            loop {
                let now = clock.ns();
                if config.mode == "direct" && read_dispatched_ns.is_none() && now >= read_due_ns {
                    // Do not silently turn a missed scheduling window into a late sample.
                    if now >= end_ns {
                        error = Some("read-dispatch-missed-observation-window");
                    } else {
                        if reader.try_send(read_tx.clone()).is_err() {
                            error = Some("png-reader-unavailable");
                            reader_failed = true;
                        } else {
                            read_dispatched_ns = Some(now);
                        }
                    }
                }
                if now >= end_ns || error.is_some() {
                    break;
                }
                thread::sleep(Duration::from_millis(POLL_MS));
            }
        }
        let stop_requested_ns = clock.ns();
        let stopped = observer.finish();
        let mut reusable = stopped.is_ok() && !reader_failed;
        if let Err(reason) = stopped {
            error = Some(reason);
        }
        // Clone/serialize the trace only after sampling has ended. No PNG decode
        // or hashing runs while the observer could still be sampling.
        let trace = observer.trace.lock().unwrap();
        let first_change = trace.first_change().map(CountSample::json);
        let observation = trace.json();
        drop(trace);
        let mut raw = None;
        if let Some(dispatch) = read_dispatched_ns {
            let deadline = dispatch + READ_TIMEOUT_MS * 1_000_000;
            match read_rx.recv_timeout(Duration::from_nanos(deadline.saturating_sub(clock.ns()))) {
                Ok(result) => raw = Some(result),
                Err(_) => {
                    error = Some("png-read-timeout-or-worker-failed");
                    reusable = false;
                }
            }
        }
        let validation_start_ns = clock.ns();
        let png = if stopped.is_ok() {
            raw.as_ref()
                .and_then(|r| r.bytes.as_deref())
                .map(validate_png)
        } else {
            None
        };
        let read = raw.as_ref().map(|r| {
            json!({"ok": r.bytes.is_some(),
            "error": r.error,
            "dispatchNs": read_dispatched_ns, "startNs": r.start_ns, "endNs": r.end_ns,
            "elapsedNs": r.end_ns - r.start_ns,
            "changeCountBefore": r.before.json(), "changeCountAfter": r.after.json(),
            "changeCountUnchangedAcrossRead": r.before.count == r.after.count,
            "bytes": r.bytes.as_ref().map(Vec::len)})
        });
        let ok = error.is_none()
            && (config.mode == "observe"
                || (raw.as_ref().is_some_and(|r| r.bytes.is_some())
                    && png.as_ref().is_some_and(|p| p["ok"] == true)));
        emit(
            json!({"event": "result", "id": config.id, "ok": ok, "error": error,
            "config": config.json(), "utcAnchor": clock.utc_anchor,
            "readyFlushedNs": ready_flushed_ns,
            "anchor": match config.trigger.as_str() {
                "external" => "dispatch-go", "immediate" => "ready-flushed",
                _ => "first-observed-change-count",
            }, "anchorNs": anchor_ns, "firstChange": first_change,
            "observationDeadlineNs": observation_deadline_ns,
            "observationStopRequestedNs": stop_requested_ns,
            "observerStoppedNs": stopped.ok(), "observation": observation,
            "read": read, "png": png,
            "validationStartNs": png.as_ref().map(|_| validation_start_ns),
            "resultNs": clock.ns()}),
        )?;
        Ok(reusable)
    }

    pub fn run() -> io::Result<bool> {
        let clock = Clock::new();
        let context_start_ns = clock.ns();
        let reader = match reader(clock.clone()) {
            Ok(reader) => reader,
            Err(error) => {
                emit(json!({"event": "error", "error": error}))?;
                return Ok(false);
            }
        };
        emit(json!({"event": "started", "schema": 1,
            "build": rapidraw_intake_spike::build_metadata(), "pid": std::process::id(),
            "clipboardRs": "0.3.5", "objc2": "0.6.4", "objc2AppKit": "0.3.2",
            "contextCreatedBeforeReady": true, "contextStartNs": context_start_ns,
            "contextReadyNs": clock.ns(), "utcAnchor": clock.utc_anchor,
            "clock": "std::time::Instant; all *Ns except unixNs are process-relative monotonic nanoseconds",
            "pollIntervalMs": POLL_MS, "nativeWaitMs": NATIVE_WAIT_MS,
            "readTimeoutMs": READ_TIMEOUT_MS, "idleTimeoutMs": IDLE_TIMEOUT_MS,
            "note": "dispatch-go is input receipt, not actual menu time. changeCount cannot identify the writer or prove completion; counts may change between polls or during reads. No owner/process attribution. Native timeout ends this process; it does not cancel macOS calls. macOS manual validation remains pending."}))?;
        let input = stdin_reader(clock.clone());
        loop {
            let command = match input.recv_timeout(Duration::from_millis(IDLE_TIMEOUT_MS)) {
                Ok(Ok(command)) => command,
                Ok(Err(error)) => {
                    emit(json!({"event": "error", "error": error}))?;
                    return Ok(false);
                }
                Err(RecvTimeoutError::Disconnected) => return Ok(true),
                Err(RecvTimeoutError::Timeout) => {
                    emit(json!({"event": "error", "error": "idle-input-timeout"}))?;
                    return Ok(false);
                }
            };
            let config = match Config::parse(&command.value) {
                Ok(config) => config,
                Err(error) => {
                    emit(json!({"event": "error", "error": error}))?;
                    return Ok(false);
                }
            };
            if !sample(&config, &clock, &input, &reader)? {
                return Ok(false);
            }
        }
    }
}

#[cfg(target_os = "macos")]
fn main() {
    match macos::run() {
        Ok(true) => {}
        Ok(false) => std::process::exit(1),
        Err(_) => {
            eprintln!("clipboard_macos_timing: protocol output failed");
            std::process::exit(1);
        }
    }
}

#[cfg(not(target_os = "macos"))]
fn main() {
    println!("{{\"event\":\"unsupported\",\"error\":\"clipboard_macos_timing requires macOS\"}}");
    std::process::exit(1);
}

#[cfg(test)]
mod tests {
    use super::logic::*;
    use serde_json::json;
    use std::io::Cursor;

    #[test]
    fn defaults_and_supported_modes_and_triggers() {
        let defaults = Config::parse(&json!({"command": "sample", "id": 7})).unwrap();
        assert_eq!(
            (
                defaults.delay_ms,
                defaults.wait_timeout_ms,
                defaults.observe_ms
            ),
            (0, 10000, 3400)
        );
        for mode in ["direct", "observe"] {
            for trigger in ["change-count", "external", "immediate"] {
                let config = Config::parse(&json!({"command": "sample", "id": 7,
                    "mode": mode, "trigger": trigger, "delayMs": 3000,
                    "waitTimeoutMs": 30000, "observeMs": 10000}))
                .unwrap();
                assert_eq!(config.json()["trigger"], trigger);
            }
        }
    }

    #[test]
    fn rejects_malformed_or_unbounded_config_without_echoing_it() {
        for value in [
            json!(null),
            json!({"command": "go", "id": 1}),
            json!({"command": "sample", "id": "private text"}),
        ] {
            assert!(Config::parse(&value).is_err());
        }
        for (field, value) in [
            ("mode", json!("open-retry")),
            ("trigger", json!("menu")),
            ("delayMs", json!(-1)),
            ("delayMs", json!(0.5)),
            ("delayMs", json!(3001)),
            ("waitTimeoutMs", json!(0)),
            ("waitTimeoutMs", json!(30001)),
            ("observeMs", json!(0)),
            ("observeMs", json!(10001)),
            ("mode", json!(null)),
            ("delayMs", json!("0")),
            ("captureTextAfterFailure", json!(true)),
        ] {
            let mut command = json!({"command": "sample", "id": 1});
            command[field] = value;
            assert!(Config::parse(&command).is_err(), "accepted {field}");
        }
        assert!(
            Config::parse(&json!({"command":"sample", "id":1, "delayMs":50, "observeMs":50}))
                .is_err()
        );
    }

    #[test]
    fn external_go_is_json_and_bound_to_sample_id() {
        assert!(check_go(&json!({"command":"go", "id":42}), 42).is_ok());
        for value in [
            json!("go"),
            json!({"command":"go", "id":41}),
            json!({"command":"go", "id":42, "menuTime":0}),
        ] {
            assert!(check_go(&value, 42).is_err());
        }
    }

    #[test]
    fn trigger_anchors_reject_stale_and_late_input_but_allow_go_during_flush() {
        let go = json!({"command":"go", "id":42});
        assert_eq!(go_anchor(&go, 42, 10, 10, 100), Ok(10));
        assert_eq!(
            go_anchor(&go, 42, 9, 10, 100),
            Err("go-received-before-ready")
        );
        assert_eq!(go_anchor(&go, 42, 100, 10, 100), Err("trigger-timeout"));
        let first = CountSample {
            before_ns: 19,
            after_ns: 20,
            count: 3,
        };
        assert_eq!(change_anchor(Some(first), 21), Some(20));
        assert_eq!(change_anchor(Some(first), 20), None);
        assert_eq!(change_anchor(None, 100), None);
    }

    #[test]
    fn line_protocol_is_bounded_and_ndjson() {
        let mut input =
            Cursor::new(b"{\"command\":\"go\",\"id\":1}\r\n{\"command\":\"sample\",\"id\":2}\n");
        assert_eq!(read_command(&mut input).unwrap().unwrap()["id"], 1);
        assert_eq!(read_command(&mut input).unwrap().unwrap()["id"], 2);
        assert_eq!(read_command(&mut input).unwrap(), None);
        assert_eq!(
            read_command(&mut Cursor::new(b"private text\n")),
            Err("invalid-json")
        );
        assert_eq!(
            read_command(&mut Cursor::new(b"{}")),
            Err("unterminated-command-line")
        );
        assert_eq!(
            read_command(&mut Cursor::new(vec![b' '; MAX_LINE_BYTES + 1])),
            Err("command-line-too-long")
        );
        let mut out = Vec::new();
        write_event(&mut out, &json!({"event":"ready"})).unwrap();
        write_event(&mut out, &json!({"event":"result"})).unwrap();
        let output = String::from_utf8(out).unwrap();
        assert_eq!(output.lines().count(), 2);
        assert!(
            output
                .lines()
                .all(|s| serde_json::from_str::<serde_json::Value>(s).is_ok())
        );
    }

    #[test]
    fn trace_anchors_first_difference_not_stability_or_increasing_count() {
        let mut trace = Trace::default();
        for (at, count) in [(10, 9), (20, 9), (30, 0), (40, 0), (50, 9)] {
            trace.record(CountSample {
                before_ns: at - 2,
                after_ns: at,
                count,
            });
        }
        assert_eq!(trace.first_change().unwrap().after_ns, 30);
        assert_eq!(trace.changes.len(), 3);
        assert_eq!(trace.samples, 5);
        assert_eq!(trace.json()["maxSampleGapNs"], 10);
        let mut unchanged = Trace::default();
        unchanged.record(CountSample {
            before_ns: 0,
            after_ns: 1,
            count: 0,
        });
        assert!(unchanged.first_change().is_none());
    }

    #[test]
    fn png_validation_decodes_and_hashes_original_bytes_and_rgba() {
        let bytes = include_bytes!("../tests/fixtures/rgba.png");
        let info = validate_png(bytes);
        assert_eq!(info["ok"], true);
        assert_eq!(info["width"], 2);
        assert_eq!(info["height"], 1);
        assert_eq!(info["bytes"], bytes.len());
        use sha2::{Digest, Sha256};
        assert_eq!(info["sha256"], format!("{:x}", Sha256::digest(bytes)));
        assert_eq!(
            info["rgba8Sha256"],
            format!("{:x}", Sha256::digest([255, 0, 0, 255, 0, 128, 255, 64]))
        );
        assert_eq!(
            validate_png(b"private text")["error"],
            "invalid-png-signature"
        );
        assert_eq!(
            validate_png(b"\x89PNG\r\n\x1a\n")["error"],
            "png-decode-failed"
        );
    }

    #[test]
    fn clock_has_a_bracketed_utc_anchor_and_monotonic_values() {
        let clock = Clock::new();
        let anchor = &clock.utc_anchor;
        assert!(anchor["unixNs"].as_u64().unwrap() > 0);
        assert!(
            anchor["monoBeforeNs"].as_u64().unwrap() <= anchor["monoAfterNs"].as_u64().unwrap()
        );
        assert!(clock.ns() <= clock.ns());
    }
}
