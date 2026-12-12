//! Host CPU, memory and disk figures for the overview page.
//!
//! A handful of OS calls keeps this out of the dependency graph: the server
//! already ships a heavy physics stack, and the panel only needs three numbers.

use std::time::Duration;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Resources {
    pub cpu_percent: Option<f64>,
    pub memory_total_bytes: Option<u64>,
    pub memory_used_bytes: Option<u64>,
    pub disk_mount: Option<String>,
    pub disk_total_bytes: Option<u64>,
    pub disk_free_bytes: Option<u64>,
}

impl Resources {
    pub fn memory_percent(&self) -> Option<f64> {
        match (self.memory_used_bytes, self.memory_total_bytes) {
            (Some(used), Some(total)) if total > 0 => {
                Some((used as f64 / total as f64 * 100.0 * 10.0).round() / 10.0)
            }
            _ => None,
        }
    }
}

/// Sample the host. Blocks for ~200 ms while the CPU counters advance.
pub fn collect() -> Resources {
    collect_platform()
}

#[cfg(windows)]
fn collect_platform() -> Resources {
    let memory = win::memory();
    let disk = win::disk();
    let cpu = win::cpu_percent(Duration::from_millis(200));
    Resources {
        cpu_percent: cpu,
        memory_total_bytes: memory.map(|m| m.0),
        memory_used_bytes: memory.map(|m| m.1),
        disk_mount: disk.as_ref().map(|d| d.0.clone()),
        disk_total_bytes: disk.as_ref().map(|d| d.1),
        disk_free_bytes: disk.as_ref().map(|d| d.2),
    }
}

#[cfg(not(windows))]
fn collect_platform() -> Resources {
    let memory = std::fs::read_to_string("/proc/meminfo")
        .ok()
        .and_then(|text| parse_meminfo(&text));
    let cpu = std::fs::read_to_string("/proc/stat")
        .ok()
        .and_then(|first| {
            let before = parse_proc_stat(&first)?;
            std::thread::sleep(Duration::from_millis(200));
            let after = parse_proc_stat(&std::fs::read_to_string("/proc/stat").ok()?)?;
            cpu_percent(before, after)
        });
    #[cfg(any(target_os = "linux", target_os = "android"))]
    let disk = unix_disk();
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    let disk: Option<(String, u64, u64)> = None;
    Resources {
        cpu_percent: cpu,
        memory_total_bytes: memory.map(|m| m.0),
        memory_used_bytes: memory.map(|m| m.1),
        disk_mount: disk.as_ref().map(|d| d.0.clone()),
        disk_total_bytes: disk.as_ref().map(|d| d.1),
        disk_free_bytes: disk.as_ref().map(|d| d.2),
    }
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn unix_disk() -> Option<(String, u64, u64)> {
    use std::os::unix::ffi::OsStrExt;

    let path = std::env::current_dir().ok()?;
    let path_c = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut info = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: the path is NUL-terminated and statvfs initializes info on success.
    if unsafe { libc::statvfs(path_c.as_ptr(), info.as_mut_ptr()) } != 0 {
        return None;
    }
    // SAFETY: statvfs succeeded and initialized the struct.
    let info = unsafe { info.assume_init() };
    let unit = info.f_frsize as u64;
    Some((
        path.to_string_lossy().into_owned(),
        info.f_blocks as u64 * unit,
        info.f_bfree as u64 * unit,
    ))
}

/// `(total, used)` from `/proc/meminfo`, in bytes.
#[cfg_attr(windows, allow(dead_code))]
pub fn parse_meminfo(text: &str) -> Option<(u64, u64)> {
    let mut total = None;
    let mut available = None;
    for line in text.lines() {
        let mut parts = line.split_whitespace();
        let key = parts.next()?;
        let value: u64 = parts.next()?.parse().ok()?;
        match key {
            "MemTotal:" => total = Some(value * 1024),
            "MemAvailable:" => available = Some(value * 1024),
            _ => {}
        }
    }
    let total = total?;
    let available = available.unwrap_or(0);
    Some((total, total.saturating_sub(available)))
}

/// `(busy, total)` jiffies from the aggregate `cpu` line of `/proc/stat`.
#[cfg_attr(windows, allow(dead_code))]
pub fn parse_proc_stat(text: &str) -> Option<(u64, u64)> {
    let line = text.lines().find(|line| line.starts_with("cpu "))?;
    let values: Vec<u64> = line
        .split_whitespace()
        .skip(1)
        .filter_map(|value| value.parse().ok())
        .collect();
    if values.len() < 4 {
        return None;
    }
    let idle = values[3] + values.get(4).copied().unwrap_or(0);
    let total: u64 = values.iter().sum();
    Some((total.saturating_sub(idle), total))
}

/// Delta-based CPU percentage between two `(busy, total)` samples.
#[cfg_attr(windows, allow(dead_code))]
pub fn cpu_percent(before: (u64, u64), after: (u64, u64)) -> Option<f64> {
    let busy = after.0.checked_sub(before.0)?;
    let total = after.1.checked_sub(before.1)?;
    if total == 0 {
        return None;
    }
    Some((busy as f64 / total as f64 * 100.0 * 10.0).round() / 10.0)
}

#[cfg(windows)]
mod win {
    use super::cpu_percent as ratio;
    use std::time::Duration;

    #[repr(C)]
    #[derive(Default)]
    pub struct FileTime {
        pub low: u32,
        pub high: u32,
    }

    impl FileTime {
        fn ticks(&self) -> u64 {
            (u64::from(self.high) << 32) | u64::from(self.low)
        }
    }

    #[repr(C)]
    #[derive(Default)]
    struct MemoryStatusEx {
        length: u32,
        memory_load: u32,
        total_phys: u64,
        avail_phys: u64,
        total_page_file: u64,
        avail_page_file: u64,
        total_virtual: u64,
        avail_virtual: u64,
        avail_extended_virtual: u64,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GlobalMemoryStatusEx(buffer: *mut MemoryStatusEx) -> i32;
        fn GetSystemTimes(idle: *mut FileTime, kernel: *mut FileTime, user: *mut FileTime) -> i32;
        fn GetDiskFreeSpaceExW(
            directory: *const u16,
            free_to_caller: *mut u64,
            total: *mut u64,
            total_free: *mut u64,
        ) -> i32;
    }

    pub fn memory() -> Option<(u64, u64)> {
        let mut status = MemoryStatusEx {
            length: size_of::<MemoryStatusEx>() as u32,
            ..Default::default()
        };
        // SAFETY: the struct is fully initialised and only read back.
        if unsafe { GlobalMemoryStatusEx(&mut status) } == 0 {
            return None;
        }
        Some((
            status.total_phys,
            status.total_phys.saturating_sub(status.avail_phys),
        ))
    }

    fn sample() -> Option<(u64, u64)> {
        let mut idle = FileTime::default();
        let mut kernel = FileTime::default();
        let mut user = FileTime::default();
        // SAFETY: three distinct out-parameters owned by this frame.
        if unsafe { GetSystemTimes(&mut idle, &mut kernel, &mut user) } == 0 {
            return None;
        }
        let busy = (kernel.ticks() + user.ticks()).saturating_sub(idle.ticks());
        Some((busy, kernel.ticks() + user.ticks()))
    }

    pub fn cpu_percent(interval: Duration) -> Option<f64> {
        let before = sample()?;
        std::thread::sleep(interval);
        let after = sample()?;
        ratio(before, after).map(|percent| percent.clamp(0.0, 100.0))
    }

    pub fn disk() -> Option<(String, u64, u64)> {
        use std::os::windows::ffi::OsStrExt;

        let drive = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".to_owned());
        let mount = format!("{drive}\\");
        let wide: Vec<u16> = std::ffi::OsStr::new(&mount)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let mut free_to_caller = 0u64;
        let mut total = 0u64;
        let mut total_free = 0u64;
        // SAFETY: `wide` is NUL terminated and out-pointers are valid.
        if unsafe {
            GetDiskFreeSpaceExW(&wide[0], &mut free_to_caller, &mut total, &mut total_free)
        } == 0
        {
            return None;
        }
        Some((mount, total, total_free))
    }
}


