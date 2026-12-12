//! Process-isolated plugin runtime for the admin panel.
//!
//! A plugin lives in `plugins/<id>/` next to a `manifest.json` (or
//! `plugin.json`). Enabling it starts one child process with a hidden window and
//! a cleared environment; the host talks to it with JSON Lines on stdin/stdout.
//!
//! Two directions share the pipe:
//!
//! * host -> plugin (`invoke`): `{"id","action","params","timeout_ms"}`, the
//!   plugin answers `{"id","ok","result"|"error"}`;
//! * plugin -> host (capabilities): `{"id","action","permissions","params"}`,
//!   the host only runs actions from the whitelist below and only when both the
//!   manifest and the request declare the required permission.
//!
//! Host actions use the real admin facilities, never a stub: notices are
//! published into `admin_notices` (the client turns them into mailbox rows on
//! its next sync), player queries read `admin_store`, and room commands append

// Axum handlers return `Response` on error; the size is the framework type.
#![allow(clippy::result_large_err)]

use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Extension, Path as UrlPath, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::admin::{AdminState, error, json_rejection, now_seconds};
use crate::admin_api::{blocking, forbidden, open_db, store_error};
use crate::admin_auth::Actor;
use crate::admin_store::{self as store, StoreError};

/// Manifest name of a plugin descriptor. `plugin.json` is accepted too because
/// the client-side contract uses that spelling.
pub(crate) const MANIFEST_NAMES: [&str; 2] = ["manifest.json", "plugin.json"];

const MAX_LINE: usize = 64 * 1024;
const LOG_LIMIT: usize = 500;
const MAX_LOG_MESSAGE: usize = 4_000;
const MAX_ZIP_BYTES: usize = 8 * 1024 * 1024;
const MAX_UNPACKED_BYTES: u64 = 16 * 1024 * 1024;
const MAX_ZIP_ENTRIES: usize = 512;
const DEFAULT_TIMEOUT_MS: u64 = 5_000;
const MIN_TIMEOUT_MS: u64 = 100;
const MAX_TIMEOUT_MS: u64 = 600_000;
const STOP_GRACE_MS: u64 = 1_200;
static STAGING_COUNTER: AtomicU64 = AtomicU64::new(1);

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Permissions the host recognises. Anything else is rejected at manifest load.
const KNOWN_PERMISSIONS: [&str; 14] = [
    "broadcast_notice",
    "grant_item",
    "query_players",
    "room_command",
    "players.read",
    "players.write",
    "announcement.publish",
    "notices.publish",
    "rooms.read",
    "rooms.admin",
    "economy.grant",
    "chat.read",
    "chat.moderate",
    "storage.own",
];

/// Manifest `env` keys must match one of these exactly, or start with
/// `ASTRACRAFT_PLUGIN_`.
const ENV_KEYS: [&str; 12] = [
    "ASTRACRAFT_PLUGIN_GREETING",
    "LANG",
    "LC_ALL",
    "PATH",
    "PYTHONIOENCODING",
    "PYTHONPATH",
    "PYTHONUTF8",
    "SYSTEMROOT",
    "TEMP",
    "TMP",
    "TZ",
    "WINDIR",
];

#[derive(Clone, Debug)]
pub(crate) struct PluginError {
    pub(crate) code: &'static str,
    pub(crate) message: String,
}

impl PluginError {
    fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    fn invalid(message: impl Into<String>) -> Self {
        Self::new("plugin_manifest_invalid", message)
    }

    fn escape(message: impl Into<String>) -> Self {
        Self::new("plugin_path_escape", message)
    }

    fn denied(message: impl Into<String>) -> Self {
        Self::new("plugin_permission_denied", message)
    }

    fn unavailable(message: impl Into<String>) -> Self {
        Self::new("plugin_runtime_unavailable", message)
    }

    fn timeout(message: impl Into<String>) -> Self {
        Self::new("plugin_timeout", message)
    }

    fn crashed(message: impl Into<String>) -> Self {
        Self::new("plugin_crashed", message)
    }
}

impl From<StoreError> for PluginError {
    fn from(value: StoreError) -> Self {
        Self::new("plugin_storage", format!("admin store: {value:?}"))
    }
}

impl From<std::io::Error> for PluginError {
    fn from(value: std::io::Error) -> Self {
        Self::new("plugin_io", value.to_string())
    }
}

/// One validated manifest. Entry resolution happens later because it needs the
/// plugin directory.
#[derive(Clone, Debug)]
pub(crate) struct Manifest {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) version: String,
    pub(crate) runtime: String,
    pub(crate) entry: String,
    pub(crate) args: Vec<String>,
    pub(crate) permissions: Vec<String>,
    pub(crate) timeout_ms: u64,
    pub(crate) autostart: bool,
    pub(crate) env: Vec<(String, String)>,
    pub(crate) description: String,
}

impl Manifest {
    fn summary(&self) -> Value {
        json!({
            "name": self.name,
            "version": self.version,
            "runtime": self.runtime,
            "entry": self.entry,
            "args": self.args,
            "permissions": self.permissions,
            "timeout_ms": self.timeout_ms,
            "autostart": self.autostart,
            "env_keys": self.env.iter().map(|(key, _)| key.clone()).collect::<Vec<_>>(),
            "description": self.description,
        })
    }
}

fn valid_id(id: &str) -> bool {
    (3..=64).contains(&id.len())
        && id.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-')
        })
        && id
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
}

fn env_key_allowed(key: &str) -> bool {
    ENV_KEYS.contains(&key) || key.starts_with("ASTRACRAFT_PLUGIN_")
}

/// Read and validate `manifest.json` / `plugin.json` inside `dir`.
pub(crate) fn load_manifest(dir: &Path) -> Result<Manifest, PluginError> {
    let mut raw = None;
    for name in MANIFEST_NAMES {
        match std::fs::read(dir.join(name)) {
            Ok(bytes) => {
                raw = Some(bytes);
                break;
            }
            Err(failure) if failure.kind() == std::io::ErrorKind::NotFound => {}
            Err(failure) => return Err(PluginError::from(failure)),
        }
    }
    let raw = raw.ok_or_else(|| PluginError::invalid("plugin manifest is missing"))?;
    let value: Value = serde_json::from_slice(&raw)
        .map_err(|_| PluginError::invalid("plugin manifest is not JSON"))?;
    manifest_from_value(&value)
}

fn manifest_from_value(value: &Value) -> Result<Manifest, PluginError> {
    let object = value
        .as_object()
        .ok_or_else(|| PluginError::invalid("plugin manifest must be an object"))?;
    let text = |key: &str| -> Option<String> {
        object
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(str::to_owned)
    };
    let id = text("id").ok_or_else(|| PluginError::invalid("plugin id is required"))?;
    if !valid_id(&id) {
        return Err(PluginError::invalid(
            "plugin id must be 3..=64 chars of [a-z0-9._-] and start alphanumeric",
        ));
    }
    let runtime = text("runtime").unwrap_or_else(|| "process".to_owned());
    if !["process", "python", "python3", "pwsh", "powershell", "node"].contains(&runtime.as_str()) {
        return Err(PluginError::invalid("unsupported plugin runtime"));
    }
    let entry = text("entry").ok_or_else(|| PluginError::invalid("plugin entry is required"))?;
    let path = Path::new(&entry);
    if path.is_absolute() || entry.contains('\0') {
        return Err(PluginError::escape(
            "plugin entry must stay inside the plugin directory",
        ));
    }
    for component in path.components() {
        match component {
            std::path::Component::Normal(_) | std::path::Component::CurDir => {}
            _ => {
                return Err(PluginError::escape(
                    "plugin entry must stay inside the plugin directory",
                ));
            }
        }
    }

    let mut permissions = Vec::new();
    if let Some(list) = object.get("permissions") {
        let list = list
            .as_array()
            .ok_or_else(|| PluginError::invalid("plugin permissions must be an array"))?;
        if list.len() > 32 {
            return Err(PluginError::invalid("too many plugin permissions"));
        }
        for item in list {
            let permission = item
                .as_str()
                .ok_or_else(|| PluginError::invalid("plugin permissions must be strings"))?;
            if !KNOWN_PERMISSIONS.contains(&permission) {
                return Err(PluginError::invalid(format!(
                    "unknown plugin permission {permission}"
                )));
            }
            if !permissions.iter().any(|known| known == permission) {
                permissions.push(permission.to_owned());
            }
        }
    }

    let mut args = Vec::new();
    if let Some(list) = object.get("args") {
        let list = list
            .as_array()
            .ok_or_else(|| PluginError::invalid("plugin args must be an array"))?;
        if list.len() > 32 {
            return Err(PluginError::invalid("too many plugin args"));
        }
        for item in list {
            let arg = item
                .as_str()
                .ok_or_else(|| PluginError::invalid("plugin args must be strings"))?;
            if arg.len() > 512 || arg.contains('\0') {
                return Err(PluginError::invalid("plugin arg is too long"));
            }
            args.push(arg.to_owned());
        }
    }

    let mut env = Vec::new();
    if let Some(map) = object.get("env") {
        let map = map
            .as_object()
            .ok_or_else(|| PluginError::invalid("plugin env must be an object"))?;
        if map.len() > 16 {
            return Err(PluginError::invalid("too many plugin env keys"));
        }
        for (key, value) in map {
            if !env_key_allowed(key) {
                return Err(PluginError::invalid(format!(
                    "plugin env key {key} is not whitelisted"
                )));
            }
            let value = value
                .as_str()
                .ok_or_else(|| PluginError::invalid("plugin env values must be strings"))?;
            if value.len() > 1024 || value.contains('\0') {
                return Err(PluginError::invalid("plugin env value is too long"));
            }
            env.push((key.clone(), value.to_owned()));
        }
    }

    let timeout_ms = object
        .get("timeout_ms")
        .and_then(Value::as_u64)
        .unwrap_or(DEFAULT_TIMEOUT_MS)
        .clamp(MIN_TIMEOUT_MS, MAX_TIMEOUT_MS);
    let autostart = object
        .get("autostart")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let name = text("name").unwrap_or_else(|| id.clone());
    let version = text("version").unwrap_or_else(|| "0.0.0".to_owned());
    let description = text("description").unwrap_or_default();

    Ok(Manifest {
        id,
        name,
        version,
        runtime,
        entry,
        args,
        permissions,
        timeout_ms,
        autostart,
        env,
        description,
    })
}

/// Canonicalise `dir/entry` and require the result to stay inside the
/// canonical plugin directory. `canonicalize` resolves symlinks, so a link that
/// points outside the plugin is rejected as well.
fn resolve_entry(dir: &Path, entry: &str) -> Result<PathBuf, PluginError> {
    let canonical_dir = std::fs::canonicalize(dir)
        .map_err(|_| PluginError::unavailable("plugin directory is missing"))?;
    if !canonical_dir.is_dir() {
        return Err(PluginError::unavailable("plugin directory is missing"));
    }
    let candidate = canonical_dir.join(entry);
    let resolved = std::fs::canonicalize(&candidate)
        .map_err(|_| PluginError::unavailable(format!("plugin entry {entry} is missing")))?;
    if !resolved.starts_with(&canonical_dir) || resolved == canonical_dir {
        return Err(PluginError::escape(
            "plugin entry resolves outside its directory",
        ));
    }
    if !resolved.is_file() {
        return Err(PluginError::invalid("plugin entry must be a regular file"));
    }
    Ok(resolved)
}

/// Interpreter resolution. `ASTRACRAFT_PLUGIN_PYTHON` / `..._PWSH` / `..._NODE`
/// override the PATH lookup, which keeps deployments predictable.
#[derive(Clone, Debug, Default)]
pub(crate) struct RuntimeConfig {
    python: Option<PathBuf>,
    pwsh: Option<PathBuf>,
    node: Option<PathBuf>,
}

impl RuntimeConfig {
    fn from_env() -> Self {
        Self {
            python: env_program("ASTRACRAFT_PLUGIN_PYTHON", &["python3", "python"]),
            pwsh: env_program("ASTRACRAFT_PLUGIN_PWSH", &["pwsh", "powershell"]),
            node: env_program("ASTRACRAFT_PLUGIN_NODE", &["node"]),
        }
    }


}

fn env_program(variable: &str, names: &[&str]) -> Option<PathBuf> {
    if let Some(value) = std::env::var_os(variable).filter(|value| !value.is_empty()) {
        return Some(PathBuf::from(value));
    }
    find_program(names)
}

pub(crate) fn find_program(names: &[&str]) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    for name in names {
        for directory in std::env::split_paths(&path) {
            let candidate = directory.join(name);
            if candidate.is_file() {
                return Some(candidate);
            }
            #[cfg(windows)]
            {
                let exe = directory.join(format!("{name}.exe"));
                if exe.is_file() {
                    return Some(exe);
                }
            }
        }
    }
    None
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[derive(Default)]
struct LogRing {
    items: Mutex<VecDeque<Value>>,
}

impl LogRing {
    fn push(&self, level: &str, message: impl Into<String>) {
        let message = message.into();
        let message = if message.len() > MAX_LOG_MESSAGE {
            format!("{}...", &message[..MAX_LOG_MESSAGE])
        } else {
            message
        };
        let mut items = lock(&self.items);
        if items.len() >= LOG_LIMIT {
            items.pop_front();
        }
        items.push_back(json!({
            "ts": now_seconds(),
            "level": level,
            "message": message,
        }));
    }

    fn snapshot(&self, limit: usize) -> Vec<Value> {
        let items = lock(&self.items);
        let skip = items.len().saturating_sub(limit);
        items.iter().skip(skip).cloned().collect()
    }
}

#[derive(Clone)]
struct Finished {
    state: &'static str,
    exit_code: Option<i32>,
    error: Option<String>,
    at: i64,
}

struct Proc {
    plugin_id: String,
    dir: PathBuf,
    manifest: Manifest,
    pid: u32,
    started_at: i64,
    stdin: Mutex<Option<ChildStdin>>,
    child: Mutex<Child>,
    pending: Mutex<HashMap<String, Sender<Value>>>,
    next: AtomicU64,
    requests: AtomicU64,
    denied: AtomicU64,
    finished: Mutex<Option<Finished>>,
    logs: Arc<LogRing>,
}

impl Proc {
    fn snapshot(&self) -> Value {
        let finished = lock(&self.finished);
        let finished_at = finished
            .as_ref()
            .map(|finished| Value::from(finished.at))
            .unwrap_or(Value::Null);
        let (state, exit_code, last_error) = match finished.as_ref() {
            Some(finished) => (
                finished.state,
                finished.exit_code.map(i64::from),
                finished
                    .error
                    .clone()
                    .map(Value::String)
                    .unwrap_or(Value::Null),
            ),
            None => ("running", None, Value::Null),
        };
        json!({
            "id": self.plugin_id,
            "state": state,
            "healthy": state == "running",
            "pid": self.pid,
            "directory": self.dir.to_string_lossy(),
            "started_at": self.started_at,
            "uptime_seconds": if state == "running" {
                now_seconds().saturating_sub(self.started_at)
            } else {
                0
            },
            "exit_code": exit_code,
            "last_error": last_error,
            "finished_at": finished_at,
            "requests": self.requests.load(Ordering::Relaxed),
            "denied": self.denied.load(Ordering::Relaxed),
            "manifest": self.manifest.summary(),
        })
    }

    fn alive(&self) -> bool {
        lock(&self.finished).is_none()
    }

    fn write_line(&self, value: &Value) -> Result<(), PluginError> {
        let mut line = serde_json::to_vec(value)
            .map_err(|_| PluginError::unavailable("plugin request could not be encoded"))?;
        line.push(b'\n');
        let mut stdin = lock(&self.stdin);
        let stdin = stdin
            .as_mut()
            .ok_or_else(|| PluginError::crashed("plugin stdin is closed"))?;
        stdin.write_all(&line)?;
        stdin.flush()?;
        Ok(())
    }

    fn mark(&self, state: &'static str, exit_code: Option<i32>, message: Option<String>) {
        let mut finished = lock(&self.finished);
        if finished.is_none() {
            *finished = Some(Finished {
                state,
                exit_code,
                error: message,
                at: now_seconds(),
            });
        }
    }

    fn kill(&self, reason: &str) {
        self.mark("crashed", None, Some(reason.to_owned()));
        if let Some(stdin) = lock(&self.stdin).take() {
            drop(stdin);
        }
        let mut child = lock(&self.child);
        let _ = child.kill();
        let _ = child.wait();
    }

    fn stop(&self, logs: &LogRing) -> Value {
        self.mark("stopped", None, None);
        if let Some(stdin) = lock(&self.stdin).take() {
            drop(stdin);
        }
        let deadline = Instant::now() + Duration::from_millis(STOP_GRACE_MS);
        let mut exit_code = None;
        loop {
            match lock(&self.child).try_wait() {
                Ok(Some(status)) => {
                    exit_code = status.code();
                    break;
                }
                Ok(None) => {}
                Err(failure) => {
                    logs.push("warn", format!("stop: wait failed: {failure}"));
                    break;
                }
            }
            if Instant::now() >= deadline {
                let mut child = lock(&self.child);
                let _ = child.kill();
                exit_code = child.wait().ok().and_then(|status| status.code());
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        if let Some(finished) = lock(&self.finished).as_mut() {
            finished.exit_code = exit_code;
        }
        logs.push("info", format!("plugin {} stopped", self.plugin_id));
        self.snapshot()
    }
}

pub(crate) struct Manager {
    root: PathBuf,
    config: RuntimeConfig,
    running: Mutex<HashMap<String, Arc<Proc>>>,
    history: Mutex<HashMap<String, Value>>,
    logs: Mutex<HashMap<String, Arc<LogRing>>>,
    start_lock: Mutex<()>,
}

static MANAGERS: OnceLock<Mutex<HashMap<PathBuf, Arc<Manager>>>> = OnceLock::new();

pub(crate) fn manager(root: &Path) -> Arc<Manager> {
    let key = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let registry = MANAGERS.get_or_init(|| Mutex::new(HashMap::new()));
    let mut registry = lock(registry);
    registry
        .entry(key.clone())
        .or_insert_with(|| {
            Arc::new(Manager {
                root: key,
                config: RuntimeConfig::from_env(),
                running: Mutex::new(HashMap::new()),
                history: Mutex::new(HashMap::new()),
                logs: Mutex::new(HashMap::new()),
                start_lock: Mutex::new(()),
            })
        })
        .clone()
}

/// The host-side facts a running plugin may use.
#[derive(Clone)]
pub(crate) struct HostContext {
    pub(crate) db_path: PathBuf,
    pub(crate) live_dir: PathBuf,
    pub(crate) plugin_id: String,
}

impl HostContext {
    pub(crate) fn new(state: &AdminState, plugin_id: &str) -> Self {
        Self {
            db_path: state.db_path.clone(),
            live_dir: crate::admin_live::live_dir(state),
            plugin_id: plugin_id.to_owned(),
        }
    }

    fn actor(&self) -> String {
        format!("plugin:{}", self.plugin_id)
    }
}

impl Manager {
    fn logs_for(&self, plugin_id: &str) -> Arc<LogRing> {
        let mut logs = lock(&self.logs);
        logs.entry(plugin_id.to_owned())
            .or_insert_with(|| Arc::new(LogRing::default()))
            .clone()
    }

    fn require_inside_root(&self, dir: &Path) -> Result<PathBuf, PluginError> {
        let root = std::fs::canonicalize(&self.root)
            .map_err(|_| PluginError::unavailable("plugins root is missing"))?;
        let dir = std::fs::canonicalize(dir).map_err(|_| {
            PluginError::unavailable(format!("plugin directory {} is missing", dir.display()))
        })?;
        if !dir.starts_with(&root) || dir == root {
            return Err(PluginError::escape(
                "plugin directory is outside the plugins root",
            ));
        }
        Ok(dir)
    }

    pub(crate) fn start(
        &self,
        plugin_id: &str,
        dir: &Path,
        ctx: &HostContext,
    ) -> Result<Value, PluginError> {
        let _guard = lock(&self.start_lock);
        if let Some(proc) = lock(&self.running).get(plugin_id).cloned()
            && proc.alive()
        {
            return Ok(proc.snapshot());
        }
        let dir = self.require_inside_root(dir)?;
        let manifest = load_manifest(&dir)?;
        if manifest.id != plugin_id {
            return Err(PluginError::invalid(format!(
                "manifest id {} does not match {plugin_id}",
                manifest.id
            )));
        }
        let entry = resolve_entry(&dir, &manifest.entry)?;
        let logs = self.logs_for(plugin_id);
        let mut command = self.command_for(&manifest, &entry)?;
        command.current_dir(&dir);
        for (key, value) in &manifest.env {
            command.env(key, value);
        }
        command
            .env("ASTRACRAFT_PLUGIN_ID", plugin_id)
            .env("ASTRACRAFT_PLUGIN_DIR", &dir)
            .env("ASTRACRAFT_PLUGIN_ROOT", &self.root)
            .env("PYTHONUTF8", "1")
            .env("PYTHONIOENCODING", "utf-8")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(CREATE_NO_WINDOW);
        }
        let mut child = command
            .spawn()
            .map_err(|failure| PluginError::unavailable(format!("spawn failed: {failure}")))?;
        let pid = child.id();
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| PluginError::unavailable("child stdin is unavailable"))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| PluginError::unavailable("child stdout is unavailable"))?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| PluginError::unavailable("child stderr is unavailable"))?;
        let proc = Arc::new(Proc {
            plugin_id: plugin_id.to_owned(),
            dir: dir.clone(),
            manifest,
            pid,
            started_at: now_seconds(),
            stdin: Mutex::new(Some(stdin)),
            child: Mutex::new(child),
            pending: Mutex::new(HashMap::new()),
            next: AtomicU64::new(1),
            requests: AtomicU64::new(0),
            denied: AtomicU64::new(0),
            finished: Mutex::new(None),
            logs: logs.clone(),
        });
        logs.push("info", format!("plugin {plugin_id} started with pid {pid}"));

        let stderr_logs = logs.clone();
        std::thread::Builder::new()
            .name(format!("plugin-{plugin_id}-stderr"))
            .spawn(move || {
                let reader = BufReader::new(stderr);
                for line in reader.lines() {
                    match line {
                        Ok(line) => stderr_logs.push("stderr", line),
                        Err(_) => break,
                    }
                }
            })
            .ok();

        let reader_proc = proc.clone();
        let reader_ctx = ctx.clone();
        std::thread::Builder::new()
            .name(format!("plugin-{plugin_id}-stdout"))
            .spawn(move || read_stdout(reader_proc, reader_ctx, stdout))
            .ok();

        lock(&self.running).insert(plugin_id.to_owned(), proc.clone());
        lock(&self.history).remove(plugin_id);
        Ok(proc.snapshot())
    }

    fn command_for(&self, manifest: &Manifest, entry: &Path) -> Result<Command, PluginError> {
        let mut command = match manifest.runtime.as_str() {
            "process" => Command::new(entry),
            "python" | "python3" => {
                let python = self.config.python.clone().ok_or_else(|| {
                    PluginError::unavailable(
                        "python interpreter not found (set ASTRACRAFT_PLUGIN_PYTHON)",
                    )
                })?;
                let mut command = Command::new(python);
                command.arg("-u").arg(entry);
                command
            }
            "pwsh" | "powershell" => {
                let shell = self.config.pwsh.clone().ok_or_else(|| {
                    PluginError::unavailable(
                        "pwsh interpreter not found (set ASTRACRAFT_PLUGIN_PWSH)",
                    )
                })?;
                let mut command = Command::new(shell);
                command
                    .args([
                        "-NoProfile",
                        "-NonInteractive",
                        "-ExecutionPolicy",
                        "Bypass",
                        "-File",
                    ])
                    .arg(entry);
                command
            }
            "node" => {
                let node = self.config.node.clone().ok_or_else(|| {
                    PluginError::unavailable(
                        "node interpreter not found (set ASTRACRAFT_PLUGIN_NODE)",
                    )
                })?;
                let mut command = Command::new(node);
                command.arg(entry);
                command
            }
            _ => return Err(PluginError::invalid("unsupported plugin runtime")),
        };
        for arg in &manifest.args {
            command.arg(arg);
        }
        command.env_clear();
        for key in ["PATH", "SYSTEMROOT", "WINDIR", "COMSPEC", "TEMP", "TMP"] {
            if let Some(value) = std::env::var_os(key) {
                command.env(key, value);
            }
        }
        Ok(command)
    }

    pub(crate) fn stop(&self, plugin_id: &str) -> Value {
        let proc = lock(&self.running).remove(plugin_id);
        let logs = self.logs_for(plugin_id);
        let snapshot = match proc {
            Some(proc) => proc.stop(&logs),
            None => self
                .history_status(plugin_id)
                .unwrap_or_else(|| json!({"id": plugin_id, "state": "stopped"})),
        };
        lock(&self.history).insert(plugin_id.to_owned(), snapshot.clone());
        snapshot
    }

    fn history_status(&self, plugin_id: &str) -> Option<Value> {
        lock(&self.history).get(plugin_id).cloned()
    }

    pub(crate) fn status(&self, plugin_id: &str) -> Value {
        if let Some(proc) = lock(&self.running).get(plugin_id).cloned() {
            let snapshot = proc.snapshot();
            if proc.alive() {
                return snapshot;
            }
            lock(&self.history).insert(plugin_id.to_owned(), snapshot.clone());
            return snapshot;
        }
        let history = self.history_status(plugin_id);
        history.unwrap_or_else(|| {
            json!({
                "id": plugin_id,
                "state": "stopped",
                "pid": Value::Null,
            })
        })
    }

    pub(crate) fn logs(&self, plugin_id: &str, limit: usize) -> Vec<Value> {
        self.logs_for(plugin_id).snapshot(limit.clamp(1, 500))
    }

    pub(crate) fn invoke(
        &self,
        plugin_id: &str,
        action: &str,
        params: Value,
        timeout_ms: Option<u64>,
    ) -> Result<Value, PluginError> {
        let proc = lock(&self.running)
            .get(plugin_id)
            .cloned()
            .ok_or_else(|| PluginError::new("plugin_disabled", "plugin is not running"))?;
        if !proc.alive() {
            return Err(PluginError::crashed("plugin process has exited"));
        }
        let timeout = Duration::from_millis(
            timeout_ms
                .unwrap_or(proc.manifest.timeout_ms)
                .clamp(MIN_TIMEOUT_MS, MAX_TIMEOUT_MS),
        );
        let id = format!("host-{}", proc.next.fetch_add(1, Ordering::Relaxed));
        let (sender, receiver) = mpsc::channel();
        lock(&proc.pending).insert(id.clone(), sender);
        let request = json!({
            "id": id,
            "action": action,
            "params": params,
            "timeout_ms": timeout.as_millis() as u64,
        });
        if let Err(failure) = proc.write_line(&request) {
            lock(&proc.pending).remove(&id);
            return Err(failure);
        }
        proc.requests.fetch_add(1, Ordering::Relaxed);
        match receiver.recv_timeout(timeout) {
            Ok(reply) => {
                if reply.get("ok").and_then(Value::as_bool) == Some(true) {
                    Ok(reply.get("result").cloned().unwrap_or(Value::Null))
                } else {
                    let message = reply
                        .get("error")
                        .and_then(|error| error.get("message"))
                        .and_then(Value::as_str)
                        .unwrap_or("plugin reported failure")
                        .to_owned();
                    proc.logs
                        .push("warn", format!("invoke {action}: {message}"));
                    Err(PluginError::new("plugin_action_failed", message))
                }
            }
            Err(RecvTimeoutError::Timeout) => {
                lock(&proc.pending).remove(&id);
                let message = format!("no reply to {action} within {} ms", timeout.as_millis());
                proc.logs.push("error", message.clone());
                proc.kill(&message);
                Err(PluginError::timeout(message))
            }
            Err(RecvTimeoutError::Disconnected) => {
                lock(&proc.pending).remove(&id);
                Err(PluginError::crashed(
                    "plugin process exited during a request",
                ))
            }
        }
    }

    /// Install one zip archive. Every entry is checked before anything is
    /// written; only regular files inside `plugins/` are created.
    pub(crate) fn install_zip(
        &self,
        data: &[u8],
        db_path: &Path,
        actor: &str,
    ) -> Result<Value, PluginError> {
        if data.len() > MAX_ZIP_BYTES {
            return Err(PluginError::invalid("plugin archive is larger than 8 MiB"));
        }
        std::fs::create_dir_all(&self.root)?;
        let staging = self.root.join(".staging").join(format!(
            "{}-{}-{}",
            std::process::id(),
            now_seconds(),
            STAGING_COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        if staging.exists() {
            std::fs::remove_dir_all(&staging)?;
        }
        std::fs::create_dir_all(&staging)?;
        let result = self.install_zip_into(data, &staging, db_path, actor);
        if result.is_err() {
            let _ = std::fs::remove_dir_all(&staging);
        }
        result
    }

    fn install_zip_into(
        &self,
        data: &[u8],
        staging: &Path,
        db_path: &Path,
        actor: &str,
    ) -> Result<Value, PluginError> {
        extract_zip(data, staging)?;
        let manifest = load_manifest(staging)?;
        resolve_entry(staging, &manifest.entry)?;
        let target = self.root.join(&manifest.id);
        if target.exists() {
            return Err(PluginError::new(
                "plugin_version_conflict",
                format!("plugin {} is already installed", manifest.id),
            ));
        }
        std::fs::rename(staging, &target)?;
        self.register(&manifest, &target, db_path, actor, "plugins.install")
    }

    /// Register a directory that already sits inside `plugins/`, for operators
    /// who copy a package by hand.
    pub(crate) fn install_dir(
        &self,
        source: &str,
        db_path: &Path,
        actor: &str,
    ) -> Result<Value, PluginError> {
        let root = std::fs::canonicalize(&self.root)
            .map_err(|_| PluginError::unavailable("plugins root is missing"))?;
        let dir = std::fs::canonicalize(root.join(source))
            .map_err(|_| PluginError::unavailable("source directory is missing"))?;
        if dir == root || !dir.starts_with(&root) {
            return Err(PluginError::escape(
                "source directory is outside the plugins root",
            ));
        }
        if dir.starts_with(root.join(".staging")) {
            return Err(PluginError::escape(
                "staging directories cannot be registered",
            ));
        }
        let manifest = load_manifest(&dir)?;
        resolve_entry(&dir, &manifest.entry)?;
        self.register(&manifest, &dir, db_path, actor, "plugins.register")
    }

    fn register(
        &self,
        manifest: &Manifest,
        dir: &Path,
        db_path: &Path,
        actor: &str,
        audit_action: &str,
    ) -> Result<Value, PluginError> {
        let now = now_seconds();
        let directory = dir
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| manifest.id.clone());
        let record = store::Plugin {
            plugin_id: manifest.id.clone(),
            name: manifest.name.clone(),
            version: manifest.version.clone(),
            permissions: json!(manifest.permissions),
            entry: Some(manifest.entry.clone()),
            directory,
            enabled: false,
            discovered_at: now,
            updated_at: now,
        };
        let connection = open_db(db_path)?;
        store::upsert_plugin(&connection, &record)?;
        store::audit(
            &connection,
            actor,
            "admin",
            audit_action,
            &format!("plugin:{}", manifest.id),
            &json!({"version": manifest.version, "permissions": manifest.permissions}),
            now,
        )?;
        Ok(json!({
            "id": record.plugin_id,
            "name": record.name,
            "version": record.version,
            "directory": record.directory,
            "permissions": manifest.permissions,
            "entry": manifest.entry,
            "enabled": false,
            "state": "stopped",
        }))
    }
}

fn read_stdout(proc: Arc<Proc>, ctx: HostContext, stdout: std::process::ChildStdout) {
    let reader = BufReader::new(stdout);
    for line in reader.lines() {
        match line {
            Ok(line) => handle_plugin_line(&proc, &ctx, &line),
            Err(failure) => {
                proc.logs
                    .push("warn", format!("stdout read failed: {failure}"));
                break;
            }
        }
    }
    let exit_code = lock(&proc.child)
        .try_wait()
        .ok()
        .flatten()
        .and_then(|status| status.code());
    proc.mark("crashed", exit_code, Some("plugin exited".to_owned()));
    // Wake any caller waiting on a reply.
    lock(&proc.pending).clear();
    let state = proc.snapshot();
    proc.logs.push(
        "warn",
        format!(
            "plugin {} exited (code {:?}, state {})",
            proc.plugin_id,
            exit_code,
            state["state"].as_str().unwrap_or("unknown")
        ),
    );
}

fn handle_plugin_line(proc: &Arc<Proc>, ctx: &HostContext, line: &str) {
    let line = line.trim();
    if line.is_empty() {
        return;
    }
    if line.len() > MAX_LINE {
        proc.logs
            .push("warn", "plugin wrote an oversized stdout line");
        return;
    }
    let Ok(value) = serde_json::from_str::<Value>(line) else {
        proc.logs.push("stdout", line);
        return;
    };
    let id = value
        .get("id")
        .and_then(|id| match id {
            Value::String(text) => Some(text.clone()),
            Value::Number(number) => Some(number.to_string()),
            _ => None,
        })
        .unwrap_or_else(|| format!("anon-{}", proc.next.fetch_add(1, Ordering::Relaxed)));

    if let Some(action) = value.get("action").and_then(Value::as_str) {
        let requested: Vec<String> = value
            .get("permissions")
            .and_then(Value::as_array)
            .map(|list| {
                list.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        let params = value.get("params").cloned().unwrap_or(Value::Null);
        proc.requests.fetch_add(1, Ordering::Relaxed);
        let reply = match dispatch_host_action(proc, ctx, action, &requested, &params) {
            Ok(result) => {
                proc.logs.push("rpc", format!("action {action} completed"));
                json!({"id": id, "ok": true, "result": result})
            }
            Err(failure) => {
                if failure.code == "plugin_permission_denied" {
                    proc.denied.fetch_add(1, Ordering::Relaxed);
                    proc.logs.push(
                        "warn",
                        format!("action {action} denied: {}", failure.message),
                    );
                } else {
                    proc.logs.push(
                        "error",
                        format!("action {action} failed: {}", failure.message),
                    );
                }
                json!({
                    "id": id,
                    "ok": false,
                    "error": {"code": failure.code, "message": failure.message},
                })
            }
        };
        if let Err(failure) = proc.write_line(&reply) {
            proc.logs.push(
                "error",
                format!("reply to {action} failed: {}", failure.message),
            );
        }
        return;
    }

    if value.get("ok").is_some() || value.get("result").is_some() || value.get("error").is_some() {
        match lock(&proc.pending).remove(&id) {
            Some(sender) => {
                let _ = sender.send(value);
            }
            None => proc
                .logs
                .push("warn", format!("unexpected plugin reply id {id}")),
        }
        return;
    }
    proc.logs.push("stdout", line);
}

fn required_permissions(action: &str) -> Option<&'static [&'static str]> {
    match action {
        "broadcast_notice" => Some(&[
            "broadcast_notice",
            "announcement.publish",
            "notices.publish",
        ]),
        "grant_item" => Some(&["grant_item", "economy.grant", "players.write"]),
        "query_players" => Some(&["query_players", "players.read"]),
        "room_command" => Some(&["room_command", "rooms.admin"]),
        _ => None,
    }
}

fn authorize(manifest: &Manifest, action: &str, requested: &[String]) -> Result<(), PluginError> {
    let required = required_permissions(action)
        .ok_or_else(|| PluginError::denied(format!("unknown host action {action}")))?;
    for permission in requested {
        if !KNOWN_PERMISSIONS.contains(&permission.as_str()) {
            return Err(PluginError::denied(format!(
                "unknown permission {permission}"
            )));
        }
        if !manifest.permissions.iter().any(|known| known == permission) {
            return Err(PluginError::denied(format!(
                "manifest does not grant {permission}"
            )));
        }
    }
    if !required
        .iter()
        .any(|need| requested.iter().any(|have| have == need))
    {
        return Err(PluginError::denied(format!(
            "request for {action} must declare one of {required:?}"
        )));
    }
    if !required
        .iter()
        .any(|need| manifest.permissions.iter().any(|have| have == need))
    {
        return Err(PluginError::denied(format!(
            "manifest does not grant {action}"
        )));
    }
    Ok(())
}

fn dispatch_host_action(
    proc: &Proc,
    ctx: &HostContext,
    action: &str,
    requested: &[String],
    params: &Value,
) -> Result<Value, PluginError> {
    authorize(&proc.manifest, action, requested)?;
    match action {
        "broadcast_notice" => action_broadcast_notice(ctx, params),
        "grant_item" => action_grant_item(ctx, params),
        "query_players" => action_query_players(ctx, params),
        "room_command" => action_room_command(ctx, params),
        other => Err(PluginError::denied(format!("unknown host action {other}"))),
    }
}

fn param_text(params: &Value, key: &str) -> Option<String> {
    params
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

fn param_u64(params: &Value, keys: &[&str]) -> Option<u64> {
    keys.iter().find_map(|key| {
        params.get(*key).and_then(|value| match value {
            Value::Number(number) => number.as_u64(),
            Value::String(text) => text.parse().ok(),
            _ => None,
        })
    })
}

fn publish_notice(
    ctx: &HostContext,
    title: &str,
    body: &str,
    kind: &str,
    rewards: Value,
) -> Result<store::Notice, PluginError> {
    if title.chars().count() > 200 {
        return Err(PluginError::invalid("notice title is too long"));
    }
    if body.chars().count() > 4_000 {
        return Err(PluginError::invalid("notice body is too long"));
    }
    if !store::NOTICE_KINDS.contains(&kind) {
        return Err(PluginError::invalid("unsupported notice kind"));
    }
    let now = now_seconds();
    let actor = ctx.actor();
    let connection = open_db(&ctx.db_path)?;
    let notice = store::create_notice(&connection, title, body, kind, &rewards, now)?;
    let notice = store::publish_notice(&connection, notice.id, &actor, now)?;
    store::audit(
        &connection,
        &actor,
        "plugin",
        "plugin.notice.publish",
        &format!("plugin:{}", ctx.plugin_id),
        &json!({"notice_id": notice.id, "title": title, "kind": kind}),
        now,
    )?;
    Ok(notice)
}

fn write_notice_outbox(
    ctx: &HostContext,
    notice: &store::Notice,
    scope: &str,
) -> Result<(), PluginError> {
    crate::admin_live::append_json_line(
        &ctx.live_dir.join("notice-outbox.jsonl"),
        &json!({
            "id": crate::admin_live::new_command_id(),
            "type": "notice",
            "payload": {
                "notice_id": notice.id,
                "title": notice.title,
                "body": notice.body_markdown,
                "kind": notice.kind,
                "scope": scope,
            },
            "created_at": now_seconds(),
            "actor": ctx.actor(),
        }),
    )
    .map_err(|_| PluginError::new("plugin_io", "notice outbox is not writable"))
}

fn action_broadcast_notice(ctx: &HostContext, params: &Value) -> Result<Value, PluginError> {
    let title =
        param_text(params, "title").ok_or_else(|| PluginError::invalid("title is required"))?;
    let body = param_text(params, "body").unwrap_or_default();
    let kind = param_text(params, "kind").unwrap_or_else(|| "normal".to_owned());
    let notice = publish_notice(ctx, &title, &body, &kind, json!({}))?;
    write_notice_outbox(ctx, &notice, "broadcast")?;
    Ok(json!({
        "status": "done",
        "notice_id": notice.id,
        "kind": notice.kind,
        "delivery": "published_notice",
        "client_pull": "mailbox_sync",
        "published_at": notice.published_at,
    }))
}

fn action_grant_item(ctx: &HostContext, params: &Value) -> Result<Value, PluginError> {
    let type_id = param_u64(params, &["type_id", "item_id", "id"])
        .filter(|id| *id > 0 && *id <= u64::from(u32::MAX))
        .ok_or_else(|| PluginError::invalid("type_id is required"))?;
    let amount = param_u64(params, &["amount", "count"])
        .unwrap_or(1)
        .clamp(1, 999);
    let title = param_text(params, "title").unwrap_or_else(|| "物品发放".to_owned());
    let body = param_text(params, "body")
        .unwrap_or_else(|| "服务器插件发放了物品，请到邮箱领取。".to_owned());
    let mut items = Map::new();
    items.insert(type_id.to_string(), json!(amount));
    let notice = publish_notice(ctx, &title, &body, "normal", json!({"items": items}))?;
    write_notice_outbox(ctx, &notice, "grant_item")?;
    Ok(json!({
        "status": "queued",
        "delivered": false,
        "notice_id": notice.id,
        "type_id": type_id,
        "amount": amount,
        "note": "published a mailbox notice; the client grants the item when it extracts the mail",
    }))
}

fn action_query_players(ctx: &HostContext, params: &Value) -> Result<Value, PluginError> {
    let limit = param_u64(params, &["limit"]).unwrap_or(20).clamp(1, 50) as u32;
    let query = param_text(params, "query").or_else(|| param_text(params, "q"));
    let connection = open_db(&ctx.db_path)?;
    let (players, total) = store::search_players(&connection, query.as_deref(), false, 0, limit)?;
    let items: Vec<Value> = players
        .iter()
        .map(|player| {
            json!({
                "id": player.id.to_string(),
                "name": player.name,
                "enabled": player.enabled,
                "last_login_at": player.last_login_at,
                "play_seconds": player.play_seconds,
            })
        })
        .collect();
    Ok(json!({"status": "done", "total": total, "items": items}))
}

fn action_room_command(ctx: &HostContext, params: &Value) -> Result<Value, PluginError> {
    let kind =
        param_text(params, "type").ok_or_else(|| PluginError::invalid("type is required"))?;
    if !["kick", "delete_room", "force_spectate"].contains(&kind.as_str()) {
        return Err(PluginError::invalid("unsupported room command"));
    }
    let payload = params.get("payload").cloned().unwrap_or_else(|| json!({}));
    if !payload.is_object() {
        return Err(PluginError::invalid(
            "room command payload must be an object",
        ));
    }
    let command = json!({
        "id": crate::admin_live::new_command_id(),
        "type": kind,
        "payload": payload,
        "created_at": now_seconds(),
        "actor": ctx.actor(),
    });
    crate::admin_live::append_json_line(&ctx.live_dir.join("admin-commands.jsonl"), &command)
        .map_err(|_| PluginError::new("plugin_io", "admin-commands.jsonl is not writable"))?;
    let connection = open_db(&ctx.db_path)?;
    store::audit(
        &connection,
        &ctx.actor(),
        "plugin",
        "plugin.room_command",
        &format!("plugin:{}", ctx.plugin_id),
        &json!({"type": kind, "command_id": command["id"]}),
        now_seconds(),
    )?;
    Ok(json!({
        "status": "queued",
        "delivered": false,
        "command_id": command["id"],
        "command": command,
    }))
}

// ------------------------------------------------------------- zip reading ----

struct ZipEntry {
    name: String,
    method: u16,
    compressed: usize,
    size: u64,
    offset: usize,
    mode: u32,
}

fn le16(data: &[u8], offset: usize) -> Result<u16, PluginError> {
    let bytes = data
        .get(offset..offset + 2)
        .ok_or_else(|| PluginError::invalid("truncated zip archive"))?;
    Ok(u16::from_le_bytes([bytes[0], bytes[1]]))
}

fn le32(data: &[u8], offset: usize) -> Result<u32, PluginError> {
    let bytes = data
        .get(offset..offset + 4)
        .ok_or_else(|| PluginError::invalid("truncated zip archive"))?;
    Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

fn zip_entries(data: &[u8]) -> Result<Vec<ZipEntry>, PluginError> {
    if data.len() < 22 {
        return Err(PluginError::invalid("zip archive is too small"));
    }
    let mut eocd = None;
    let start = data.len().saturating_sub(22 + 65_535);
    for offset in (start..=data.len() - 22).rev() {
        if le32(data, offset).ok() == Some(0x0605_4b50) {
            eocd = Some(offset);
            break;
        }
    }
    let eocd = eocd.ok_or_else(|| PluginError::invalid("zip end-of-directory is missing"))?;
    let count = le16(data, eocd + 10)? as usize;
    let directory_offset = le32(data, eocd + 16)? as usize;
    let directory_size = le32(data, eocd + 12)? as usize;
    if count == 0 || count > MAX_ZIP_ENTRIES {
        return Err(PluginError::invalid("zip entry count is out of range"));
    }
    if directory_offset
        .checked_add(directory_size)
        .filter(|end| *end <= data.len())
        .is_none()
    {
        return Err(PluginError::invalid("zip directory is truncated"));
    }
    let mut entries = Vec::with_capacity(count);
    let mut cursor = directory_offset;
    for _ in 0..count {
        if le32(data, cursor)? != 0x0201_4b50 {
            return Err(PluginError::invalid("zip directory entry is invalid"));
        }
        let method = le16(data, cursor + 10)?;
        let compressed = le32(data, cursor + 20)? as usize;
        let size = u64::from(le32(data, cursor + 24)?);
        let name_len = le16(data, cursor + 28)? as usize;
        let extra_len = le16(data, cursor + 30)? as usize;
        let comment_len = le16(data, cursor + 32)? as usize;
        let mode = le32(data, cursor + 38)? >> 16;
        let offset = le32(data, cursor + 42)? as usize;
        let name_bytes = data
            .get(cursor + 46..cursor + 46 + name_len)
            .ok_or_else(|| PluginError::invalid("zip entry name is truncated"))?;
        let name = String::from_utf8_lossy(name_bytes).into_owned();
        entries.push(ZipEntry {
            name,
            method,
            compressed,
            size,
            offset,
            mode,
        });
        cursor = cursor + 46 + name_len + extra_len + comment_len;
    }
    Ok(entries)
}

/// Normalise an archive path and reject absolute paths, drive letters, `..`,
/// and empty components.
fn safe_zip_path(name: &str) -> Result<Vec<String>, PluginError> {
    let name = name.replace('\\', "/");
    if name.starts_with('/') || name.contains('\0') {
        return Err(PluginError::escape(format!(
            "zip entry {name} escapes the plugin"
        )));
    }
    if name.len() >= 2 && name.as_bytes()[1] == b':' {
        return Err(PluginError::escape(format!(
            "zip entry {name} escapes the plugin"
        )));
    }
    let mut parts = Vec::new();
    for part in name.split('/') {
        if part.is_empty() || part == "." {
            continue;
        }
        if part == ".." {
            return Err(PluginError::escape(format!(
                "zip entry {name} escapes the plugin"
            )));
        }
        parts.push(part.to_owned());
    }
    if parts.is_empty() {
        return Err(PluginError::invalid("zip entry has an empty path"));
    }
    Ok(parts)
}

fn extract_zip(data: &[u8], dest: &Path) -> Result<(), PluginError> {
    use flate2::read::DeflateDecoder;

    let entries = zip_entries(data)?;
    let mut total = 0u64;
    for entry in entries {
        if entry.name.ends_with('/') {
            continue;
        }
        let file_type = entry.mode & 0o170_000;
        if file_type != 0 && file_type != 0o100_000 {
            return Err(PluginError::escape(format!(
                "zip entry {} is not a regular file",
                entry.name
            )));
        }
        let parts = safe_zip_path(&entry.name)?;
        if entry.size > MAX_UNPACKED_BYTES {
            return Err(PluginError::invalid("zip entry is too large"));
        }
        total += entry.size;
        if total > MAX_UNPACKED_BYTES {
            return Err(PluginError::invalid("zip archive expands beyond 16 MiB"));
        }
        if le32(data, entry.offset)? != 0x0403_4b50 {
            return Err(PluginError::invalid("zip local header is invalid"));
        }
        let name_len = le16(data, entry.offset + 26)? as usize;
        let extra_len = le16(data, entry.offset + 28)? as usize;
        let start = entry.offset + 30 + name_len + extra_len;
        let compressed = data
            .get(start..start + entry.compressed)
            .ok_or_else(|| PluginError::invalid("zip entry data is truncated"))?;
        let bytes = match entry.method {
            0 => compressed.to_vec(),
            8 => {
                let mut output = Vec::with_capacity(entry.size as usize);
                DeflateDecoder::new(compressed)
                    .take(MAX_UNPACKED_BYTES)
                    .read_to_end(&mut output)
                    .map_err(|_| PluginError::invalid("zip entry cannot be inflated"))?;
                output
            }
            _ => return Err(PluginError::invalid("unsupported zip compression method")),
        };
        if bytes.len() as u64 != entry.size {
            return Err(PluginError::invalid(
                "zip entry size does not match its header",
            ));
        }
        let mut target = dest.to_path_buf();
        for part in &parts[..parts.len() - 1] {
            target.push(part);
        }
        std::fs::create_dir_all(&target)?;
        target.push(&parts[parts.len() - 1]);
        std::fs::write(&target, bytes)?;
    }
    Ok(())
}

fn decode_base64(text: &str) -> Option<Vec<u8>> {
    let mut output = Vec::with_capacity(text.len() * 3 / 4);
    let mut buffer = 0u32;
    let mut bits = 0u32;
    for byte in text.bytes() {
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            b'=' | b'\r' | b'\n' | b' ' | b'\t' => continue,
            _ => return None,
        };
        buffer = (buffer << 6) | u32::from(value);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            output.push((buffer >> bits) as u8);
            buffer &= (1 << bits) - 1;
        }
    }
    Some(output)
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

/// Take the first file part out of a `multipart/form-data` body so a normal
                                                                            fn multipart_body<'a>(body: &'a [u8], content_type: &str) -> Option<&'a [u8]> {
    let boundary = content_type
        .split("boundary=")
        .nth(1)?
        .trim()
        .trim_matches('"');
    if boundary.is_empty() {
        return None;
    }
    let delimiter = format!("--{boundary}");
    let start = find_subslice(body, delimiter.as_bytes())? + delimiter.len();
    let header_end = start + find_subslice(&body[start..], b"\r\n\r\n")? + 4;
    let close = format!("\r\n{delimiter}");
    let end = header_end + find_subslice(&body[header_end..], close.as_bytes())?;
    Some(&body[header_end..end])
}

// ------------------------------------------------------------------- HTTP ----

pub(crate) fn router() -> Router<Arc<AdminState>> {
    Router::new()
        .route(
            "/plugins/install",
            post(install_plugin).layer(DefaultBodyLimit::max(MAX_ZIP_BYTES + 1024 * 1024)),
        )
        .route("/plugins/{id}/start", post(start_plugin))
        .route("/plugins/{id}/stop", post(stop_plugin))
        .route("/plugins/{id}/status", get(plugin_status))
        .route("/plugins/{id}/logs", get(plugin_logs))
        .route("/plugins/{id}/invoke", post(invoke_plugin))
}

pub(crate) fn error_response(failure: PluginError) -> Response {
    let status = match failure.code {
        "plugin_not_found" => StatusCode::NOT_FOUND,
        "plugin_permission_denied" => StatusCode::FORBIDDEN,
        "plugin_timeout" | "plugin_version_conflict" => StatusCode::CONFLICT,
        "plugin_manifest_invalid"
        | "plugin_path_escape"
        | "plugin_runtime_unavailable"
        | "plugin_io"
        | "plugin_disabled" => StatusCode::BAD_REQUEST,
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    };
    error(status, failure.code, &failure.message)
}

fn record_json(plugin: &store::Plugin) -> Value {
    json!({
        "id": plugin.plugin_id,
        "name": plugin.name,
        "version": plugin.version,
        "permissions": plugin.permissions,
        "entry": plugin.entry,
        "directory": plugin.directory,
        "enabled": plugin.enabled,
        "discovered_at": plugin.discovered_at,
        "updated_at": plugin.updated_at,
    })
}

fn load_record(db_path: &Path, plugin_id: &str) -> Result<store::Plugin, Response> {
    let connection = open_db(db_path).map_err(store_error)?;
    store::plugin(&connection, plugin_id).map_err(|failure| match failure {
        StoreError::NotFound => error(
            StatusCode::NOT_FOUND,
            "plugin_not_found",
            "plugin is not registered; scan or install it first",
        ),
        other => store_error(other),
    })
}

pub(crate) async fn set_enabled(
    state: &Arc<AdminState>,
    actor: &Actor,
    plugin_id: &str,
    enabled: bool,
) -> Result<Json<Value>, Response> {
    if !actor.role.can_manage_content() {
        return Err(forbidden("plugins"));
    }
    let record = load_record(&state.db_path, plugin_id)?;
    let manager = manager(&state.plugins_root);
    let dir = state.plugins_root.join(&record.directory);
    let runtime = if enabled {
        let context = HostContext::new(state, plugin_id);
        let manager = manager.clone();
        let id = plugin_id.to_owned();
        blocking(move || manager.start(&id, &dir, &context))
            .await?
            .map_err(error_response)?
    } else {
        let manager = manager.clone();
        let id = plugin_id.to_owned();
        blocking(move || manager.stop(&id)).await?
    };
    let runtime_state = runtime["state"].clone();

    // Persist the new state only after the runtime change succeeded, so a
    // failed start never claims the plugin is enabled.
    let db_path = state.db_path.clone();
    let name = actor.name.clone();
    let role = actor.role.as_str();
    let id = plugin_id.to_owned();
    let plugin = blocking(move || -> Result<store::Plugin, StoreError> {
        let connection = open_db(&db_path)?;
        let plugin = store::set_plugin_enabled(&connection, &id, enabled, now_seconds())?;
        store::audit(
            &connection,
            &name,
            role,
            if enabled {
                "plugin.enable"
            } else {
                "plugin.disable"
            },
            &format!("plugin:{id}"),
            &json!({"enabled": enabled, "runtime_state": runtime_state}),
            now_seconds(),
        )?;
        Ok(plugin)
    })
    .await?;
    let plugin = match plugin {
        Ok(plugin) => plugin,
        Err(failure) => {
            if enabled {
                let manager = manager.clone();
                let id = plugin_id.to_owned();
                let _ = blocking(move || manager.stop(&id)).await;
            }
            return Err(store_error(failure));
        }
    };
    Ok(Json(json!({
        "plugin": record_json(&plugin),
        "runtime": runtime,
        "enabled": plugin.enabled,
    })))
}

pub(crate) fn status_for(state: &AdminState, plugin_id: &str) -> Value {
    manager(&state.plugins_root).status(plugin_id)
}

pub(crate) fn stop_registered(state: &AdminState, plugin_id: &str) -> Value {
    manager(&state.plugins_root).stop(plugin_id)
}

/// Start every enabled plugin whose manifest sets `autostart`.
pub(crate) fn autostart(state: &AdminState) -> usize {
    let Ok(plugins) = state.with_admin(|connection| store::plugins(connection)) else {
        eprintln!("administrator plugin autostart list is unavailable");
        return 0;
    };
    let manager = manager(&state.plugins_root);
    let mut started = 0;
    for plugin in plugins {
        if !plugin.enabled {
            continue;
        }
        let dir = state.plugins_root.join(&plugin.directory);
        let Ok(manifest) = load_manifest(&dir) else {
            continue;
        };
        if !manifest.autostart {
            continue;
        }
        let context = HostContext::new(state, &plugin.plugin_id);
        if manager.start(&plugin.plugin_id, &dir, &context).is_ok() {
            started += 1;
        }
    }
    started
}

async fn start_plugin(
    State(state): State<Arc<AdminState>>,
    Extension(actor): Extension<Actor>,
    UrlPath(plugin_id): UrlPath<String>,
) -> Result<Json<Value>, Response> {
    set_enabled(&state, &actor, &plugin_id, true).await
}

async fn stop_plugin(
    State(state): State<Arc<AdminState>>,
    Extension(actor): Extension<Actor>,
    UrlPath(plugin_id): UrlPath<String>,
) -> Result<Json<Value>, Response> {
    set_enabled(&state, &actor, &plugin_id, false).await
}

async fn plugin_status(
    State(state): State<Arc<AdminState>>,
    Extension(actor): Extension<Actor>,
    UrlPath(plugin_id): UrlPath<String>,
) -> Result<Json<Value>, Response> {
    if !actor.role.can_manage_content() {
        return Err(forbidden("plugins"));
    }
    let mut status = status_for(&state, &plugin_id);
    if let Ok(record) = load_record(&state.db_path, &plugin_id) {
        status["enabled"] = json!(record.enabled);
        status["name"] = json!(record.name);
        status["version"] = json!(record.version);
        status["directory"] = json!(record.directory);
        status["permissions"] = record.permissions;
    }
    Ok(Json(status))
}

#[derive(Deserialize)]
struct LogsQuery {
    limit: Option<usize>,
}

async fn plugin_logs(
    State(state): State<Arc<AdminState>>,
    Extension(actor): Extension<Actor>,
    UrlPath(plugin_id): UrlPath<String>,
    query: Result<Query<LogsQuery>, axum::extract::rejection::QueryRejection>,
) -> Result<Json<Value>, Response> {
    if !actor.role.can_manage_content() {
        return Err(forbidden("plugins"));
    }
    let limit = query.ok().and_then(|query| query.0.limit).unwrap_or(200);
    let items = manager(&state.plugins_root).logs(&plugin_id, limit);
    Ok(Json(json!({
        "id": plugin_id,
        "items": items,
        "total": items.len(),
        "limit": limit.clamp(1, 500),
    })))
}

#[derive(Deserialize)]
struct InvokeRequest {
    action: String,
    #[serde(default)]
    params: Value,
    timeout_ms: Option<u64>,
}

async fn invoke_plugin(
    State(state): State<Arc<AdminState>>,
    Extension(actor): Extension<Actor>,
    UrlPath(plugin_id): UrlPath<String>,
    payload: Result<Json<InvokeRequest>, axum::extract::rejection::JsonRejection>,
) -> Result<Json<Value>, Response> {
    if !actor.role.can_manage_content() {
        return Err(forbidden("plugins"));
    }
    let Json(request) = payload.map_err(json_rejection)?;
    let manager = manager(&state.plugins_root);
    let result = blocking(move || {
        manager.invoke(
            &plugin_id,
            &request.action,
            request.params,
            request.timeout_ms,
        )
    })
    .await?;
    Ok(Json(match result {
        Ok(result) => json!({"ok": true, "result": result}),
        Err(failure) => return Err(error_response(failure)),
    }))
}

#[derive(Deserialize, Default)]
struct InstallRequest {
    source_dir: Option<String>,
    zip_base64: Option<String>,
}

async fn install_plugin(
    State(state): State<Arc<AdminState>>,
    Extension(actor): Extension<Actor>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<Value>, Response> {
    if !actor.role.can_manage_content() {
        return Err(forbidden("plugins"));
    }
    if body.is_empty() {
        return Err(error(
            StatusCode::BAD_REQUEST,
            "plugin_manifest_invalid",
            "install needs a zip body or JSON source_dir",
        ));
    }
    let content_type = headers
        .get(axum::http::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .to_owned();
    let request: InstallRequest = if content_type.contains("application/json") {
        serde_json::from_slice(&body).map_err(|_| {
            error(
                StatusCode::BAD_REQUEST,
                "plugin_manifest_invalid",
                "install JSON must contain source_dir or zip_base64",
            )
        })?
    } else {
        InstallRequest {
            source_dir: None,
            zip_base64: Some(String::new()),
        }
    };
    let upload = if content_type.contains("multipart/form-data") {
        multipart_body(&body, &content_type)
            .ok_or_else(|| {
                error(
                    StatusCode::BAD_REQUEST,
                    "plugin_manifest_invalid",
                    "multipart upload must contain one zip file part",
                )
            })?
            .to_vec()
    } else {
        body.to_vec()
    };
    let manager = manager(&state.plugins_root);
    let db_path = state.db_path.clone();
    let actor_name = actor.name.clone();
    let registered = if let Some(source) = request.source_dir {
        blocking(move || manager.install_dir(&source, &db_path, &actor_name)).await?
    } else if content_type.contains("application/json") {
        let encoded = request.zip_base64.unwrap_or_default();
        let bytes = decode_base64(&encoded).ok_or_else(|| {
            error(
                StatusCode::BAD_REQUEST,
                "plugin_manifest_invalid",
                "zip_base64 is not valid base64",
            )
        })?;
        blocking(move || manager.install_zip(&bytes, &db_path, &actor_name)).await?
    } else {
        let bytes = upload;
        blocking(move || manager.install_zip(&bytes, &db_path, &actor_name)).await?
    };
    let plugin = registered.map_err(error_response)?;
    Ok(Json(json!({"ok": true, "plugin": plugin})))
}


