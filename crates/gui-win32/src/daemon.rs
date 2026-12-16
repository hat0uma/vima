//! Resident Host IPC (`vima --daemon`, `--use-daemon`, `--daemon-status`,
//! `--daemon-stop`).
//!
//! The host listens on a per-user local named pipe. Every connection carries
//! one request and its responses, each a msgpack value framed by a 4-byte
//! little-endian length (at most [`MAX_FRAME`]). A pipe thread decodes the
//! request, hands it to the UI thread through a channel plus a wake callback,
//! and writes the UI thread's replies back until a final one.
use gui_core::rpc::is_valid_local_pipe_addr;
use rmpv::Value;
use std::{
    env,
    ffi::{OsString, c_void},
    fs::{File, OpenOptions},
    io::{self, Read, Write},
    os::windows::io::{AsRawHandle, FromRawHandle, RawHandle},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, Sender, SyncSender},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use windows::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow;
use windows_core::HSTRING;

/// Largest accepted frame body.
pub const MAX_FRAME: usize = 16 * 1024 * 1024;
const PIPE_PREFIX: &str = r"\\.\pipe\";
const BUSY_RETRY: Duration = Duration::from_secs(2);

const PIPE_ACCESS_DUPLEX: u32 = 0x0000_0003;
const FILE_FLAG_FIRST_PIPE_INSTANCE: u32 = 0x0008_0000;
const PIPE_TYPE_BYTE_WAIT: u32 = 0; // PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT
const PIPE_REJECT_REMOTE_CLIENTS: u32 = 0x0000_0008;
const PIPE_UNLIMITED_INSTANCES: u32 = 255;
const BUFFER_SIZE: u32 = 64 * 1024;
const ERROR_FILE_NOT_FOUND: i32 = 2;
const ERROR_ACCESS_DENIED: i32 = 5;
const ERROR_PIPE_BUSY: i32 = 231;
const ERROR_PIPE_CONNECTED: i32 = 535;

// The workspace's `windows` features do not include Win32_Security or
// Win32_System_IO, which gate these bindings there.
#[link(name = "kernel32")]
unsafe extern "system" {
    fn CreateNamedPipeW(
        name: *const u16,
        open_mode: u32,
        pipe_mode: u32,
        max_instances: u32,
        out_buffer_size: u32,
        in_buffer_size: u32,
        default_timeout: u32,
        security_attributes: *const c_void,
    ) -> RawHandle;
    fn ConnectNamedPipe(pipe: RawHandle, overlapped: *mut c_void) -> i32;
    fn DisconnectNamedPipe(pipe: RawHandle) -> i32;
    fn WaitNamedPipeW(name: *const u16, timeout_ms: u32) -> i32;
    fn GetNamedPipeServerProcessId(pipe: RawHandle, server_process_id: *mut u32) -> i32;
}

/// The pipe for `--daemon-pipe` / `startup.daemon_pipe`: a bare name, or a
/// full `\\.\pipe\name` or `//./pipe/name`. Without one, the per-user
/// default `\\.\pipe\vima-host-<USERNAME>`.
pub fn pipe_path(custom: Option<&str>) -> Result<String, String> {
    let path = match custom {
        None => default_pipe_path(),
        Some(name) if name.starts_with(PIPE_PREFIX) || name.starts_with("//./pipe/") => {
            name.replace('/', "\\")
        }
        Some(name) => format!("{PIPE_PREFIX}{name}"),
    };
    if is_valid_local_pipe_addr(&path) {
        Ok(path)
    } else {
        Err(format!("invalid Resident Host pipe name: {path}"))
    }
}

fn default_pipe_path() -> String {
    let user = env::var("USERNAME").unwrap_or_default();
    format!("{PIPE_PREFIX}vima-host-{}", sanitize(&user))
}

fn sanitize(user: &str) -> String {
    let mut name: String = user
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect();
    while name.contains("..") {
        name = name.replace("..", "._");
    }
    if name.is_empty() { "user".into() } else { name }
}

// ---- Messages ---------------------------------------------------------

pub enum DaemonRequest {
    Open {
        paths: Vec<String>,
        reply: SyncSender<DaemonResponse>,
    },
    Launch {
        received_at: Instant,
        cwd: PathBuf,
        args: Vec<String>,
        wait: bool,
        /// Client process start until the request was sent.
        launcher_ipc_ms: Option<f64>,
        reply: SyncSender<DaemonResponse>,
    },
    Status {
        reply: SyncSender<DaemonResponse>,
    },
    Stop {
        reply: SyncSender<DaemonResponse>,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct DaemonStatus {
    pub pid: u32,
    pub sessions: u64,
    pub uptime_ms: f64,
    pub webview2_sessions: u64,
}

impl DaemonStatus {
    pub fn to_json_line(&self, pipe: &str) -> String {
        format!(
            "{{\"running\":true,\"pipe\":\"{}\",\"pid\":{},\"sessions\":{},\"webview2_sessions\":{},\"uptime_ms\":{:.3}}}",
            pipe.replace('\\', "\\\\"),
            self.pid,
            self.sessions,
            self.webview2_sessions,
            self.uptime_ms
        )
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum DaemonResponse {
    /// The session is up. Final unless the client waits.
    Launched,
    /// A waited-for session ended. `timings` is its startup JSON line when
    /// the launch asked for timings.
    Exited {
        timings: Option<String>,
        reason: Option<String>,
    },
    Status(DaemonStatus),
    Stopping,
    Error(String),
}

fn field<'a>(map: &'a [(Value, Value)], key: &str) -> Option<&'a Value> {
    map.iter()
        .find_map(|(k, v)| (k.as_str() == Some(key)).then_some(v))
}

fn opt_str(value: Option<&str>) -> Value {
    value.map_or(Value::Nil, Value::from)
}

impl DaemonResponse {
    fn is_final(&self, wait: bool) -> bool {
        !matches!(self, Self::Launched) || !wait
    }

    fn encode(&self) -> Value {
        let kind = |k: &str| ("kind".into(), Value::from(k));
        Value::Map(match self {
            Self::Launched => vec![kind("launched")],
            Self::Exited { timings, reason } => vec![
                kind("exited"),
                ("timings".into(), opt_str(timings.as_deref())),
                ("reason".into(), opt_str(reason.as_deref())),
            ],
            Self::Status(s) => vec![
                kind("status"),
                ("pid".into(), s.pid.into()),
                ("sessions".into(), s.sessions.into()),
                ("webview2_sessions".into(), s.webview2_sessions.into()),
                ("uptime_ms".into(), s.uptime_ms.into()),
            ],
            Self::Stopping => vec![kind("stopping")],
            Self::Error(message) => {
                vec![kind("error"), ("message".into(), message.as_str().into())]
            }
        })
    }

    fn decode(value: &Value) -> io::Result<Self> {
        let map = value
            .as_map()
            .ok_or_else(|| invalid("response is not a map"))?;
        let text = |key| field(map, key).and_then(Value::as_str).map(str::to_owned);
        let int = |key| field(map, key).and_then(Value::as_u64).unwrap_or_default();
        Ok(match field(map, "kind").and_then(Value::as_str) {
            Some("launched") => Self::Launched,
            Some("exited") => Self::Exited {
                timings: text("timings"),
                reason: text("reason"),
            },
            Some("status") => Self::Status(DaemonStatus {
                pid: int("pid") as u32,
                sessions: int("sessions"),
                webview2_sessions: int("webview2_sessions"),
                uptime_ms: field(map, "uptime_ms")
                    .and_then(Value::as_f64)
                    .unwrap_or_default(),
            }),
            Some("stopping") => Self::Stopping,
            Some("error") => Self::Error(text("message").unwrap_or_default()),
            _ => return Err(invalid("unknown response kind")),
        })
    }
}

/// A request as it travels on the pipe.
#[derive(Clone, Debug, PartialEq)]
enum WireRequest {
    Open(Vec<String>),
    Launch {
        cwd: PathBuf,
        args: Vec<String>,
        wait: bool,
        launcher_ipc_ms: Option<f64>,
    },
    Status,
    Stop,
}

impl WireRequest {
    fn encode(&self) -> io::Result<Value> {
        let op = |o: &str| ("op".into(), Value::from(o));
        Ok(Value::Map(match self {
            Self::Launch {
                cwd,
                args,
                wait,
                launcher_ipc_ms,
            } => vec![
                op("launch"),
                (
                    "cwd".into(),
                    cwd.to_str()
                        .ok_or_else(|| invalid("working directory is not UTF-8"))?
                        .into(),
                ),
                (
                    "args".into(),
                    Value::Array(args.iter().map(|a| a.as_str().into()).collect()),
                ),
                ("wait".into(), (*wait).into()),
                (
                    "launcher_ipc_ms".into(),
                    launcher_ipc_ms.map_or(Value::Nil, Value::from),
                ),
            ],
            Self::Open(paths) => vec![
                op("open"),
                (
                    "paths".into(),
                    Value::Array(paths.iter().map(|p| p.as_str().into()).collect()),
                ),
            ],
            Self::Status => vec![op("status")],
            Self::Stop => vec![op("stop")],
        }))
    }

    fn decode(value: &Value) -> io::Result<Self> {
        let map = value
            .as_map()
            .ok_or_else(|| invalid("request is not a map"))?;
        Ok(match field(map, "op").and_then(Value::as_str) {
            Some("open") => {
                let paths = field(map, "paths")
                    .and_then(Value::as_array)
                    .ok_or_else(|| invalid("open without paths"))?
                    .iter()
                    .map(|v| {
                        v.as_str()
                            .filter(|s| Path::new(s).is_absolute() && !s.contains('\0'))
                            .map(str::to_owned)
                            .ok_or_else(|| invalid("expected absolute file path"))
                    })
                    .collect::<io::Result<Vec<_>>>()?;
                Self::Open(paths)
            }
            Some("launch") => {
                let cwd = field(map, "cwd")
                    .and_then(Value::as_str)
                    .ok_or_else(|| invalid("launch without cwd"))?;
                let args = field(map, "args")
                    .and_then(Value::as_array)
                    .ok_or_else(|| invalid("launch without args"))?
                    .iter()
                    .map(|a| a.as_str().map(str::to_owned))
                    .collect::<Option<Vec<_>>>()
                    .ok_or_else(|| invalid("launch args must be strings"))?;
                Self::Launch {
                    cwd: cwd.into(),
                    args,
                    wait: field(map, "wait").and_then(Value::as_bool).unwrap_or(false),
                    launcher_ipc_ms: field(map, "launcher_ipc_ms").and_then(Value::as_f64),
                }
            }
            Some("status") => Self::Status,
            Some("stop") => Self::Stop,
            _ => return Err(invalid("unknown request")),
        })
    }
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.to_owned())
}

fn write_frame(writer: &mut impl Write, value: &Value) -> io::Result<()> {
    let mut body = Vec::new();
    rmpv::encode::write_value(&mut body, value).map_err(io::Error::other)?;
    if body.len() > MAX_FRAME {
        return Err(invalid("frame too large"));
    }
    let mut frame = Vec::with_capacity(4 + body.len());
    frame.extend_from_slice(&(body.len() as u32).to_le_bytes());
    frame.extend_from_slice(&body);
    writer.write_all(&frame)?;
    writer.flush()
}

fn read_frame(reader: &mut impl Read) -> io::Result<Value> {
    let mut len = [0; 4];
    reader.read_exact(&mut len)?;
    let len = u32::from_le_bytes(len) as usize;
    if len > MAX_FRAME {
        return Err(invalid("frame too large"));
    }
    let mut body = vec![0; len];
    reader.read_exact(&mut body)?;
    let mut slice = body.as_slice();
    let value = rmpv::decode::read_value(&mut slice).map_err(|e| invalid(&e.to_string()))?;
    if !slice.is_empty() {
        return Err(invalid("trailing bytes in frame"));
    }
    Ok(value)
}

// ---- Server -----------------------------------------------------------

/// Listens for clients until [`DaemonServer::shutdown`]. Requests arrive on
/// [`DaemonServer::try_recv`]; `wake` runs after each one is queued.
pub struct DaemonServer {
    path: String,
    requests: Receiver<DaemonRequest>,
    stopping: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

fn create_instance(path: &HSTRING, first: bool) -> io::Result<File> {
    let flags = PIPE_ACCESS_DUPLEX
        | if first {
            FILE_FLAG_FIRST_PIPE_INSTANCE
        } else {
            0
        };
    // SAFETY: `path` is a live NUL-terminated wide string; no security
    // attributes (the default DACL limits access to this user, SYSTEM and
    // administrators).
    let handle = unsafe {
        CreateNamedPipeW(
            path.as_ptr(),
            flags,
            PIPE_TYPE_BYTE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            PIPE_UNLIMITED_INSTANCES,
            BUFFER_SIZE,
            BUFFER_SIZE,
            0,
            std::ptr::null(),
        )
    };
    if handle as isize == -1 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: a fresh handle that nothing else owns.
    Ok(unsafe { File::from_raw_handle(handle) })
}

impl DaemonServer {
    /// Own `path` exclusively: fails if another process already serves it.
    pub fn bind(path: &str, wake: impl Fn() + Send + Sync + 'static) -> io::Result<Self> {
        let wide = HSTRING::from(path);
        let first = create_instance(&wide, true).map_err(|e| {
            if e.raw_os_error() == Some(ERROR_ACCESS_DENIED) {
                io::Error::new(
                    io::ErrorKind::AddrInUse,
                    format!("{path} is already in use (is a Resident Host running?)"),
                )
            } else {
                io::Error::new(e.kind(), format!("{path}: {e}"))
            }
        })?;
        let (tx, requests) = mpsc::channel();
        let stopping = Arc::new(AtomicBool::new(false));
        let stop = stopping.clone();
        let wake: Arc<dyn Fn() + Send + Sync> = Arc::new(wake);
        let thread = thread::Builder::new()
            .name("vima-daemon-pipe".into())
            .spawn(move || accept_loop(wide, first, tx, stop, wake))?;
        Ok(Self {
            path: path.to_owned(),
            requests,
            stopping,
            thread: Some(thread),
        })
    }

    pub fn try_recv(&self) -> Option<DaemonRequest> {
        self.requests.try_recv().ok()
    }

    pub fn shutdown(mut self) {
        self.stop();
    }

    fn stop(&mut self) {
        self.stopping.store(true, Ordering::Release);
        // Unblock ConnectNamedPipe with a throwaway connection.
        let poked = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&self.path)
            .is_ok();
        if let Some(thread) = self.thread.take()
            && poked
        {
            let _ = thread.join();
        }
    }
}

impl Drop for DaemonServer {
    fn drop(&mut self) {
        self.stop();
    }
}

fn accept_loop(
    path: HSTRING,
    mut pipe: File,
    tx: Sender<DaemonRequest>,
    stopping: Arc<AtomicBool>,
    wake: Arc<dyn Fn() + Send + Sync>,
) {
    loop {
        // SAFETY: `pipe` owns a server instance handle.
        let connected = unsafe { ConnectNamedPipe(pipe.as_raw_handle(), std::ptr::null_mut()) }
            != 0
            || io::Error::last_os_error().raw_os_error() == Some(ERROR_PIPE_CONNECTED);
        if stopping.load(Ordering::Acquire) {
            return;
        }
        // Listen again before serving, so clients rarely see a busy pipe.
        let next = match create_instance(&path, false) {
            Ok(next) => next,
            Err(e) => {
                log::error!("Resident Host pipe: {e}");
                return;
            }
        };
        let client = std::mem::replace(&mut pipe, next);
        if !connected {
            continue;
        }
        let tx = tx.clone();
        let wake = wake.clone();
        let _ = thread::Builder::new()
            .name("vima-daemon-client".into())
            .spawn(move || serve(client, &tx, &*wake));
    }
}

fn serve(mut pipe: File, tx: &Sender<DaemonRequest>, wake: &(dyn Fn() + Send + Sync)) {
    let received_at = Instant::now();
    if let Err(e) = serve_request(&mut pipe, received_at, tx, wake) {
        log::warn!("Resident Host client: {e}");
        let _ = write_frame(&mut pipe, &DaemonResponse::Error(e.to_string()).encode());
    }
    let _ = pipe.sync_all(); // FlushFileBuffers: let the client read everything
    // SAFETY: `pipe` owns a connected server instance.
    unsafe {
        DisconnectNamedPipe(pipe.as_raw_handle());
    }
}

fn serve_request(
    pipe: &mut File,
    received_at: Instant,
    tx: &Sender<DaemonRequest>,
    wake: &(dyn Fn() + Send + Sync),
) -> io::Result<()> {
    let request = WireRequest::decode(&read_frame(pipe)?)?;
    let (reply, replies) = mpsc::sync_channel(4);
    let wait = matches!(request, WireRequest::Launch { wait: true, .. });
    let request = match request {
        WireRequest::Launch {
            cwd,
            args,
            wait,
            launcher_ipc_ms,
        } => DaemonRequest::Launch {
            received_at,
            cwd,
            args,
            wait,
            launcher_ipc_ms,
            reply,
        },
        WireRequest::Open(paths) => DaemonRequest::Open { paths, reply },
        WireRequest::Status => DaemonRequest::Status { reply },
        WireRequest::Stop => DaemonRequest::Stop { reply },
    };
    tx.send(request)
        .map_err(|_| io::Error::other("the Resident Host is stopping"))?;
    wake();
    loop {
        let response = replies
            .recv()
            .map_err(|_| io::Error::other("the Resident Host closed the session"))?;
        write_frame(pipe, &response.encode())?;
        if response.is_final(wait) {
            return Ok(());
        }
    }
}

// ---- Client -----------------------------------------------------------

/// Open the host's pipe. `Ok(None)` when no host listens on it.
fn open(path: &str) -> io::Result<Option<File>> {
    let start = Instant::now();
    loop {
        match OpenOptions::new().read(true).write(true).open(path) {
            Ok(file) => return Ok(Some(file)),
            Err(e) if e.raw_os_error() == Some(ERROR_FILE_NOT_FOUND) => return Ok(None),
            Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY) => {
                let left = BUSY_RETRY.saturating_sub(start.elapsed());
                if left.is_zero() {
                    return Err(e);
                }
                let wide = HSTRING::from(path);
                // SAFETY: `wide` is NUL-terminated and outlives the call.
                unsafe {
                    WaitNamedPipeW(wide.as_ptr(), left.as_millis().clamp(1, 50) as u32);
                }
            }
            Err(e) => return Err(e),
        }
    }
}

/// True while any instance of `path` exists. Never connects to it.
pub fn pipe_exists(path: &str) -> bool {
    let wide = HSTRING::from(path);
    // SAFETY: `wide` is NUL-terminated and outlives the call.
    let available = unsafe { WaitNamedPipeW(wide.as_ptr(), 1) } != 0;
    available || io::Error::last_os_error().raw_os_error() != Some(ERROR_FILE_NOT_FOUND)
}

fn request(path: &str, request: &WireRequest) -> io::Result<Option<File>> {
    let Some(mut pipe) = open(path)? else {
        return Ok(None);
    };
    write_frame(&mut pipe, &request.encode()?)?;
    Ok(Some(pipe))
}

fn response(pipe: &mut File) -> io::Result<DaemonResponse> {
    DaemonResponse::decode(&read_frame(pipe)?)
}

/// How a launch through the Resident Host ended.
#[derive(Debug, PartialEq)]
pub enum LaunchOutcome {
    /// The host opened the session; the client does not wait.
    Launched,
    Exited {
        timings: Option<String>,
        reason: Option<String>,
    },
}

/// Ask the host at `path` to open a session for these arguments. `Ok(None)`
/// when no host listens there, or when an argument cannot be forwarded, so
/// the caller starts normally.
pub fn try_launch(
    path: &str,
    cwd: &Path,
    raw_args: &[OsString],
    wait: bool,
    launcher_ipc_ms: Option<f64>,
) -> io::Result<Option<LaunchOutcome>> {
    let Some(args) = raw_args
        .iter()
        .map(|a| a.to_str().map(str::to_owned))
        .collect::<Option<Vec<_>>>()
    else {
        log::warn!("Non-UTF-8 arguments; starting without the Resident Host");
        return Ok(None);
    };
    if cwd.to_str().is_none() {
        log::warn!("Non-UTF-8 working directory; starting without the Resident Host");
        return Ok(None);
    }
    let launch = WireRequest::Launch {
        cwd: cwd.to_owned(),
        args,
        wait,
        launcher_ipc_ms,
    };
    let Some(mut pipe) = open(path)? else {
        return Ok(None);
    };
    // Before the request, so the host's new window can take the foreground.
    allow_foreground(&pipe);
    write_frame(&mut pipe, &launch.encode()?)?;
    loop {
        match response(&mut pipe)? {
            DaemonResponse::Launched if wait => continue,
            DaemonResponse::Launched => return Ok(Some(LaunchOutcome::Launched)),
            DaemonResponse::Exited { timings, reason } => {
                return Ok(Some(LaunchOutcome::Exited { timings, reason }));
            }
            DaemonResponse::Error(message) => return Err(io::Error::other(message)),
            other => return Err(io::Error::other(format!("unexpected reply {other:?}"))),
        }
    }
}

/// Let the host bring its new window to the foreground: this client was
/// started by the user and may pass that right on.
fn allow_foreground(pipe: &File) {
    let mut pid = 0;
    // SAFETY: `pipe` is a connected client handle; `pid` is writable.
    if unsafe { GetNamedPipeServerProcessId(pipe.as_raw_handle(), &mut pid) } != 0
        && let Err(e) = unsafe { AllowSetForegroundWindow(pid) }
    {
        log::debug!("AllowSetForegroundWindow({pid}): {e}");
    }
}

/// Return false only if the owner exited before the request was sent.
pub fn try_open(path: &str, paths: Vec<String>) -> io::Result<bool> {
    let Some(mut pipe) = open(path)? else {
        return Ok(false);
    };
    allow_foreground(&pipe);
    write_frame(&mut pipe, &WireRequest::Open(paths).encode()?)?;
    match response(&mut pipe)? {
        DaemonResponse::Launched => Ok(true),
        DaemonResponse::Error(message) => Err(io::Error::other(message)),
        other => Err(io::Error::other(format!("unexpected reply {other:?}"))),
    }
}

/// `Ok(None)` when no host listens on `path`.
pub fn request_status(path: &str) -> io::Result<Option<DaemonStatus>> {
    let Some(mut pipe) = request(path, &WireRequest::Status)? else {
        return Ok(None);
    };
    match response(&mut pipe)? {
        DaemonResponse::Status(status) => Ok(Some(status)),
        DaemonResponse::Error(message) => Err(io::Error::other(message)),
        other => Err(io::Error::other(format!("unexpected reply {other:?}"))),
    }
}

/// `Ok(false)` when no host listens on `path`.
pub fn request_stop(path: &str) -> io::Result<bool> {
    let Some(mut pipe) = request(path, &WireRequest::Stop)? else {
        return Ok(false);
    };
    match response(&mut pipe)? {
        DaemonResponse::Stopping => Ok(true),
        DaemonResponse::Error(message) => Err(io::Error::other(message)),
        other => Err(io::Error::other(format!("unexpected reply {other:?}"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_pipe(tag: &str) -> String {
        pipe_path(Some(
            &format!(
                "vima-test-{tag}-{}-{:?}",
                std::process::id(),
                thread::current().id()
            )
            .replace(['(', ')'], ""),
        ))
        .unwrap()
    }

    #[test]
    fn pipe_names_are_local_and_sanitized() {
        assert_eq!(sanitize("Jane Doe"), "Jane_Doe");
        assert_eq!(sanitize("a..b/c\\d:e"), "a._b_c_d_e");
        assert_eq!(sanitize("ユーザー"), "____");
        assert_eq!(sanitize(""), "user");
        let default = pipe_path(None).unwrap();
        assert!(default.starts_with(r"\\.\pipe\vima-host-"), "{default}");
        assert!(is_valid_local_pipe_addr(&default));
        assert_eq!(pipe_path(Some("bench")).unwrap(), r"\\.\pipe\bench");
        assert_eq!(
            pipe_path(Some("//./pipe/bench")).unwrap(),
            r"\\.\pipe\bench"
        );
        assert_eq!(
            pipe_path(Some(r"\\.\pipe\bench")).unwrap(),
            r"\\.\pipe\bench"
        );
        for bad in [
            "",
            "a/b",
            r"a\b",
            "..",
            "x..y",
            r"\\host\pipe\x",
            "//./pipe/",
        ] {
            assert!(pipe_path(Some(bad)).is_err(), "{bad}");
        }
    }

    #[test]
    fn frames_round_trip_and_reject_oversize() {
        let requests = [
            WireRequest::Launch {
                cwd: r"C:\work dir".into(),
                args: vec!["--clean".into(), "日本語.txt".into()],
                wait: true,
                launcher_ipc_ms: Some(4.5),
            },
            WireRequest::Open(vec![r"C:\a b.txt".into()]),
            WireRequest::Status,
            WireRequest::Stop,
        ];
        for request in requests {
            let mut buf = Vec::new();
            write_frame(&mut buf, &request.encode().unwrap()).unwrap();
            let len = u32::from_le_bytes(buf[..4].try_into().unwrap()) as usize;
            assert_eq!(len, buf.len() - 4);
            let back = WireRequest::decode(&read_frame(&mut buf.as_slice()).unwrap()).unwrap();
            assert_eq!(back, request);
        }
        let responses = [
            DaemonResponse::Launched,
            DaemonResponse::Exited {
                timings: Some("{\"a\":1}".into()),
                reason: None,
            },
            DaemonResponse::Status(DaemonStatus {
                pid: 7,
                sessions: 2,
                uptime_ms: 1.5,
                webview2_sessions: 0,
            }),
            DaemonResponse::Stopping,
            DaemonResponse::Error("boom".into()),
        ];
        for response in responses {
            let mut buf = Vec::new();
            write_frame(&mut buf, &response.encode()).unwrap();
            let back = DaemonResponse::decode(&read_frame(&mut buf.as_slice()).unwrap()).unwrap();
            assert_eq!(back, response);
        }

        let mut huge = ((MAX_FRAME + 1) as u32).to_le_bytes().to_vec();
        huge.extend_from_slice(&[0; 8]);
        assert!(read_frame(&mut huge.as_slice()).is_err());
        assert!(read_frame(&mut [1u8, 0].as_slice()).is_err());
        let mut trailing = 2u32.to_le_bytes().to_vec();
        trailing.extend_from_slice(&[0xc0, 0xc0]);
        assert!(read_frame(&mut trailing.as_slice()).is_err());
        assert!(WireRequest::decode(&Value::from("launch")).is_err());
        assert!(WireRequest::decode(&Value::Map(vec![("op".into(), "launch".into())])).is_err());
    }

    #[test]
    fn missing_host_means_fall_back() {
        let pipe = test_pipe("missing");
        let cwd = env::temp_dir();
        assert!(!pipe_exists(&pipe));
        assert_eq!(try_launch(&pipe, &cwd, &[], false, None).unwrap(), None);
        assert_eq!(request_status(&pipe).unwrap(), None);
        assert!(!request_stop(&pipe).unwrap());
    }

    /// Answers requests on a thread the way the UI thread does.
    fn serve_on_thread(server: DaemonServer, count: usize) -> JoinHandle<DaemonServer> {
        thread::spawn(move || {
            let mut served = 0;
            let deadline = Instant::now() + Duration::from_secs(10);
            while served < count && Instant::now() < deadline {
                let Some(request) = server.try_recv() else {
                    thread::sleep(Duration::from_millis(1));
                    continue;
                };
                served += 1;
                match request {
                    DaemonRequest::Launch {
                        cwd,
                        args,
                        wait,
                        launcher_ipc_ms,
                        reply,
                        ..
                    } => {
                        reply.send(DaemonResponse::Launched).unwrap();
                        if wait {
                            reply
                                .send(DaemonResponse::Exited {
                                    timings: Some(format!(
                                        "{}|{}|{:?}",
                                        cwd.display(),
                                        args.join(","),
                                        launcher_ipc_ms
                                    )),
                                    reason: None,
                                })
                                .unwrap();
                        }
                    }
                    DaemonRequest::Open { .. } => panic!("unexpected open"),
                    DaemonRequest::Status { reply } => {
                        reply
                            .send(DaemonResponse::Status(DaemonStatus {
                                pid: 1,
                                sessions: 3,
                                uptime_ms: 2.0,
                                webview2_sessions: 0,
                            }))
                            .unwrap();
                    }
                    DaemonRequest::Stop { reply } => {
                        reply.send(DaemonResponse::Stopping).unwrap();
                    }
                }
            }
            server
        })
    }

    #[test]
    fn single_instance_forwards_only_absolute_paths() {
        let pipe = test_pipe("single");
        assert!(!try_open(&pipe, vec![]).unwrap());
        let (tx, rx) = mpsc::channel();
        let server = DaemonServer::bind(&pipe, move || {
            tx.send(()).unwrap();
        })
        .unwrap();
        let files = vec![
            r"C:\a b\日本 # %.txt".to_owned(),
            r"D:\other.txt".to_owned(),
        ];
        let expected = files.clone();
        let client = thread::spawn(move || try_open(&pipe, files));
        rx.recv_timeout(Duration::from_secs(5)).unwrap();
        let Some(DaemonRequest::Open { paths, reply }) = server.try_recv() else {
            panic!("expected open")
        };
        assert_eq!(paths, expected);
        reply.send(DaemonResponse::Launched).unwrap();
        assert!(client.join().unwrap().unwrap());
        let relative = WireRequest::Open(vec!["relative".into()]).encode().unwrap();
        assert!(WireRequest::decode(&relative).is_err());
    }

    #[test]
    fn server_round_trips_requests_and_owns_its_pipe() {
        let pipe = test_pipe("ipc");
        let wakes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = wakes.clone();
        let server = DaemonServer::bind(&pipe, move || {
            counter.fetch_add(1, Ordering::SeqCst);
        })
        .unwrap();
        let duplicate = DaemonServer::bind(&pipe, || {}).err().unwrap();
        assert_eq!(duplicate.kind(), io::ErrorKind::AddrInUse);

        let worker = serve_on_thread(server, 4);
        let cwd = env::temp_dir();
        let args = [OsString::from("--clean"), OsString::from("a b.txt")];
        assert_eq!(
            try_launch(&pipe, &cwd, &args, false, None).unwrap(),
            Some(LaunchOutcome::Launched)
        );
        let Some(LaunchOutcome::Exited {
            timings: Some(echo),
            reason: None,
        }) = try_launch(&pipe, &cwd, &args, true, Some(3.0)).unwrap()
        else {
            panic!("expected an exit report");
        };
        assert_eq!(echo, format!("{}|--clean,a b.txt|Some(3.0)", cwd.display()));
        let status = request_status(&pipe).unwrap().unwrap();
        assert_eq!(status.sessions, 3);
        assert!(status.to_json_line(&pipe).contains("\"sessions\":3"));
        assert!(request_stop(&pipe).unwrap());
        let server = worker.join().unwrap();
        assert_eq!(wakes.load(Ordering::SeqCst), 4);

        assert!(pipe_exists(&pipe));
        server.shutdown();
        // The pipe is gone once the server shuts down.
        assert!(!pipe_exists(&pipe));
        assert_eq!(request_status(&pipe).unwrap(), None);
    }

    #[test]
    fn dropped_reply_reports_an_error() {
        let pipe = test_pipe("dropped");
        let server = DaemonServer::bind(&pipe, || {}).unwrap();
        let worker = thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(10);
            while Instant::now() < deadline {
                if let Some(request) = server.try_recv() {
                    drop(request);
                    break;
                }
                thread::sleep(Duration::from_millis(1));
            }
            server
        });
        let error = request_status(&pipe).unwrap_err();
        assert!(error.to_string().contains("closed"), "{error}");
        worker.join().unwrap().shutdown();
    }
}
