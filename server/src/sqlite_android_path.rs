//! Preserve the app-visible pathname of the installed player's database.

use std::ffi::{CStr, CString, c_char, c_int};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path};
use std::sync::OnceLock;

use rusqlite::ffi;

type FullPath =
    unsafe extern "C" fn(*mut ffi::sqlite3_vfs, *const c_char, c_int, *mut c_char) -> c_int;

struct AppDatabase {
    path: CString,
    default_full_path: FullPath,
}

static DATABASE: OnceLock<AppDatabase> = OnceLock::new();
static REGISTERED: OnceLock<Result<(), c_int>> = OnceLock::new();

/// The bundled Unix VFS can replace an app-visible Android directory alias
/// with one absent from this process's mount namespace. Use the known existing
/// name for this file only. SQLite still handles open, locks, and sidecars.
pub(crate) fn keep_existing_database_path(path: &Path) -> io::Result<()> {
    if !path.is_absolute() || path.components().any(|part| part == Component::ParentDir) {
        return Ok(());
    }
    match path.symlink_metadata() {
        Ok(metadata) if metadata.is_file() => {}
        // Use the platform VFS for a new database or a user-supplied link.
        Ok(_) => return Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    }
    let path = CString::new(path.as_os_str().as_bytes())?;
    if DATABASE
        .get()
        .is_some_and(|registered| registered.path != path)
    {
        return Err(io::Error::other(
            "embedded database path changed after startup",
        ));
    }
    let result = REGISTERED.get_or_init(|| unsafe {
        let base = ffi::sqlite3_vfs_find(std::ptr::null());
        let mut vfs = *base.as_ref().ok_or(ffi::SQLITE_NOTFOUND)?;
        let default_full_path = vfs.xFullPathname.ok_or(ffi::SQLITE_NOTFOUND)?;
        // Publish the immutable callback data before making the VFS visible.
        DATABASE
            .set(AppDatabase {
                path,
                default_full_path,
            })
            .map_err(|_| ffi::SQLITE_MISUSE)?;
        vfs.pNext = std::ptr::null_mut();
        vfs.zName = c"astracraft-android".as_ptr();
        vfs.xFullPathname = Some(app_full_path);
        // SQLite retains the pointer for the life of the process. The other
        // function pointers and pAppData are from the built-in process VFS.
        let registered = Box::into_raw(Box::new(vfs));
        let result = ffi::sqlite3_vfs_register(registered, 1);
        if result != ffi::SQLITE_OK {
            drop(Box::from_raw(registered));
            return Err(result);
        }
        Ok(())
    });
    match result {
        Ok(()) => {
            crate::sqlite_diagnostics::log_fixed_event("embedded database pathname", "kept");
            Ok(())
        }
        Err(code) => Err(io::Error::other(format!(
            "SQLite VFS registration code {code}"
        ))),
    }
}

unsafe extern "C" fn app_full_path(
    vfs: *mut ffi::sqlite3_vfs,
    filename: *const c_char,
    capacity: c_int,
    output: *mut c_char,
) -> c_int {
    let Some(database) = DATABASE.get() else {
        return ffi::SQLITE_MISUSE;
    };
    // SQLite calls xFullPathname with a NUL-terminated input and a separate
    // output buffer of `capacity` bytes.
    let filename_bytes = unsafe { CStr::from_ptr(filename) };
    if filename_bytes != database.path.as_c_str() {
        return unsafe { (database.default_full_path)(vfs, filename, capacity, output) };
    }
    let bytes = filename_bytes.to_bytes_with_nul();
    if capacity <= 0 || bytes.len() > capacity as usize {
        return ffi::SQLITE_CANTOPEN;
    }
    unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), output.cast::<u8>(), bytes.len()) };
    ffi::SQLITE_OK
}
