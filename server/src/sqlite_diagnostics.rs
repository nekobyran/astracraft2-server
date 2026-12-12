//! Opt-in, path-free diagnostics for SQLite's Unix VFS errors.

#[cfg(any(target_os = "android", test))]
use std::fmt;

#[cfg(any(target_os = "android", test))]
#[derive(Clone, Copy)]
struct Event {
    code: i32,
    stage: &'static str,
    errno: Option<i32>,
    line: Option<u32>,
    path: Option<PathAssessment>,
}

#[cfg(any(target_os = "android", test))]
#[derive(Clone, Copy)]
struct PathAssessment {
    kind: &'static str,
    root: &'static str,
    parent: &'static str,
}

#[cfg(any(target_os = "android", test))]
fn assess_path(expected: Option<&str>, observed: &str) -> PathAssessment {
    let (parent, name) = observed.rsplit_once('/').unwrap_or(("", observed));
    let sidecar = |candidate: &str, stem: &str| {
        [("-journal", "journal"), ("-wal", "wal"), ("-shm", "shm")]
            .into_iter()
            .find_map(|(suffix, kind)| {
                (candidate.strip_suffix(suffix) == Some(stem)).then_some(kind)
            })
    };
    let (kind, relation) = match expected {
        Some(expected) => {
            let (expected_parent, expected_name) =
                expected.rsplit_once('/').unwrap_or(("", expected));
            let kind = if observed == expected {
                "main"
            } else if let Some(kind) = sidecar(observed, expected) {
                kind
            } else if name == expected_name {
                "main_name_other_directory"
            } else if sidecar(name, expected_name).is_some() {
                "sidecar_name_other_directory"
            } else if name.starts_with("etilqs_") {
                "sqlite_temp"
            } else {
                "other"
            };
            let relation = if parent == expected_parent {
                "exact"
            } else {
                "different_text"
            };
            (kind, relation)
        }
        None if name.starts_with("etilqs_") => ("sqlite_temp", "unknown"),
        None => ("unknown", "unknown"),
    };
    let root = if observed.starts_with("/data/user/") || observed.starts_with("/data/user_de/") {
        "android_user_data"
    } else if observed.starts_with("/data/data/") {
        "android_app_data"
    } else {
        match observed
            .strip_prefix('/')
            .and_then(|path| path.split('/').next())
        {
            Some("data") => "data",
            Some("data_mirror") => "android_data_mirror",
            Some("storage" | "sdcard" | "mnt") => "storage",
            Some("proc") => "proc",
            Some("dev") => "device",
            Some(_) => "absolute_other",
            None if observed.is_empty() => "empty",
            _ => "relative",
        }
    };
    PathAssessment {
        kind,
        root,
        parent: relation,
    }
}

#[cfg(any(target_os = "android", test))]
fn parse_event(code: i32, message: &str) -> Event {
    let unknown = Event {
        code,
        stage: "unknown",
        errno: None,
        line: None,
        path: None,
    };
    let Some(rest) = message.strip_prefix("os_unix.c:") else {
        return unknown;
    };
    let Some((line, rest)) = rest.split_once(": (") else {
        return unknown;
    };
    if line.is_empty() || !line.bytes().all(|b| b.is_ascii_digit()) {
        return unknown;
    }
    let Some((errno, rest)) = rest.split_once(") ") else {
        return unknown;
    };
    let Ok(errno) = errno.parse::<i32>() else {
        return unknown;
    };
    let Some((stage, _)) = rest.split_once('(') else {
        return unknown;
    };
    let stage = match stage {
        "open" => "open",
        "openDirectory" => "openDirectory",
        "lstat" => "lstat",
        "readlink" => "readlink",
        "fstat" => "fstat",
        "getcwd" => "getcwd",
        _ => return unknown,
    };
    Event {
        code,
        stage,
        errno: Some(errno),
        line: line.parse().ok(),
        path: None,
    }
}

#[cfg(any(target_os = "android", test))]
impl fmt::Display for Event {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, " sqlite_vfs_stage={} sqlite_vfs_errno=", self.stage)?;
        match self.errno {
            Some(errno) => write!(f, "{errno}")?,
            None => f.write_str("unknown")?,
        }
        write!(f, " sqlite_vfs_code={}", self.code)?;
        if let Some(path) = self.path {
            if let Some(line) = self.line {
                write!(f, " sqlite_vfs_line={line}")?;
            }
            write!(
                f,
                " sqlite_vfs_file={} sqlite_vfs_root={} sqlite_vfs_parent={}",
                path.kind, path.root, path.parent
            )?;
        }
        Ok(())
    }
}

#[cfg(target_os = "android")]
mod android {
    use super::{Event, assess_path, parse_event};
    use std::cell::{Cell, RefCell};
    use std::ffi::{CStr, CString, c_char, c_int, c_void};
    use std::fmt;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicI32, Ordering};

    const DISABLED: i32 = -1;
    static CONFIG_STATUS: AtomicI32 = AtomicI32::new(DISABLED);
    thread_local! {
        static LAST: Cell<Option<Event>> = const { Cell::new(None) };
        static EXPECTED_DATABASE: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
    }

    fn last_event() -> Option<Event> {
        LAST.try_with(Cell::get).ok().flatten()
    }

    #[link(name = "log")]
    unsafe extern "C" {
        fn __android_log_write(
            priority: c_int,
            tag: *const c_char,
            message: *const c_char,
        ) -> c_int;
    }

    pub(crate) fn log_fixed_event(stage: &'static str, category: &'static str) {
        if CONFIG_STATUS.load(Ordering::Acquire) != 0 {
            return;
        }
        let message = CString::new(format!("{stage}: {category}"))
            .expect("static diagnostic labels contain no NUL");
        unsafe { __android_log_write(5, c"AstracraftSQLite".as_ptr(), message.as_ptr()) };
    }

    pub(crate) fn log_database_path_state(path: &Path) {
        if CONFIG_STATUS.load(Ordering::Acquire) != 0 {
            return;
        }
        let state = match path.canonicalize() {
            Ok(canonical) if canonical == path => "canonical",
            Ok(_) => "resolves_to_different_path",
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => "missing",
            Err(_) => "unavailable",
        };
        log_fixed_event("expected database path", state);
    }

    pub(crate) fn log_storage_error(stage: &'static str, error: &rusqlite::Error) {
        if CONFIG_STATUS.load(Ordering::Acquire) != 0 {
            return;
        }
        let mut detail = match error {
            rusqlite::Error::SqliteFailure(failure, _) => format!(
                "{stage}: sqlite primary={} extended={}",
                failure.extended_code & 0xff,
                failure.extended_code
            ),
            _ => format!("{stage}: SQLite query or result error"),
        };
        if let rusqlite::Error::SqliteFailure(failure, _) = error
            && failure.extended_code & 0xff == rusqlite::ffi::SQLITE_CANTOPEN
            && let Some(event) = last_event()
        {
            use std::fmt::Write;
            let _ = write!(detail, "{event}");
        }
        let message = CString::new(detail).expect("static label and numeric error code");
        // Android's log retains just the operation and codes, never the SQLite message.
        unsafe { __android_log_write(5, c"AstracraftSQLite".as_ptr(), message.as_ptr()) };
    }

    unsafe extern "C" fn on_log(_context: *mut c_void, code: c_int, message: *const c_char) {
        if code & 0xff != rusqlite::ffi::SQLITE_CANTOPEN {
            return;
        }
        let text = if message.is_null() {
            ""
        } else {
            // SQLite owns the NUL-terminated message for this callback only.
            unsafe { CStr::from_ptr(message) }.to_str().unwrap_or("")
        };
        let mut parsed = parse_event(code, text);
        if parsed.stage == "open"
            && let Some((_, rest)) = text.split_once(") open(")
            && let Some((path, _)) = rest.rsplit_once(") - ")
        {
            // Only classify text on the SQLite thread. Opening a raw file here
            // could release the process's SQLite locks when the handle closes.
            parsed.path = EXPECTED_DATABASE
                .try_with(|expected| {
                    let expected = expected.try_borrow().ok();
                    let expected = expected
                        .as_deref()
                        .and_then(Option::as_deref)
                        .and_then(Path::to_str);
                    assess_path(expected, path)
                })
                .ok();
        }
        let _ = LAST.try_with(|last| {
            if parsed.stage != "unknown" || last.get().is_none_or(|event| event.stage == "unknown")
            {
                last.set(Some(parsed));
            }
        });
    }

    pub(crate) fn enable() {
        if CONFIG_STATUS.load(Ordering::Acquire) != DISABLED {
            return;
        }
        let status = unsafe {
            rusqlite::ffi::sqlite3_config(
                rusqlite::ffi::SQLITE_CONFIG_LOG,
                on_log as unsafe extern "C" fn(*mut c_void, c_int, *const c_char),
                std::ptr::null_mut::<c_void>(),
            )
        };
        CONFIG_STATUS.store(status, Ordering::Release);
    }

    fn clear_with_path(path: Option<&Path>) {
        if CONFIG_STATUS.load(Ordering::Acquire) == 0 {
            EXPECTED_DATABASE.with(|expected| expected.replace(path.map(Path::to_path_buf)));
            LAST.with(|last| last.set(None));
        }
    }

    pub(crate) fn clear() {
        clear_with_path(None);
    }

    pub(crate) fn clear_for_database(path: &Path) {
        clear_with_path(Some(path));
    }

    pub(crate) fn append(f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let status = CONFIG_STATUS.load(Ordering::Acquire);
        if status == DISABLED {
            return Ok(());
        }
        if status != 0 {
            return write!(
                f,
                " sqlite_log_config={status} sqlite_vfs_stage=unknown sqlite_vfs_errno=unknown sqlite_vfs_code=unknown"
            );
        }
        match last_event() {
            Some(event) => write!(f, "{event}"),
            None => f.write_str(
                " sqlite_vfs_stage=unknown sqlite_vfs_errno=unknown sqlite_vfs_code=unknown",
            ),
        }
    }
}

#[cfg(target_os = "android")]
pub(crate) use android::{
    append, clear, clear_for_database, enable, log_database_path_state, log_fixed_event,
    log_storage_error,
};

pub(crate) fn report_storage_error(
    _stage: &'static str,
    error: rusqlite::Error,
) -> rusqlite::Error {
    #[cfg(target_os = "android")]
    log_storage_error(_stage, &error);
    error
}


