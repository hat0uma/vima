use std::env;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use gui_platform::FontSpec;
use serde::Deserialize;

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct Config {
    pub font: FontConfig,
    pub cellwidths: CellWidthsConfig,
    pub connection: ConnectionTarget,
    pub browser: BrowserConfig,
    pub startup: StartupConfig,
}

impl Config {
    pub fn from_toml(source: &str) -> Result<Self, toml::de::Error> {
        toml::from_str(source)
    }

    /// A missing default file is normal. An explicit path must exist.
    pub fn load(path: Option<&Path>) -> Result<Self, String> {
        let default_path = path.is_none().then(default_config_path).flatten();
        let Some(config_path) = path.or(default_path.as_deref()) else {
            return Ok(Self::default());
        };

        let source = match fs::read_to_string(config_path) {
            Ok(source) => source,
            Err(error) if path.is_none() && error.kind() == io::ErrorKind::NotFound => {
                log::debug!("No config file at {}", config_path.display());
                return Ok(Self::default());
            }
            Err(error) => return Err(format!("{}: {error}", config_path.display())),
        };
        Self::from_toml(&source).map_err(|error| format!("{}: {error}", config_path.display()))
    }
}

pub fn default_config_path() -> Option<PathBuf> {
    fn env_path(key: &str) -> Option<PathBuf> {
        env::var_os(key)
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
    }

    #[cfg(windows)]
    let base = env_path("APPDATA")?;

    #[cfg(not(windows))]
    let base = env_path("XDG_CONFIG_HOME")
        .filter(|path| path.is_absolute())
        .or_else(|| env_path("HOME").map(|path| path.join(".config")))?;

    Some(base.join("vima").join("config.toml"))
}

/// Where vima keeps what it may reuse across launches (measurements that
/// only depend on the fonts): `%LOCALAPPDATA%\vima` on Windows.
pub fn default_cache_dir() -> Option<PathBuf> {
    fn env_path(key: &str) -> Option<PathBuf> {
        env::var_os(key)
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
    }

    #[cfg(windows)]
    let base = env_path("LOCALAPPDATA")?;

    #[cfg(not(windows))]
    let base =
        env_path("XDG_CACHE_HOME").or_else(|| env_path("HOME").map(|path| path.join(".cache")))?;

    Some(base.join("vima"))
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(from = "FontConfigOverrides")]
pub struct FontConfig {
    pub editor: FontSpec,
    pub terminal: FontSpec,
    pub ui: Option<FontSpec>,
}

impl Default for FontConfig {
    fn default() -> Self {
        Self {
            editor: FontSpec {
                family: "Cascadia Mono".into(),
                size_pt: 12.0,
                fallbacks: [
                    "Consolas",
                    "BIZ UDGothic",
                    "Yu Gothic UI",
                    "Meiryo",
                    "Segoe UI Emoji",
                ]
                .map(String::from)
                .into(),
            },
            terminal: FontSpec {
                family: "Cascadia Mono".into(),
                size_pt: 12.0,
                fallbacks: ["Consolas", "MS Gothic"].map(String::from).into(),
            },
            ui: None,
        }
    }
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct FontConfigOverrides {
    editor: FontOverrides,
    terminal: FontOverrides,
    ui: Option<FontSpec>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct FontOverrides {
    family: Option<String>,
    size_pt: Option<f32>,
    fallbacks: Option<Vec<String>>,
}

impl FontOverrides {
    fn apply(self, defaults: FontSpec) -> FontSpec {
        FontSpec {
            family: self.family.unwrap_or(defaults.family),
            size_pt: self.size_pt.unwrap_or(defaults.size_pt),
            fallbacks: self.fallbacks.unwrap_or(defaults.fallbacks),
        }
    }
}

impl From<FontConfigOverrides> for FontConfig {
    fn from(overrides: FontConfigOverrides) -> Self {
        let defaults = Self::default();
        Self {
            editor: overrides.editor.apply(defaults.editor),
            terminal: overrides.terminal.apply(defaults.terminal),
            ui: overrides.ui,
        }
    }
}

/// A parsed Neovim 'guifont' value.
#[derive(Clone, Debug, PartialEq)]
pub struct GuiFont {
    /// The first entry: the primary font.
    pub family: String,
    /// The other entries, in order: per-glyph fallbacks (as in Neovide), e.g.
    /// `UDEV Gothic,Symbols Nerd Font Mono:h14` for Nerd Font icons.
    pub fallbacks: Vec<String>,
    /// The first `:h{size}` of any entry; `A,B:h14` sizes the whole list.
    pub size_pt: Option<f32>,
}

/// Parse a Neovim 'guifont' list. `None` when the primary family is empty or a
/// height is invalid.
pub fn parse_guifont(value: &str) -> Option<GuiFont> {
    let mut families = Vec::new();
    let mut size_pt = None;
    let mut chars = value.trim().chars();
    loop {
        let mut family = String::new();
        let mut options = String::new();
        let mut in_options = false;
        let mut more = false;
        while let Some(ch) = chars.next() {
            match ch {
                ',' => {
                    more = true;
                    break;
                }
                ':' if !in_options => in_options = true,
                '\\' => {
                    let next = chars.next()?;
                    if in_options {
                        options.push(next)
                    } else {
                        family.push(next)
                    }
                }
                '_' if !in_options => family.push(' '),
                ch if in_options => options.push(ch),
                ch => family.push(ch),
            }
        }
        for option in options.split(':') {
            if let Some(height) = option.strip_prefix('h') {
                let height: f32 = height.parse().ok()?;
                if !height.is_finite() || height <= 0.0 {
                    return None;
                }
                size_pt = size_pt.or(Some(height));
            }
        }
        let family = family.trim();
        if families.is_empty() && family.is_empty() {
            return None;
        }
        if !family.is_empty() {
            families.push(family.to_owned());
        }
        if !more {
            break;
        }
    }
    let mut families = families.into_iter();
    Some(GuiFont {
        family: families.next()?,
        fallbacks: families.collect(),
        size_pt,
    })
}

/// `[cellwidths]`: the characters vima asks Neovim to give two cells
/// (`setcellwidths()`) because the editor font draws them wide.
#[derive(Clone, Debug, Eq, PartialEq, Deserialize)]
#[serde(default)]
pub struct CellWidthsConfig {
    /// Measure the editor font and apply the result. Only a Neovim that keeps
    /// `:terminal` buffers out of `setcellwidths()` (`has('term_ignore_cellwidths')`)
    /// gets any widths.
    pub auto: bool,
    /// Characters measured in addition to the East Asian Ambiguous ones.
    pub include: Vec<CodeRange>,
    /// Characters never widened, whatever the font draws.
    pub exclude: Vec<CodeRange>,
}

impl Default for CellWidthsConfig {
    fn default() -> Self {
        Self {
            auto: true,
            include: Vec::new(),
            exclude: Vec::new(),
        }
    }
}

/// An inclusive range of code points that `setcellwidths()` accepts (U+0080
/// and above). Written as one character (`"※"`), a code point (`"U+203B"`)
/// or a range of either (`"①..⑳"`, `"U+2460..U+2473"`).
#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize)]
#[serde(try_from = "String")]
pub struct CodeRange {
    pub first: u32,
    pub last: u32,
}

impl TryFrom<String> for CodeRange {
    type Error = String;

    fn try_from(value: String) -> Result<Self, String> {
        fn code_point(text: &str) -> Option<u32> {
            let mut chars = text.chars();
            match (chars.next(), chars.next()) {
                (Some(ch), None) => Some(ch.into()),
                _ => {
                    let hex = text
                        .strip_prefix("U+")
                        .or_else(|| text.strip_prefix("u+"))?;
                    let cp = u32::from_str_radix(hex, 16).ok()?;
                    char::from_u32(cp).map(u32::from)
                }
            }
        }
        let (first, last) = value.split_once("..").unwrap_or((&value, &value));
        let invalid = || {
            format!("invalid character or range {value:?}: expected \"※\", \"U+203B\" or \"①..⑳\"")
        };
        let first = code_point(first).ok_or_else(invalid)?;
        let last = code_point(last).ok_or_else(invalid)?;
        if first < 0x80 {
            return Err(format!("{value:?}: only U+0080 and above can be widened"));
        }
        if first > last {
            return Err(format!("{value:?}: the range is reversed"));
        }
        Ok(Self { first, last })
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnectionTarget {
    Local {
        #[serde(default = "default_local_nvim_bin")]
        nvim_bin: String,
        #[serde(default)]
        extra_args: Vec<String>,
    },
    Wsl {
        distro: Option<String>,
        #[serde(default = "default_nvim_bin")]
        nvim_bin: String,
        #[serde(default)]
        extra_args: Vec<String>,
    },
    Ssh {
        host: String,
        port: Option<u16>,
        #[serde(default = "default_nvim_bin")]
        nvim_bin: String,
        #[serde(default)]
        extra_args: Vec<String>,
    },
    Address(String),
}

fn default_nvim_bin() -> String {
    "nvim".into()
}

fn default_local_nvim_bin() -> String {
    #[cfg(windows)]
    if let Ok(exe) = env::current_exe() {
        let bundled = exe.with_file_name("nvim.exe");
        if bundled.is_file()
            && let Some(path) = bundled.to_str()
        {
            return path.to_owned();
        }
    }
    default_nvim_bin()
}

impl Default for ConnectionTarget {
    fn default() -> Self {
        Self::Local {
            nvim_bin: default_local_nvim_bin(),
            extra_args: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize)]
#[serde(default)]
pub struct BrowserConfig {
    pub allow_local: bool,
    pub allowed_remote_targets: Vec<String>,
    pub allowed_script_origins: Vec<String>,
}

impl Default for BrowserConfig {
    fn default() -> Self {
        Self {
            allow_local: true,
            allowed_remote_targets: Vec::new(),
            allowed_script_origins: Vec::new(),
        }
    }
}

/// Which D3D11 driver backs rendering. No mode probes or prefers adapters
/// other than the default hardware one (for example an iGPU).
///
/// - `Auto`: normal mode bootstraps on WARP and hot-swaps to the default
///   hardware adapter after the first frame; the Resident Host (`--daemon`)
///   creates the hardware device up front and falls back to WARP.
/// - `Warp`: WARP only, never promoted.
/// - `Hardware`: the default hardware adapter up front (WARP only if it is
///   unavailable), skipping the WARP bootstrap.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GpuPreference {
    #[default]
    Auto,
    Warp,
    Hardware,
}

impl GpuPreference {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "auto" => Some(Self::Auto),
            "warp" => Some(Self::Warp),
            "hardware" => Some(Self::Hardware),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize)]
#[serde(default)]
pub struct StartupConfig {
    pub cols: u32,
    pub rows: u32,
    pub width: u32,
    pub height: u32,
    pub log_startup_timings: bool,
    pub delay_gpu_init_ms: u64,
    pub bench_auto_exit_ms: Option<u64>,
    /// With `bench_auto_exit_ms`: press `j` at the first frame and once more
    /// when idle, and report how long each took to show.
    pub bench_keys: bool,
    pub runtime_lua_dir: Option<PathBuf>,
    pub gpu: GpuPreference,
    /// Reuse the local editor window for file-only launches.
    pub single_instance: bool,
    /// Hand launches to a running Resident Host (`vima --daemon`) when one
    /// listens; otherwise start normally.
    pub use_daemon: bool,
    pub daemon_pipe: Option<String>,
}

impl Default for StartupConfig {
    fn default() -> Self {
        Self {
            cols: 100,
            rows: 35,
            width: 1280,
            height: 800,
            log_startup_timings: false,
            delay_gpu_init_ms: 0,
            bench_auto_exit_ms: None,
            bench_keys: false,
            runtime_lua_dir: None,
            gpu: GpuPreference::Auto,
            single_instance: false,
            use_daemon: false,
            daemon_pipe: None,
        }
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct CliArgs {
    pub config_path: Option<PathBuf>,
    pub nvim_bin: Option<OsString>,
    pub connection: Option<ConnectionTarget>,
    pub log_startup_timings: bool,
    pub delay_gpu_init_ms: Option<u64>,
    pub bench_auto_exit_ms: Option<u64>,
    pub bench_keys: bool,
    pub runtime_lua_dir: Option<PathBuf>,
    pub nvim_args: Vec<OsString>,
    /// `--daemon`: run as the Resident Host.
    pub daemon: bool,
    /// `--daemon-stop`: ask a running Resident Host to exit.
    pub daemon_stop: bool,
    /// `--daemon-status`: print a running Resident Host's status.
    pub daemon_status: bool,
    pub single_instance: Option<bool>,
    /// `--use-daemon`: launch through a running Resident Host if any.
    pub use_daemon: bool,
    /// `--daemon-pipe <name>`: the Resident Host's pipe.
    pub daemon_pipe: Option<String>,
    /// `--gpu <auto|warp|hardware>`.
    pub gpu: Option<GpuPreference>,
    /// `--wait`: with `--use-daemon`, block until the launched session exits.
    pub wait: bool,
    /// Local Neovim's working directory, from `--cwd` or the resident client.
    pub cwd: Option<PathBuf>,
    /// Not a flag: where measurements are cached across launches (the GUI
    /// uses [`default_cache_dir`]). `None` keeps them in memory only.
    pub cache_dir: Option<PathBuf>,
    /// Every argument given to [`CliArgs::parse`], forwarded verbatim by
    /// `--use-daemon`.
    pub raw_args: Vec<OsString>,
}

impl CliArgs {
    pub fn parse_env() -> Result<Self, String> {
        Self::parse(env::args_os().skip(1))
    }

    /// Parse arguments following the executable name. A distro immediately after
    /// --wsl is optional. Use --wsl -- file to open a file in the default distro.
    pub fn parse(args: impl IntoIterator<Item = OsString>) -> Result<Self, String> {
        let raw_args: Vec<OsString> = args.into_iter().collect();
        let mut args = raw_args.clone().into_iter().peekable();
        let mut cli = Self {
            raw_args,
            ..Self::default()
        };
        while let Some(arg) = args.next() {
            match arg.to_str() {
                Some("--config") => {
                    cli.config_path = Some(required_value(&mut args, "--config")?.into());
                }
                Some("--nvim") => cli.nvim_bin = Some(required_value(&mut args, "--nvim")?),
                Some("--cwd") => cli.cwd = Some(required_value(&mut args, "--cwd")?.into()),
                Some("--wsl") => {
                    let distro = if args.peek().is_some_and(|arg| !is_nvim_switch(arg)) {
                        Some(utf8_value(required_value(&mut args, "--wsl")?, "--wsl")?)
                    } else {
                        None
                    };
                    cli.set_connection(ConnectionTarget::Wsl {
                        distro,
                        nvim_bin: default_nvim_bin(),
                        extra_args: Vec::new(),
                    })?;
                }
                Some("--ssh") => {
                    let host = utf8_value(required_value(&mut args, "--ssh")?, "--ssh")?;
                    cli.set_connection(ConnectionTarget::Ssh {
                        host,
                        port: None,
                        nvim_bin: default_nvim_bin(),
                        extra_args: Vec::new(),
                    })?;
                }
                Some("--server") => {
                    let address = utf8_value(required_value(&mut args, "--server")?, "--server")?;
                    cli.set_connection(ConnectionTarget::Address(address))?;
                }
                Some("--log-startup-timings") => cli.log_startup_timings = true,
                Some("--bench-keys") => cli.bench_keys = true,
                Some(option @ ("--delay-gpu-init-ms" | "--bench-auto-exit-ms")) => {
                    let value = required_value(&mut args, option)?;
                    let delay = value
                        .to_str()
                        .and_then(|value| value.parse().ok())
                        .ok_or_else(|| format!("{option} expects a nonnegative integer"))?;
                    if option == "--bench-auto-exit-ms" {
                        cli.bench_auto_exit_ms = Some(delay);
                    } else {
                        cli.delay_gpu_init_ms = Some(delay);
                    }
                }
                Some("--runtime-lua") => {
                    cli.runtime_lua_dir = Some(required_value(&mut args, "--runtime-lua")?.into());
                }
                Some("--daemon") => cli.daemon = true,
                Some("--daemon-stop") => cli.daemon_stop = true,
                Some("--daemon-status") => cli.daemon_status = true,
                Some(flag @ ("--single-instance" | "--new-window")) => {
                    let enabled = flag == "--single-instance";
                    if cli.single_instance.is_some_and(|prev| prev != enabled) {
                        return Err("--single-instance conflicts with --new-window".into());
                    }
                    cli.single_instance = Some(enabled);
                }
                Some("--use-daemon") => cli.use_daemon = true,
                Some("--wait") => cli.wait = true,
                Some("--daemon-pipe") => {
                    let name =
                        utf8_value(required_value(&mut args, "--daemon-pipe")?, "--daemon-pipe")?;
                    cli.daemon_pipe = Some(name);
                }
                Some("--gpu") => {
                    let value = utf8_value(required_value(&mut args, "--gpu")?, "--gpu")?;
                    cli.gpu = Some(GpuPreference::parse(&value).ok_or_else(|| {
                        format!("--gpu expects auto, warp or hardware, got {value}")
                    })?);
                }
                Some("--") => {
                    cli.nvim_args.extend(args);
                    break;
                }
                // Neovim owns --clean and any switches unknown to the GUI.
                _ => cli.nvim_args.push(arg),
            }
        }
        if cli.daemon && (cli.daemon_stop || cli.daemon_status || cli.use_daemon) {
            return Err(
                "--daemon cannot be combined with --daemon-stop, --daemon-status or --use-daemon"
                    .into(),
            );
        }
        if cli.daemon_stop && cli.daemon_status {
            return Err("provide only one of --daemon-stop and --daemon-status".into());
        }
        Ok(cli)
    }

    pub fn load_config(&self) -> Result<Config, String> {
        let mut config = Config::load(self.config_path.as_deref())?;
        if let Some(target) = &self.connection {
            config.connection = target.clone();
        }
        config.startup.log_startup_timings |= self.log_startup_timings;
        if let Some(delay) = self.delay_gpu_init_ms {
            config.startup.delay_gpu_init_ms = delay;
        }
        if let Some(delay) = self.bench_auto_exit_ms {
            config.startup.bench_auto_exit_ms = Some(delay);
        }
        config.startup.bench_keys |= self.bench_keys;
        if let Some(dir) = &self.runtime_lua_dir {
            config.startup.runtime_lua_dir = Some(dir.clone());
        }
        if let Some(gpu) = self.gpu {
            config.startup.gpu = gpu;
        }
        config.startup.use_daemon |= self.use_daemon;
        if let Some(enabled) = self.single_instance {
            config.startup.single_instance = enabled;
        }
        if let Some(pipe) = &self.daemon_pipe {
            config.startup.daemon_pipe = Some(pipe.clone());
        }
        Ok(config)
    }

    /// Resolve the executable and arguments for targets that spawn Neovim.
    pub fn nvim_launch(&self, target: &ConnectionTarget) -> Option<(OsString, Vec<OsString>)> {
        let (nvim_bin, extra_args) = match target {
            ConnectionTarget::Local {
                nvim_bin,
                extra_args,
            }
            | ConnectionTarget::Wsl {
                nvim_bin,
                extra_args,
                ..
            }
            | ConnectionTarget::Ssh {
                nvim_bin,
                extra_args,
                ..
            } => (nvim_bin, extra_args),
            ConnectionTarget::Address(_) => return None,
        };
        let executable = self
            .nvim_bin
            .clone()
            .unwrap_or_else(|| OsString::from(nvim_bin));
        let args = extra_args
            .iter()
            .map(OsString::from)
            .chain(self.nvim_args.iter().cloned())
            .collect();
        Some((executable, args))
    }

    fn set_connection(&mut self, target: ConnectionTarget) -> Result<(), String> {
        if self.connection.is_some() {
            return Err("provide only one of --wsl, --ssh, and --server".into());
        }
        self.connection = Some(target);
        Ok(())
    }
}

fn is_nvim_switch(arg: &OsStr) -> bool {
    matches!(arg.as_encoded_bytes().first(), Some(b'-' | b'+'))
}

fn required_value(
    args: &mut std::iter::Peekable<impl Iterator<Item = OsString>>,
    option: &str,
) -> Result<OsString, String> {
    if args
        .peek()
        .is_some_and(|arg| !arg.is_empty() && !arg.as_encoded_bytes().starts_with(b"--"))
    {
        return Ok(args.next().expect("argument was peeked"));
    }
    Err(format!("{option} requires a value"))
}

fn utf8_value(value: OsString, option: &str) -> Result<String, String> {
    value
        .into_string()
        .map_err(|_| format!("{option} requires a UTF-8 value"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cli(args: &[&str]) -> Result<CliArgs, String> {
        CliArgs::parse(args.iter().map(OsString::from))
    }

    #[test]
    fn defaults_match_startup_and_permissions() {
        let config = Config::from_toml("").unwrap();
        assert_eq!(config, Config::default());
        assert_eq!(config.font.editor.family, "Cascadia Mono");
        assert_eq!(config.font.editor.size_pt, 12.0);
        assert_eq!(
            config.font.editor.fallbacks,
            [
                "Consolas",
                "BIZ UDGothic",
                "Yu Gothic UI",
                "Meiryo",
                "Segoe UI Emoji"
            ]
        );
        assert_eq!(config.font.terminal.family, "Cascadia Mono");
        assert_eq!(config.font.terminal.size_pt, 12.0);
        assert_eq!(config.font.terminal.fallbacks, ["Consolas", "MS Gothic"]);
        assert!(config.font.ui.is_none());
        assert!(config.cellwidths.auto);
        assert!(config.cellwidths.include.is_empty());
        assert!(config.cellwidths.exclude.is_empty());
        assert!(config.browser.allow_local);
        assert!(config.browser.allowed_remote_targets.is_empty());
        assert!(config.browser.allowed_script_origins.is_empty());
        assert_eq!((config.startup.cols, config.startup.rows), (100, 35));
        assert_eq!((config.startup.width, config.startup.height), (1280, 800));
        assert_eq!(config.startup.delay_gpu_init_ms, 0);
        assert!(!config.startup.log_startup_timings);
        assert!(config.startup.runtime_lua_dir.is_none());
    }

    #[test]
    fn parses_partial_config_and_nested_fonts() {
        let config = Config::from_toml(
            r#"
            [font.editor]
            size_pt = 13.5

            [font.terminal]
            fallbacks = []

            [font.ui]
            family = "Segoe UI"
            size_pt = 10

            [cellwidths]
            auto = false
            exclude = ["※", "U+2460..U+2473"]

            [connection.ssh]
            host = "user@editor"
            port = 2222
            extra_args = ["--clean"]

            [browser]
            allowed_remote_targets = ["user@editor"]
            allowed_script_origins = ["https://example.org"]

            [startup]
            cols = 80
            delay_gpu_init_ms = 250
            runtime_lua_dir = "runtime-lua"
        "#,
        )
        .unwrap();

        assert_eq!(config.font.editor.family, "Cascadia Mono");
        assert_eq!(config.font.editor.size_pt, 13.5);
        assert_eq!(
            config.font.editor.fallbacks,
            FontConfig::default().editor.fallbacks
        );
        assert!(config.font.terminal.fallbacks.is_empty());
        assert_eq!(config.font.ui.unwrap().family, "Segoe UI");
        assert!(!config.cellwidths.auto);
        assert!(config.cellwidths.include.is_empty());
        assert_eq!(
            config.cellwidths.exclude,
            [
                CodeRange {
                    first: 0x203B,
                    last: 0x203B
                },
                CodeRange {
                    first: 0x2460,
                    last: 0x2473
                }
            ]
        );
        assert_eq!(config.browser.allowed_remote_targets, ["user@editor"]);
        assert_eq!(
            config.browser.allowed_script_origins,
            ["https://example.org"]
        );
        assert_eq!(
            config.connection,
            ConnectionTarget::Ssh {
                host: "user@editor".into(),
                port: Some(2222),
                nvim_bin: "nvim".into(),
                extra_args: vec!["--clean".into()],
            }
        );
        assert_eq!((config.startup.cols, config.startup.rows), (80, 35));
        assert_eq!(config.startup.delay_gpu_init_ms, 250);
        assert_eq!(config.startup.runtime_lua_dir, Some("runtime-lua".into()));
    }

    #[test]
    fn cell_width_entries_are_characters_code_points_or_ranges() {
        let parse = |s: &str| CodeRange::try_from(s.to_owned());
        let range = |first, last| Ok(CodeRange { first, last });
        assert_eq!(parse("※"), range(0x203B, 0x203B));
        assert_eq!(parse("U+203B"), range(0x203B, 0x203B));
        assert_eq!(parse("u+1f600"), range(0x1F600, 0x1F600));
        assert_eq!(parse("①..⑳"), range(0x2460, 0x2473));
        assert_eq!(parse("U+2460..⑳"), range(0x2460, 0x2473));
        assert_eq!(parse("U+80"), range(0x80, 0x80));
        for bad in [
            "",
            "ab",
            "A",
            "U+7F",
            "U+",
            "U+D800",
            "U+110000",
            "⑳..①",
            "①..",
            "..①",
            "①...⑳",
        ] {
            assert!(parse(bad).is_err(), "{bad:?}");
        }
        let err = Config::from_toml("[cellwidths]\ninclude = [\"A\"]").unwrap_err();
        assert!(err.to_string().contains("U+0080"), "{err}");
        assert!(Config::from_toml("[cellwidths]\ninclude = [0x2460]").is_err());
    }

    #[test]
    fn parses_other_connection_targets() {
        let config = Config::from_toml("connection = { address = '127.0.0.1:7777' }").unwrap();
        assert_eq!(
            config.connection,
            ConnectionTarget::Address("127.0.0.1:7777".into())
        );
        let config = Config::from_toml("[connection.wsl]\ndistro = 'Ubuntu'").unwrap();
        assert_eq!(
            config.connection,
            ConnectionTarget::Wsl {
                distro: Some("Ubuntu".into()),
                nvim_bin: "nvim".into(),
                extra_args: vec![],
            }
        );
        assert!(Config::from_toml("[connection.ssh]\nport = 22").is_err());
    }

    #[test]
    fn parses_guifont_family_and_optional_height() {
        for (raw, expected) in [
            ("Cascadia Mono:h13", Some(("Cascadia Mono", Some(13.0)))),
            (r"Consolas\ NF:h12.5", Some(("Consolas NF", Some(12.5)))),
            ("JetBrains_Mono:h11", Some(("JetBrains Mono", Some(11.0)))),
            (
                r"Font\, Name:b,Consolas:h10",
                Some(("Font, Name", Some(10.0))),
            ),
            ("Consolas", Some(("Consolas", None))),
            ("", None),
            (":h12", None),
            ("Cascadia:hNaN", None),
            ("Cascadia:h0", None),
        ] {
            assert_eq!(
                parse_guifont(raw).map(|f| (f.family, f.size_pt)),
                expected.map(|(family, size)| (family.into(), size))
            );
        }
    }

    #[test]
    fn guifont_list_entries_become_fallbacks() {
        let f = parse_guifont("UDEV Gothic,Symbols Nerd Font Mono,Noto Color Emoji:h14").unwrap();
        assert_eq!(f.family, "UDEV Gothic");
        assert_eq!(f.fallbacks, ["Symbols Nerd Font Mono", "Noto Color Emoji"]);
        assert_eq!(f.size_pt, Some(14.0));
        let f = parse_guifont("A:h9, B ,,C:h20").unwrap();
        assert_eq!(
            (f.fallbacks, f.size_pt),
            (vec!["B".into(), "C".into()], Some(9.0))
        );
    }

    #[test]
    fn forwards_files_and_nvim_options() {
        assert_eq!(cli(&["README.md"]).unwrap().nvim_args, ["README.md"]);
        let args = cli(&[
            "--clean",
            "-u",
            "test.lua",
            "+10",
            "README.md",
            "--",
            "--daemon",
        ])
        .unwrap();
        assert_eq!(
            args.nvim_args,
            ["--clean", "-u", "test.lua", "+10", "README.md", "--daemon"]
        );
        assert!(!args.daemon);
    }

    #[test]
    fn parses_wsl_with_an_optional_distro() {
        let args = cli(&["--wsl", "--", "README.md"]).unwrap();
        assert!(matches!(
            args.connection,
            Some(ConnectionTarget::Wsl { distro: None, .. })
        ));
        assert_eq!(args.nvim_args, ["README.md"]);

        let args = cli(&["--wsl", "Ubuntu", "README.md"]).unwrap();
        assert!(
            matches!(args.connection, Some(ConnectionTarget::Wsl { distro: Some(distro), .. })
            if distro == "Ubuntu")
        );
        assert_eq!(args.nvim_args, ["README.md"]);
    }

    #[test]
    fn parses_ssh_and_server() {
        let args = cli(&["--ssh", "me@editor"]).unwrap();
        assert!(
            matches!(args.connection, Some(ConnectionTarget::Ssh { host, port: None, .. })
            if host == "me@editor")
        );

        for address in [r"\\.\pipe\vima", "127.0.0.1:7777"] {
            let args = cli(&["--server", address]).unwrap();
            assert_eq!(
                args.connection,
                Some(ConnectionTarget::Address(address.into()))
            );
            assert_eq!(args.nvim_launch(args.connection.as_ref().unwrap()), None);
        }
    }

    #[test]
    fn parses_launch_and_startup_overrides() {
        let args = cli(&[
            "--config",
            "test config.toml",
            "--nvim",
            "custom nvim",
            "--log-startup-timings",
            "--delay-gpu-init-ms",
            "200",
            "--runtime-lua",
            "runtime lua",
            "--clean",
            "README.md",
        ])
        .unwrap();
        assert_eq!(args.config_path, Some("test config.toml".into()));
        assert_eq!(args.delay_gpu_init_ms, Some(200));
        assert_eq!(args.runtime_lua_dir, Some("runtime lua".into()));
        assert!(args.log_startup_timings);
        let target = ConnectionTarget::Local {
            nvim_bin: "nvim".into(),
            extra_args: vec!["-n".into()],
        };
        let (bin, launch_args) = args.nvim_launch(&target).unwrap();
        assert_eq!(bin, "custom nvim");
        assert_eq!(launch_args, ["-n", "--clean", "README.md"]);
    }

    #[test]
    fn benchmark_timer_is_optional_and_consumed_by_gui() {
        assert_eq!(StartupConfig::default().bench_auto_exit_ms, None);
        let args = cli(&["--bench-auto-exit-ms", "1500", "--clean"]).unwrap();
        assert_eq!(args.nvim_args, ["--clean"]);
        assert_eq!(args.bench_auto_exit_ms, Some(1500));
        assert!(!args.bench_keys);
        assert!(cli(&["--bench-keys"]).unwrap().bench_keys);
        assert!(cli(&["--bench-auto-exit-ms", "-1"]).is_err());
        assert!(cli(&["--bench-auto-exit-ms"]).is_err());
    }

    #[test]
    fn rejects_missing_conflicting_or_invalid_values() {
        for args in [
            &["--config"][..],
            &["--nvim", "--clean"],
            &["--ssh", "--"],
            &["--server"],
            &["--runtime-lua"],
            &["--delay-gpu-init-ms", "bad"],
            &["--delay-gpu-init-ms", "-1"],
            &["--wsl", "--ssh", "editor"],
        ] {
            assert!(cli(args).is_err(), "{args:?}");
        }
    }

    #[test]
    fn loads_explicit_file_and_applies_cli_overrides() {
        let path = env::temp_dir().join(format!("vima-config-test-{}.toml", std::process::id()));
        fs::write(&path, "[startup]\ncols = 80\ndelay_gpu_init_ms = 100").unwrap();
        let args = CliArgs {
            config_path: Some(path.clone()),
            log_startup_timings: true,
            delay_gpu_init_ms: Some(0),
            bench_auto_exit_ms: Some(1500),
            runtime_lua_dir: Some("runtime-lua".into()),
            connection: Some(ConnectionTarget::Address("127.0.0.1:7777".into())),
            ..CliArgs::default()
        };
        let loaded = args.load_config();
        fs::remove_file(&path).unwrap();
        let config = loaded.unwrap();
        assert_eq!(config.startup.cols, 80);
        assert_eq!(config.startup.delay_gpu_init_ms, 0);
        assert_eq!(config.startup.bench_auto_exit_ms, Some(1500));
        assert_eq!(config.startup.runtime_lua_dir, Some("runtime-lua".into()));
        assert!(config.startup.log_startup_timings);
        assert_eq!(Some(config.connection), args.connection);
        assert!(Config::load(Some(&path)).is_err());
    }

    #[test]
    fn startup_gpu_and_daemon_defaults_and_toml() {
        let defaults = StartupConfig::default();
        assert_eq!(defaults.gpu, GpuPreference::Auto);
        assert!(!defaults.use_daemon);
        assert_eq!(defaults.daemon_pipe, None);

        let config = Config::from_toml(
            "[startup]
gpu = 'warp'
use_daemon = true
daemon_pipe = 'vima-test'",
        )
        .unwrap();
        assert_eq!(config.startup.gpu, GpuPreference::Warp);
        assert!(config.startup.use_daemon);
        assert_eq!(config.startup.daemon_pipe.as_deref(), Some("vima-test"));
        assert_eq!(
            Config::from_toml(
                "[startup]
gpu = 'auto'"
            )
            .unwrap()
            .startup
            .gpu,
            GpuPreference::Auto
        );
        assert_eq!(
            Config::from_toml(
                "[startup]
gpu = 'hardware'"
            )
            .unwrap()
            .startup
            .gpu,
            GpuPreference::Hardware
        );
        assert!(
            Config::from_toml(
                "[startup]
gpu = 'intel'"
            )
            .is_err()
        );
        assert!(
            Config::from_toml(
                "[startup]
use_daemon = 'yes'"
            )
            .is_err()
        );
    }

    #[test]
    fn single_instance_flags() {
        assert!(!StartupConfig::default().single_instance);
        assert!(
            Config::from_toml("[startup]\nsingle_instance = true")
                .unwrap()
                .startup
                .single_instance
        );
        assert_eq!(
            cli(&["--single-instance"]).unwrap().single_instance,
            Some(true)
        );
        assert_eq!(cli(&["--new-window"]).unwrap().single_instance, Some(false));
        assert!(cli(&["--single-instance", "--new-window"]).is_err());
        assert_eq!(
            cli(&["--", "--single-instance"]).unwrap().single_instance,
            None
        );
    }

    #[test]
    fn working_directory_is_separate_from_file_arguments() {
        let args = cli(&["--cwd", "my project", "--", "a.txt"]).unwrap();
        assert_eq!(args.cwd.as_deref(), Some(Path::new("my project")));
        assert_eq!(args.nvim_args, ["a.txt"]);
        assert!(cli(&["--cwd"]).is_err());
        assert_eq!(cli(&["--", "--cwd"]).unwrap().cwd, None);
    }

    #[test]
    fn parses_daemon_and_gpu_flags() {
        let args = cli(&[
            "--use-daemon",
            "--wait",
            "--daemon-pipe",
            "vima-test",
            "--gpu",
            "warp",
            "--clean",
            "README.md",
        ])
        .unwrap();
        assert!(args.use_daemon && args.wait);
        assert!(!args.daemon && !args.daemon_stop && !args.daemon_status);
        assert_eq!(args.daemon_pipe.as_deref(), Some("vima-test"));
        assert_eq!(args.gpu, Some(GpuPreference::Warp));
        assert_eq!(args.nvim_args, ["--clean", "README.md"]);
        assert_eq!(args.cwd, None);

        assert!(cli(&["--daemon"]).unwrap().daemon);
        assert!(cli(&["--daemon-stop"]).unwrap().daemon_stop);
        assert!(cli(&["--daemon-status"]).unwrap().daemon_status);
        assert_eq!(
            cli(&["--gpu", "auto"]).unwrap().gpu,
            Some(GpuPreference::Auto)
        );
        assert_eq!(
            cli(&["--gpu", "hardware"]).unwrap().gpu,
            Some(GpuPreference::Hardware)
        );
        assert_eq!(cli(&[]).unwrap().gpu, None);
    }

    #[test]
    fn raw_args_keep_every_argument_in_order() {
        let raw = [
            "--use-daemon",
            "--log-startup-timings",
            "a b.txt",
            "--",
            "--daemon",
        ];
        let args = cli(&raw).unwrap();
        assert_eq!(args.raw_args, raw);
        // `--` ends GUI options: a later --daemon belongs to Neovim.
        assert!(!args.daemon);
        assert_eq!(args.nvim_args, ["a b.txt", "--daemon"]);
        assert!(cli(&["--daemon", "--", "--use-daemon"]).unwrap().daemon);
    }

    #[test]
    fn rejects_invalid_daemon_and_gpu_combinations() {
        for args in [
            &["--gpu"][..],
            &["--gpu", "intel"],
            &["--gpu", "AUTO"],
            &["--gpu", "hw"],
            &["--gpu", "Hardware"],
            &["--gpu", "--clean"],
            &["--daemon-pipe"],
            &["--daemon-pipe", "--wait"],
            &["--daemon", "--daemon-stop"],
            &["--daemon", "--daemon-status"],
            &["--daemon", "--use-daemon"],
            &["--daemon-stop", "--daemon-status"],
        ] {
            assert!(cli(args).is_err(), "{args:?}");
        }
    }

    #[test]
    fn cli_daemon_and_gpu_override_config() {
        let path = env::temp_dir().join(format!("vima-daemon-test-{}.toml", std::process::id()));
        fs::write(
            &path,
            "[startup]
use_daemon = true
daemon_pipe = 'from-file'",
        )
        .unwrap();
        let from_file = CliArgs {
            config_path: Some(path.clone()),
            ..CliArgs::default()
        }
        .load_config();
        let overridden = CliArgs {
            config_path: Some(path.clone()),
            gpu: Some(GpuPreference::Warp),
            daemon_pipe: Some("from-cli".into()),
            ..CliArgs::default()
        }
        .load_config();
        fs::remove_file(&path).unwrap();
        let from_file = from_file.unwrap();
        assert!(from_file.startup.use_daemon);
        assert_eq!(from_file.startup.gpu, GpuPreference::Auto);
        assert_eq!(from_file.startup.daemon_pipe.as_deref(), Some("from-file"));
        let overridden = overridden.unwrap();
        assert!(
            overridden.startup.use_daemon,
            "the CLI never clears use_daemon"
        );
        assert_eq!(overridden.startup.gpu, GpuPreference::Warp);
        assert_eq!(overridden.startup.daemon_pipe.as_deref(), Some("from-cli"));

        let args = CliArgs {
            config_path: Some(env::temp_dir().join("vima-no-such-config.toml")),
            use_daemon: true,
            ..CliArgs::default()
        };
        assert!(args.load_config().is_err());
        let empty = env::temp_dir().join(format!("vima-empty-test-{}.toml", std::process::id()));
        fs::write(&empty, "").unwrap();
        let enabled = CliArgs {
            config_path: Some(empty.clone()),
            use_daemon: true,
            ..CliArgs::default()
        }
        .load_config();
        fs::remove_file(&empty).unwrap();
        assert!(enabled.unwrap().startup.use_daemon);
    }
}
