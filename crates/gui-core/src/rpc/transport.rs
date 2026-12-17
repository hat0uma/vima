#[cfg(windows)]
use std::ffi::OsStr;
use std::ffi::OsString;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::thread;
use std::time::Duration;

use crate::config::{CliArgs, ConnectionTarget};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TransportInfo {
    pub is_local: bool,
    pub target_id: String,
    pub supports_restart: bool,
}

pub struct RpcStream {
    pub reader: Box<dyn Read + Send>,
    pub writer: Box<dyn Write + Send>,
    pub child: Option<ChildGuard>,
    pub info: TransportInfo,
    pub(crate) socket: Option<TcpStream>,
    pub(crate) stopped: Arc<AtomicBool>,
}

impl RpcStream {
    /// Undo the startup boost of a spawned local Neovim (see [`ChildGuard`]).
    /// Returns whether this call restored it; later calls do nothing.
    pub fn restore_normal_priority(&self) -> bool {
        self.child
            .as_ref()
            .is_some_and(ChildGuard::restore_normal_priority)
    }

    pub fn new(
        reader: impl Read + Send + 'static,
        writer: impl Write + Send + 'static,
        info: TransportInfo,
    ) -> Self {
        Self {
            reader: Box::new(reader),
            writer: Box::new(writer),
            child: None,
            info,
            socket: None,
            stopped: Arc::default(),
        }
    }
}

/// Owns a spawned Neovim. A local `nvim --embed` starts in
/// `ABOVE_NORMAL_PRIORITY_CLASS` with EcoQoS disabled so its startup is
/// scheduled on P-cores; [`Self::restore_normal_priority`] puts it back to
/// normal (the session does so at its first `flush`), so `:terminal` jobs,
/// LSP servers and everything after startup run at normal priority.
pub struct ChildGuard {
    child: Option<Child>,
    boosted: AtomicBool,
    _stderr: thread::JoinHandle<()>,
}

impl ChildGuard {
    /// Idempotent: only the first call after a boosted spawn does anything.
    /// The process handle stays valid because `self` owns the `Child` until
    /// `Drop`, which needs `&mut self`.
    pub fn restore_normal_priority(&self) -> bool {
        if !self.boosted.swap(false, Ordering::AcqRel) {
            return false;
        }
        #[cfg(windows)]
        if let Some(child) = &self.child {
            use std::os::windows::io::AsRawHandle;
            priority::restore(child.as_raw_handle());
        }
        true
    }
}

/// Raw kernel32 calls for the temporary startup boost of a local Neovim.
#[cfg(windows)]
mod priority {
    use std::ffi::c_void;
    use std::os::windows::io::RawHandle;

    pub const ABOVE_NORMAL_PRIORITY_CLASS: u32 = 0x0000_8000;
    pub const NORMAL_PRIORITY_CLASS: u32 = 0x0000_0020;
    const PROCESS_POWER_THROTTLING: i32 = 4; // ProcessPowerThrottling
    const EXECUTION_SPEED: u32 = 1; // PROCESS_POWER_THROTTLING_EXECUTION_SPEED

    #[repr(C)]
    #[derive(Default)]
    pub struct PowerThrottling {
        pub version: u32,
        pub control_mask: u32,
        pub state_mask: u32,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn SetPriorityClass(process: RawHandle, class: u32) -> i32;
        fn SetProcessInformation(
            process: RawHandle,
            class: i32,
            info: *const c_void,
            size: u32,
        ) -> i32;
        #[cfg(test)]
        fn GetPriorityClass(process: RawHandle) -> u32;
        #[cfg(test)]
        fn GetProcessInformation(
            process: RawHandle,
            class: i32,
            info: *mut c_void,
            size: u32,
        ) -> i32;
    }

    /// `true` opts the process out of EcoQoS (control the execution speed
    /// bit, leave it unthrottled); `false` hands the decision back to the
    /// system. Best effort: older Windows rejects the class.
    pub fn set_eco_qos_disabled(process: RawHandle, disabled: bool) -> bool {
        let state = PowerThrottling {
            version: 1,
            control_mask: if disabled { EXECUTION_SPEED } else { 0 },
            state_mask: 0,
        };
        // SAFETY: `process` is a live process handle owned by the caller and
        // `state` is a valid PROCESS_POWER_THROTTLING_STATE for the call.
        unsafe {
            SetProcessInformation(
                process,
                PROCESS_POWER_THROTTLING,
                (&raw const state).cast(),
                size_of::<PowerThrottling>() as u32,
            ) != 0
        }
    }

    pub fn restore(process: RawHandle) {
        // SAFETY: `process` is a live process handle owned by the caller.
        // Failure (the process already exited) is harmless.
        unsafe {
            SetPriorityClass(process, NORMAL_PRIORITY_CLASS);
        }
        set_eco_qos_disabled(process, false);
    }

    #[cfg(test)]
    pub fn priority_class(process: RawHandle) -> u32 {
        // SAFETY: `process` is a live process handle owned by the caller.
        unsafe { GetPriorityClass(process) }
    }

    /// `None` when this Windows cannot report the state.
    #[cfg(test)]
    pub fn power_throttling(process: RawHandle) -> Option<PowerThrottling> {
        let mut state = PowerThrottling {
            version: 1,
            ..Default::default()
        };
        // SAFETY: as above; `state` is writable for the duration of the call.
        (unsafe {
            GetProcessInformation(
                process,
                PROCESS_POWER_THROTTLING,
                (&raw mut state).cast(),
                size_of::<PowerThrottling>() as u32,
            )
        } != 0)
            .then_some(state)
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        // Give Neovim time to finish a normal exit after closing stdin. Never
        // wait for the child or inherited stderr handles on the session thread.
        if let Some(mut child) = self.child.take() {
            thread::spawn(move || {
                for _ in 0..50 {
                    if let Ok(Some(_)) = child.try_wait() {
                        return;
                    }
                    thread::sleep(Duration::from_millis(20));
                }
                let _ = child.kill();
                let _ = child.wait();
            });
        }
    }
}

/// `local_nvim`: a local `nvim --embed`, not `wsl.exe` or `ssh` merely
/// relaying a remote Neovim. It starts in `ABOVE_NORMAL_PRIORITY_CLASS` with
/// EcoQoS disabled until [`ChildGuard::restore_normal_priority`], and on
/// Windows talks over overlapped pipes (see [`overlapped_pipe`]).
fn spawn(mut command: Command, info: TransportInfo, local_nvim: bool) -> io::Result<RpcStream> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let priority = if local_nvim {
            priority::ABOVE_NORMAL_PRIORITY_CLASS
        } else {
            0
        };
        command.creation_flags(CREATE_NO_WINDOW | priority);
    }
    let rpc_pipes = rpc_pipes(&mut command, local_nvim)?;
    let mut child = command.stderr(Stdio::piped()).spawn()?;
    // Close our copies of the child's pipe ends, so its exit reads as EOF.
    drop(command);
    #[cfg(windows)]
    if local_nvim {
        use std::os::windows::io::AsRawHandle;
        if !priority::set_eco_qos_disabled(child.as_raw_handle(), true) {
            log::debug!("EcoQoS opt-out for Neovim: {}", io::Error::last_os_error());
        }
    }
    let mut stream = match rpc_pipes {
        Some((reader, writer)) => RpcStream::new(reader, writer, info),
        None => RpcStream::new(
            child.stdout.take().unwrap(),
            child.stdin.take().unwrap(),
            info,
        ),
    };
    let stderr = child.stderr.take().unwrap();
    let drain = thread::spawn(move || {
        for bytes in BufReader::new(stderr).split(b'\n').map_while(Result::ok) {
            log::debug!("nvim stderr: {}", String::from_utf8_lossy(&bytes));
        }
    });
    stream.child = Some(ChildGuard {
        child: Some(child),
        boosted: AtomicBool::new(local_nvim && cfg!(windows)),
        _stderr: drain,
    });
    Ok(stream)
}

/// Give `command` its stdin/stdout. A local Neovim on Windows gets
/// [`overlapped_pipe`]s and our `(reader, writer)` ends come back; otherwise
/// the usual `Stdio::piped()`, taken from the `Child` after spawning.
fn rpc_pipes(
    command: &mut Command,
    local_nvim: bool,
) -> io::Result<Option<(std::fs::File, std::fs::File)>> {
    #[cfg(windows)]
    if local_nvim {
        let (writer, child_stdin) = overlapped_pipe::pair(true)?;
        let (reader, child_stdout) = overlapped_pipe::pair(false)?;
        command.stdin(child_stdin).stdout(child_stdout);
        return Ok(Some((reader, writer)));
    }
    #[cfg(not(windows))]
    let _ = local_nvim;
    command.stdin(Stdio::piped()).stdout(Stdio::piped());
    Ok(None)
}

/// The stdin/stdout pipes of a local `nvim --embed`, overlapped on Neovim's
/// side. On a synchronous pipe libuv keeps one write in flight and starts the
/// next only from Neovim's event loop, which barely runs while startup Lua
/// does: a reply split into many writes (`nvim_get_api_info`, ~32 KiB) then
/// held every redraw queued behind it back until `VeryLazy` had finished.
/// Overlapped pipes let libuv queue all writes at once. Our ends stay
/// synchronous for the blocking reader and writer threads.
#[cfg(windows)]
mod overlapped_pipe {
    use std::ffi::c_void;
    use std::fs::File;
    use std::io;
    use std::os::windows::io::{FromRawHandle, OwnedHandle, RawHandle};
    use std::ptr::{null, null_mut};
    use std::sync::atomic::{AtomicU64, Ordering};

    const PIPE_ACCESS_INBOUND: u32 = 0x0000_0001;
    const PIPE_ACCESS_OUTBOUND: u32 = 0x0000_0002;
    const FILE_FLAG_FIRST_PIPE_INSTANCE: u32 = 0x0008_0000;
    const FILE_FLAG_OVERLAPPED: u32 = 0x4000_0000;
    // PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT are all zero.
    const PIPE_REJECT_REMOTE_CLIENTS: u32 = 0x0000_0008;
    const GENERIC_READ: u32 = 0x8000_0000;
    const GENERIC_WRITE: u32 = 0x4000_0000;
    const OPEN_EXISTING: u32 = 3;
    const BUFFER_SIZE: u32 = 64 * 1024;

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
        fn CreateFileW(
            name: *const u16,
            access: u32,
            share_mode: u32,
            security_attributes: *const c_void,
            creation_disposition: u32,
            flags: u32,
            template: RawHandle,
        ) -> RawHandle;
    }

    fn invalid(handle: RawHandle) -> bool {
        handle as isize == -1
    }

    /// `(our end, the child's end)`; the child reads if `child_reads`.
    /// `Command` makes the child's end inheritable when it spawns.
    pub fn pair(child_reads: bool) -> io::Result<(File, OwnedHandle)> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let name = format!(
            r"\\.\pipe\vima-nvim-{}-{}-{nonce:x}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed),
        );
        let wide: Vec<u16> = name.encode_utf16().chain([0]).collect();
        let (ours, theirs) = if child_reads {
            (PIPE_ACCESS_OUTBOUND, GENERIC_READ)
        } else {
            (PIPE_ACCESS_INBOUND, GENERIC_WRITE)
        };
        // SAFETY: `wide` is NUL-terminated and outlives the call; null
        // security attributes give default, non-inheritable handles. The
        // first-instance flag fails if another process already owns the name.
        let server = unsafe {
            CreateNamedPipeW(
                wide.as_ptr(),
                ours | FILE_FLAG_FIRST_PIPE_INSTANCE,
                PIPE_REJECT_REMOTE_CLIENTS,
                1,
                BUFFER_SIZE,
                BUFFER_SIZE,
                0,
                null(),
            )
        };
        if invalid(server) {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: a valid handle we own from here on.
        let server = unsafe { File::from_raw_handle(server) };
        // SAFETY: as above; the only instance accepts this one client.
        let client = unsafe {
            CreateFileW(
                wide.as_ptr(),
                theirs,
                0,
                null(),
                OPEN_EXISTING,
                FILE_FLAG_OVERLAPPED,
                null_mut(),
            )
        };
        if invalid(client) {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: a valid handle we own from here on.
        Ok((server, unsafe { OwnedHandle::from_raw_handle(client) }))
    }
}

fn pipe_name(addr: &str) -> Option<&str> {
    addr.strip_prefix(r"\\.\pipe\")
        .or_else(|| addr.strip_prefix("//./pipe/"))
}

pub fn is_valid_local_pipe_addr(addr: &str) -> bool {
    pipe_name(addr).is_some_and(|name| {
        !name.is_empty()
            && name != "."
            && !name.contains("..")
            && !name.contains(['/', '\\', '\0', ':'])
    })
}

// Windows serializes synchronous I/O across duplicate file handles. Never
// issue a blocking read on an empty pipe: it would also block the RPC writer.
#[cfg(windows)]
struct PipeReader(std::fs::File, Arc<AtomicBool>);

#[cfg(windows)]
impl Read for PipeReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        use std::os::windows::io::{AsRawHandle, RawHandle};
        use std::ptr::null_mut;
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn PeekNamedPipe(
                pipe: RawHandle,
                buffer: *mut u8,
                len: u32,
                read: *mut u32,
                available: *mut u32,
                left: *mut u32,
            ) -> i32;
        }
        while !self.1.load(Ordering::Acquire) && !buf.is_empty() {
            let mut available = 0;
            // SAFETY: self owns the live handle, available is writable for the
            // duration of the call and no bytes or optional outputs are requested.
            if unsafe {
                PeekNamedPipe(
                    self.0.as_raw_handle(),
                    null_mut(),
                    0,
                    null_mut(),
                    &mut available,
                    null_mut(),
                )
            } == 0
            {
                let e = io::Error::last_os_error();
                return if e.kind() == io::ErrorKind::BrokenPipe {
                    Ok(0)
                } else {
                    Err(e)
                };
            }
            if available > 0 {
                return self.0.read(buf);
            }
            thread::sleep(Duration::from_millis(1));
        }
        Ok(0)
    }
}

pub fn connect_named_pipe(addr: &str, timeout: Duration) -> io::Result<RpcStream> {
    if !is_valid_local_pipe_addr(addr) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "expected a local Neovim pipe name",
        ));
    }
    #[cfg(not(windows))]
    {
        let _ = timeout;
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "Windows named pipes require Windows",
        ))
    }
    #[cfg(windows)]
    {
        let path = addr.replace('/', "\\");
        let start = std::time::Instant::now();
        loop {
            match std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(&path)
            {
                Ok(file) => {
                    let stopped = Arc::default();
                    let mut stream = RpcStream::new(
                        PipeReader(file.try_clone()?, Arc::clone(&stopped)),
                        file,
                        TransportInfo {
                            is_local: true,
                            target_id: path,
                            supports_restart: true,
                        },
                    );
                    stream.stopped = stopped;
                    return Ok(stream);
                }
                Err(e) if e.raw_os_error() == Some(231) || e.kind() == io::ErrorKind::NotFound => {
                    let remaining = timeout.saturating_sub(start.elapsed());
                    if remaining.is_zero() {
                        return Err(io::Error::new(
                            io::ErrorKind::TimedOut,
                            format!("{path}: {e}"),
                        ));
                    }
                    thread::sleep(remaining.min(Duration::from_millis(10)));
                }
                Err(e) => return Err(e),
            }
        }
    }
}

struct SocketReader(TcpStream, Arc<AtomicBool>);

impl Read for SocketReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        while !self.1.load(Ordering::Acquire) {
            match self.0.read(buf) {
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                    ) =>
                {
                    continue;
                }
                result => return result,
            }
        }
        Ok(0)
    }
}

fn address(addr: &str) -> io::Result<RpcStream> {
    if pipe_name(addr).is_some() {
        return connect_named_pipe(addr, Duration::from_secs(2));
    }
    let socket = TcpStream::connect(addr)?;
    socket.set_nodelay(true)?;
    // Windows shutdown() need not interrupt a read already in progress.
    #[cfg(windows)]
    socket.set_read_timeout(Some(Duration::from_millis(250)))?;
    let stopped = Arc::default();
    let mut stream = RpcStream::new(
        SocketReader(socket.try_clone()?, Arc::clone(&stopped)),
        socket.try_clone()?,
        TransportInfo {
            is_local: false,
            target_id: addr.to_owned(),
            supports_restart: false,
        },
    );
    stream.socket = Some(socket);
    stream.stopped = stopped;
    Ok(stream)
}

// OpenSSH passes the remote command through a shell, even for separate argv entries.
fn remote_arg(arg: &str) -> String {
    format!("'{}'", arg.replace('\'', "'\\''"))
}

fn runtime_command(path: &Path) -> Result<String, String> {
    let path = path.to_str().ok_or("runtime path must be UTF-8")?;
    if path.contains(['\r', '\n']) {
        return Err("newline in runtime path".into());
    }
    #[cfg(windows)]
    let path = path.replace('\\', "/");
    let mut command = String::from("set rtp+=");
    for ch in path.chars() {
        match ch {
            ',' => command.push_str(r"\\,"),
            ' ' | '\t' | '"' | '|' | '\\' | '$' => {
                command.push('\\');
                command.push(ch);
            }
            _ => command.push(ch),
        }
    }
    Ok(command)
}

/// Connect to `target`, spawning Neovim unless it is an address. `cwd`, when
/// given, is the working directory of a local Neovim (remote targets ignore
/// it).
pub fn connect(
    target: &ConnectionTarget,
    launch: Option<(OsString, Vec<OsString>)>,
    runtime_lua_dir: Option<&Path>,
    cwd: Option<&Path>,
) -> Result<RpcStream, String> {
    if let ConnectionTarget::Address(addr) = target {
        return address(addr).map_err(|e| format!("{addr}: {e}"));
    }
    let (command, info) = launch_command(target, launch, runtime_lua_dir, cwd)?;
    let program = command.get_program().to_string_lossy().into_owned();
    // Only `ConnectionTarget::Local` is spawned with `is_local`.
    let local_nvim = info.is_local;
    spawn(command, info, local_nvim).map_err(|e| format!("launching {program}: {e}"))
}

/// Skip the extra Scoop process only for a plain executable redirect.
#[cfg(windows)]
fn resolve_windows_shim(bin: &OsStr) -> OsString {
    let mut exe = Path::new(bin).to_owned();
    if let Some(ext) = exe.extension() {
        if !ext.eq_ignore_ascii_case("exe") {
            return bin.to_owned();
        }
    } else {
        exe.set_extension("exe");
    }
    if exe.parent() == Some(Path::new("")) {
        let path = std::env::var_os("PATH").unwrap_or_default();
        let Some(found) = std::env::split_paths(&path)
            .filter(|dir| !dir.as_os_str().is_empty())
            .map(|dir| dir.join(&exe))
            .find(|candidate| candidate.is_file())
        else {
            return bin.to_owned();
        };
        exe = found;
    } else if !exe.is_file() {
        return bin.to_owned();
    }

    let Ok(shim) = std::fs::read_to_string(exe.with_extension("shim")) else {
        return bin.to_owned();
    };
    let mut target = None;
    for line in shim.trim_start_matches('\u{feff}').lines() {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let value = value.trim();
        let value = value
            .strip_prefix('"')
            .and_then(|v| v.strip_suffix('"'))
            .unwrap_or(value);
        if key.trim().eq_ignore_ascii_case("args") && !value.is_empty() {
            return bin.to_owned();
        }
        if key.trim().eq_ignore_ascii_case("path") {
            target = Some(Path::new(value));
        }
    }
    let Some(target) = target.filter(|path| path.is_file()) else {
        return bin.to_owned();
    };
    // Resolve Scoop's "current" junction once instead of making Neovim
    // traverse it for every file under its runtime directory. Keep a normal
    // drive path for Neovim, which converts backslashes to forward slashes.
    if let Ok(resolved) = target.canonicalize()
        && let Some(path) = resolved.to_str().and_then(|s| s.strip_prefix(r"\\?\"))
        && Path::new(path).is_absolute()
    {
        return path.into();
    }
    target.as_os_str().to_owned()
}

/// Neovim on Windows starts measurably faster with `LC_ALL=C`. Only when the
/// user has no `LC_ALL` of their own; `VIMA_LC_ALL_INJECTED` tells the Lua
/// SDK (`vima._attach`) to remove both again so terminals, `:!` commands and
/// a later `:restart` see the user's environment.
fn inject_c_locale(cmd: &mut Command) {
    #[cfg(windows)]
    if std::env::var_os("LC_ALL").is_none() {
        cmd.env("LC_ALL", "C");
        cmd.env("VIMA_LC_ALL_INJECTED", "1");
    }
    #[cfg(not(windows))]
    let _ = cmd;
}

fn launch_command(
    target: &ConnectionTarget,
    launch: Option<(OsString, Vec<OsString>)>,
    runtime_lua_dir: Option<&Path>,
    cwd: Option<&Path>,
) -> Result<(Command, TransportInfo), String> {
    let (bin, args) = launch
        .or_else(|| CliArgs::default().nvim_launch(target))
        .ok_or("missing Neovim executable")?;
    let (command, target_id, is_local) = match target {
        ConnectionTarget::Local { .. } => {
            #[cfg(windows)]
            let bin = resolve_windows_shim(&bin);
            let mut cmd = Command::new(bin);
            if let Some(dir) = cwd {
                cmd.current_dir(dir);
            }
            inject_c_locale(&mut cmd);
            cmd.arg("--embed");
            if let Some(dir) = runtime_lua_dir.filter(|p| p.is_dir()) {
                cmd.arg("--cmd").arg(runtime_command(dir)?);
            }
            cmd.args(args);
            (cmd, "local".into(), true)
        }
        ConnectionTarget::Wsl { distro, .. } => {
            let mut cmd = Command::new("wsl.exe");
            if let Some(distro) = distro {
                cmd.arg("-d").arg(distro);
            }
            cmd.arg("--").arg(bin).arg("--embed").args(args);
            (
                cmd,
                format!("wsl:{}", distro.as_deref().unwrap_or_default()),
                false,
            )
        }
        ConnectionTarget::Ssh { host, port, .. } => {
            let mut cmd = Command::new("ssh");
            cmd.arg("-T");
            if let Some(port) = port {
                cmd.arg("-p").arg(port.to_string());
            }
            cmd.arg("--").arg(host);
            cmd.arg(remote_arg(
                bin.to_str().ok_or("SSH executable must be UTF-8")?,
            ))
            .arg("--embed");
            for arg in args {
                cmd.arg(remote_arg(
                    arg.to_str().ok_or("SSH arguments must be UTF-8")?,
                ));
            }
            let id = port.map_or_else(|| host.clone(), |p| format!("{host}:{p}"));
            (cmd, id, false)
        }
        ConnectionTarget::Address(_) => unreachable!(),
    };
    let info = TransportInfo {
        is_local,
        target_id,
        supports_restart: is_local && cfg!(windows),
    };
    Ok((command, info))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn only_bypass_shims_with_a_valid_target_and_no_arguments() {
        use std::fs;
        use std::path::PathBuf;
        let dir = std::env::temp_dir().join(format!("vima-shim-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let exe = dir.join("nvim.exe");
        let shim = exe.with_extension("shim");
        let target = dir.join("real nvim.exe");
        let path = format!("path = \"{}\"\r\n", target.display());
        fs::write(&exe, []).unwrap();
        fs::write(&shim, &path).unwrap();
        assert_eq!(resolve_windows_shim(exe.as_os_str()), exe);
        fs::write(&target, []).unwrap();
        // TEMP may use an 8.3 name while shim resolution expands it.
        let check_target = |input: &Path| {
            let resolved = PathBuf::from(resolve_windows_shim(input.as_os_str()));
            assert!(!resolved.to_string_lossy().starts_with(r"\\?\"));
            assert_eq!(
                resolved.canonicalize().unwrap(),
                target.canonicalize().unwrap()
            );
        };
        check_target(&exe);
        fs::write(&shim, format!("{path}args = \"\"\n")).unwrap();
        check_target(&dir.join("nvim"));
        fs::write(&shim, format!("{path}args = \"--clean\"\n")).unwrap();
        assert_eq!(resolve_windows_shim(exe.as_os_str()), exe);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn only_local_flat_pipe_names() {
        for addr in [r"\\.\pipe\nvim.123.0", "//./pipe/nvim.1.0"] {
            assert!(is_valid_local_pipe_addr(addr));
        }
        for addr in [
            r"\\host\pipe\nvim",
            "//./pipe/",
            "//./pipe/../foo",
            r"//./pipe/foo\bar",
            "//./pipe/ab..c",
            "localhost:1111",
            "//./pipe/a\0b",
        ] {
            assert!(!is_valid_local_pipe_addr(addr));
            assert!(
                matches!(connect_named_pipe(addr, Duration::ZERO), Err(e) if e.kind()==io::ErrorKind::InvalidInput)
            );
        }
    }

    #[test]
    fn remote_launch_uses_target_options_without_inheriting_local_runtime() {
        let wsl = ConnectionTarget::Wsl {
            distro: Some("Ubuntu".into()),
            nvim_bin: "/bin/nvim".into(),
            extra_args: vec!["--clean".into()],
        };
        let (cmd, info) =
            launch_command(&wsl, None, Some(Path::new(".")), Some(Path::new("C:/"))).unwrap();
        assert_eq!(cmd.get_current_dir(), None);
        assert_eq!(cmd.get_program(), "wsl.exe");
        assert_eq!(
            cmd.get_args().collect::<Vec<_>>(),
            ["-d", "Ubuntu", "--", "/bin/nvim", "--embed", "--clean"]
        );
        assert!(!info.is_local && !info.supports_restart);
        let ssh = ConnectionTarget::Ssh {
            host: "user@host".into(),
            port: Some(2222),
            nvim_bin: "nvim".into(),
            extra_args: vec!["a b".into()],
        };
        let (cmd, info) =
            launch_command(&ssh, None, Some(Path::new(".")), Some(Path::new("C:/"))).unwrap();
        assert_eq!(cmd.get_current_dir(), None);
        assert_eq!(cmd.get_program(), "ssh");
        assert_eq!(
            cmd.get_args().collect::<Vec<_>>(),
            [
                "-T",
                "-p",
                "2222",
                "--",
                "user@host",
                "'nvim'",
                "--embed",
                "'a b'"
            ]
        );
        assert!(!info.is_local && !info.supports_restart);
    }

    #[test]
    fn local_launch_starts_in_the_requested_directory() {
        let dir = std::env::temp_dir();
        let (cmd, info) = launch_command(
            &ConnectionTarget::default(),
            Some(("nvim".into(), vec!["a.txt".into()])),
            None,
            Some(&dir),
        )
        .unwrap();
        assert_eq!(cmd.get_current_dir(), Some(dir.as_path()));
        assert_eq!(cmd.get_args().collect::<Vec<_>>(), ["--embed", "a.txt"]);
        assert!(info.is_local);
        let (cmd, _) = launch_command(&ConnectionTarget::default(), None, None, None).unwrap();
        assert_eq!(cmd.get_current_dir(), None);
    }

    #[test]
    fn local_launch_injects_c_locale_only_without_user_lc_all() {
        let env = |cmd: &Command, key: &str| {
            cmd.get_envs()
                .find(|(k, _)| *k == key)
                .and_then(|(_, v)| v.map(ToOwned::to_owned))
        };
        let (local, _) = launch_command(&ConnectionTarget::default(), None, None, None).unwrap();
        if cfg!(windows) && std::env::var_os("LC_ALL").is_none() {
            assert_eq!(env(&local, "LC_ALL").as_deref(), Some("C".as_ref()));
            assert_eq!(
                env(&local, "VIMA_LC_ALL_INJECTED").as_deref(),
                Some("1".as_ref())
            );
        } else {
            assert_eq!(env(&local, "LC_ALL"), None);
            assert_eq!(env(&local, "VIMA_LC_ALL_INJECTED"), None);
        }
        // Remote Neovim keeps its own locale.
        let wsl = ConnectionTarget::Wsl {
            distro: None,
            nvim_bin: "nvim".into(),
            extra_args: Vec::new(),
        };
        let (remote, _) = launch_command(&wsl, None, None, None).unwrap();
        assert_eq!(env(&remote, "LC_ALL"), None);
    }

    #[cfg(windows)]
    fn idle_child() -> Command {
        // Reads one line from the piped stdin without printing anything.
        let mut cmd = Command::new("cmd.exe");
        cmd.args(["/d", "/q", "/c", "set /p x="]);
        cmd
    }

    #[cfg(windows)]
    fn child_handle(stream: &RpcStream) -> std::os::windows::io::RawHandle {
        use std::os::windows::io::AsRawHandle;
        let guard = stream.child.as_ref().unwrap();
        guard.child.as_ref().unwrap().as_raw_handle()
    }

    #[cfg(windows)]
    #[test]
    fn local_launch_boosts_until_restored_once() {
        let local = |is_local| TransportInfo {
            is_local,
            target_id: "local".into(),
            supports_restart: is_local,
        };
        let stream = spawn(idle_child(), local(true), true).unwrap();
        let handle = child_handle(&stream);
        assert_eq!(
            priority::priority_class(handle),
            priority::ABOVE_NORMAL_PRIORITY_CLASS
        );
        if let Some(state) = priority::power_throttling(handle) {
            assert_eq!((state.control_mask, state.state_mask), (1, 0));
        }
        assert!(stream.restore_normal_priority());
        assert_eq!(
            priority::priority_class(handle),
            priority::NORMAL_PRIORITY_CLASS
        );
        if let Some(state) = priority::power_throttling(handle) {
            assert_eq!((state.control_mask, state.state_mask), (0, 0));
        }
        // Idempotent: the second restore is a no-op.
        assert!(!stream.restore_normal_priority());
        assert_eq!(
            priority::priority_class(handle),
            priority::NORMAL_PRIORITY_CLASS
        );

        // A relay should behave like an ordinary child. CI runners may
        // pass a below-normal priority class to unboosted children.
        use std::os::windows::io::AsRawHandle;
        let mut control = idle_child().stdin(Stdio::piped()).spawn().unwrap();
        let inherited = priority::priority_class(control.as_raw_handle());
        control.wait().unwrap();
        assert_ne!(inherited, 0);
        let relay = spawn(idle_child(), local(false), false).unwrap();
        assert_eq!(priority::priority_class(child_handle(&relay)), inherited);
        assert!(!relay.restore_normal_priority());
    }

    #[cfg(windows)]
    #[test]
    fn rpc_client_restores_the_spawned_child() {
        use crate::rpc::RpcClient;
        let info = TransportInfo {
            is_local: true,
            target_id: "local".into(),
            supports_restart: true,
        };
        let stream = spawn(idle_child(), info, true).unwrap();
        let handle = child_handle(&stream);
        let (tx, _rx) = std::sync::mpsc::channel();
        let client = RpcClient::new(stream, 1, tx);
        assert_eq!(
            priority::priority_class(handle),
            priority::ABOVE_NORMAL_PRIORITY_CLASS
        );
        assert!(client.restore_normal_priority());
        assert_eq!(
            priority::priority_class(handle),
            priority::NORMAL_PRIORITY_CLASS
        );
        assert!(!client.restore_normal_priority());
        client.shutdown();
        // After shutdown there is no child left to touch.
        assert!(!client.restore_normal_priority());
    }

    #[test]
    fn launch_escaping_keeps_paths_together() {
        assert_eq!(remote_arg("a'b c"), r"'a'\''b c'");
        assert_eq!(
            runtime_command(Path::new("a b,c")).unwrap(),
            r"set rtp+=a\ b\\,c"
        );
        assert!(runtime_command(Path::new("a\nb")).is_err());
    }
}
