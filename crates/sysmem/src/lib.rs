#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

pub mod limits;
pub mod pressure;
mod sync;

pub use limits::{available, effective_total, mem_available};
pub use pressure::{Pressure, PressureReading, Trust, pressure, watch_pressure};
pub use sync::{NoFullSync, full_sync_unsupported, plain_fsyncs_in_process, plain_fsyncs_on_this_thread, sync_file, sync_folder, sync_folder_with};

/// The memory this computer has (bytes), read once per process without native calls: physical RAM, held on Linux and
/// Android to the memory limit of the process's cgroup when that is smaller (a container, a Flatpak, a systemd scope).
/// `None`: the platform didn't say (or no platform, on the web).
pub fn total_memory() -> Option<u64> {
    // (read once: on macOS, FreeBSD and Windows it is a process to run)
    static RAM: std::sync::OnceLock<Option<u64>> = std::sync::OnceLock::new();
    *RAM.get_or_init(read_total_memory)
}

fn read_total_memory() -> Option<u64> {
    // (Android is not `target_os = "linux"`)
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        effective_total()
    }
    #[cfg(target_os = "macos")]
    {
        let out = std::process::Command::new("/usr/sbin/sysctl").args(["-n", "hw.memsize"]).output().ok()?;
        String::from_utf8_lossy(&out.stdout).trim().parse().ok()
    }
    #[cfg(target_os = "freebsd")]
    {
        let out = std::process::Command::new("/sbin/sysctl").args(["-n", "hw.physmem"]).output().ok()?;
        String::from_utf8_lossy(&out.stdout).trim().parse().ok()
    }
    #[cfg(windows)]
    {
        // (no native call: CIM through PowerShell, once per process)
        use std::os::windows::process::CommandExt;
        // CREATE_NO_WINDOW: no console flashes up from the desktop app
        let out = std::process::Command::new("powershell")
            .args(["-NoProfile", "-NonInteractive", "-Command", "(Get-CimInstance Win32_ComputerSystem).TotalPhysicalMemory"])
            .creation_flags(0x0800_0000)
            .output()
            .ok()?;
        String::from_utf8_lossy(&out.stdout).trim().parse().ok()
    }
    #[cfg(not(any(target_os = "linux", target_os = "android", target_os = "macos", target_os = "freebsd", windows)))]
    {
        None
    }
}

/// Physical memory other programs don't hold right now (bytes); `None` where it can't be told (macOS, the web).
pub fn free_memory() -> Option<u64> {
    #[cfg(windows)]
    {
        windows::free_memory()
    }
    #[cfg(not(windows))]
    {
        available()
    }
}

pub fn release_free_memory() -> usize {
    #[cfg(target_os = "macos")]
    {
        macos::release()
    }
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        glibc::release()
    }
    #[cfg(target_os = "android")]
    {
        bionic::release()
    }
    #[cfg(not(any(target_os = "macos", target_os = "android", all(target_os = "linux", target_env = "gnu"))))]
    {
        0
    }
}

pub fn fsync(file: &std::fs::File) -> std::io::Result<()> {
    #[cfg(target_os = "macos")]
    {
        macos::fsync(file)
    }
    #[cfg(not(target_os = "macos"))]
    {
        file.sync_all()
    }
}

pub fn lower_thread_priority() -> bool {
    #[cfg(windows)]
    {
        windows::lower()
    }
    #[cfg(not(windows))]
    {
        false
    }
}

pub fn lowest_thread_priority() -> bool {
    #[cfg(windows)]
    {
        windows::lowest()
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// Nice 10 or higher on Linux/Android, lowest on Windows: for sync work built ahead of a request.
pub fn background_thread_priority() -> bool {
    #[cfg(windows)]
    {
        windows::lowest()
    }
    #[cfg(any(target_os = "android", all(target_os = "linux", target_env = "gnu")))]
    {
        priority::lower()
    }
    #[cfg(not(any(windows, target_os = "android", all(target_os = "linux", target_env = "gnu"))))]
    {
        false
    }
}

pub fn free_disk_space(path: &std::path::Path) -> Option<u64> {
    let mut at = Some(path);
    while let Some(p) = at {
        if p.is_dir() {
            break;
        }
        at = p.parent();
    }
    let dir = at.filter(|p| !p.as_os_str().is_empty())?;
    #[cfg(windows)]
    {
        windows::free_space(dir)
    }
    #[cfg(all(not(windows), not(target_arch = "wasm32")))]
    {
        df_free(dir)
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = dir;
        None
    }
}

#[cfg(all(not(windows), not(target_arch = "wasm32")))]
fn df_free(dir: &std::path::Path) -> Option<u64> {
    let out = std::process::Command::new("df").arg("-Pk").arg(dir).output().ok()?;
    if !out.status.success() {
        return None;
    }
    parse_df(&String::from_utf8_lossy(&out.stdout))
}

#[cfg_attr(any(windows, target_arch = "wasm32"), allow(dead_code))]
fn parse_df(text: &str) -> Option<u64> {
    let line = text.lines().nth(1)?;
    let kib: u64 = line.split_whitespace().nth(3)?.parse().ok()?;
    kib.checked_mul(1024)
}

#[cfg(any(target_os = "android", all(target_os = "linux", target_env = "gnu")))]
#[allow(unsafe_code)]
mod priority {
    use std::ffi::c_int;

    const BACKGROUND_NICE: c_int = 10;
    const PRIO_PROCESS: c_int = 0;

    unsafe extern "C" {
        fn getpriority(which: c_int, who: u32) -> c_int;
        fn setpriority(which: c_int, who: u32, prio: c_int) -> c_int;
    }

    pub fn lower() -> bool {
        // SAFETY: both calls take integers only. PRIO_PROCESS with who = 0 targets
        // the calling thread on Linux and Android. A read of -1 (error or valid
        // nice value) still leaves setpriority to report whether it succeeded.
        unsafe { getpriority(PRIO_PROCESS, 0) >= BACKGROUND_NICE || setpriority(PRIO_PROCESS, 0, BACKGROUND_NICE) == 0 }
    }

    #[test]
    fn already_idle_thread_stays_idle() {
        std::thread::spawn(|| {
            // SAFETY: same as above, confined to this disposable thread.
            unsafe {
                assert_eq!(setpriority(PRIO_PROCESS, 0, 19), 0);
                assert!(super::background_thread_priority());
                assert_eq!(getpriority(PRIO_PROCESS, 0), 19);
            }
        })
        .join()
        .unwrap();
    }
}

#[cfg(target_os = "android")]
#[allow(unsafe_code)]
mod bionic {
    use std::ffi::c_int;

    const M_PURGE_ALL: c_int = -104;
    const M_PURGE: c_int = -101;

    unsafe extern "C" {
        fn mallopt(param: c_int, value: c_int) -> c_int;
    }

    pub fn release() -> usize {
        // SAFETY: `mallopt` is a documented, thread-safe bionic function (malloc.h, every API
        // level); M_PURGE (API 28) and M_PURGE_ALL (API 34) only return already-free pages to the
        // system. It takes no pointers, reads and writes no memory we own, and an option this
        // Android does not know is refused with 0, nothing else.
        let all = unsafe { mallopt(M_PURGE_ALL, 0) };
        let released = if all != 0 {
            all
        } else {
            // SAFETY: as above.
            unsafe { mallopt(M_PURGE, 0) }
        };
        usize::from(released != 0)
    }
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
#[allow(unsafe_code)]
mod glibc {
    unsafe extern "C" {
        fn malloc_trim(pad: usize) -> std::ffi::c_int;
    }

    pub fn release() -> usize {
        // SAFETY: `malloc_trim` is a documented, thread-safe glibc function (malloc.h, glibc 2.0+;
        // trimming every arena since 2.8). It only returns already-free pages to the system: it
        // takes no pointers, reads and writes no memory we own, and has no failure mode beyond
        // releasing nothing.
        let released = unsafe { malloc_trim(0) };
        usize::from(released != 0)
    }
}

#[cfg(windows)]
#[allow(unsafe_code)]
mod windows {
    use std::ffi::c_void;

    const BELOW_NORMAL: i32 = -1;
    const LOWEST: i32 = -2;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentThread() -> *mut c_void;
        fn SetThreadPriority(thread: *mut c_void, priority: i32) -> i32;
    }

    pub fn lower() -> bool {
        // SAFETY: both are documented, thread-safe kernel32 functions. `GetCurrentThread` returns a
        // constant pseudo handle for the calling thread (never null, never closed), which is what
        // `SetThreadPriority` takes; the priority is a documented constant. Neither reads or writes
        // memory we own, and a failure only leaves the priority as it was.
        unsafe { SetThreadPriority(GetCurrentThread(), BELOW_NORMAL) != 0 }
    }

    pub fn lowest() -> bool {
        // SAFETY: as in `lower`: documented, thread-safe kernel32 functions on the calling thread's
        // pseudo handle with a documented priority constant; a failure leaves the priority as it was.
        unsafe { SetThreadPriority(GetCurrentThread(), LOWEST) != 0 }
    }

    /// `MEMORYSTATUSEX`.
    #[repr(C)]
    struct MemoryStatus {
        length: u32,
        load: u32,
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
        fn GlobalMemoryStatusEx(status: *mut MemoryStatus) -> i32;
    }

    pub fn free_memory() -> Option<u64> {
        let mut s = MemoryStatus {
            length: std::mem::size_of::<MemoryStatus>() as u32,
            load: 0,
            total_phys: 0,
            avail_phys: 0,
            total_page_file: 0,
            avail_page_file: 0,
            total_virtual: 0,
            avail_virtual: 0,
            avail_extended_virtual: 0,
        };
        // SAFETY: `GlobalMemoryStatusEx` is a documented, thread-safe kernel32 function. `s` is a live
        // `MEMORYSTATUSEX` of this frame with its length set, as the function requires; it only writes
        // into it and keeps nothing.
        let ok = unsafe { GlobalMemoryStatusEx(&mut s) } != 0;
        ok.then_some(s.avail_phys)
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetDiskFreeSpaceExW(dir: *const u16, free_to_caller: *mut u64, total: *mut u64, total_free: *mut u64) -> i32;
    }

    pub fn free_space(dir: &std::path::Path) -> Option<u64> {
        use std::os::windows::ffi::OsStrExt;
        if dir.as_os_str().encode_wide().any(|c| c == 0) {
            return None;
        }
        let wide: Vec<u16> = dir.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
        let mut free = 0u64;
        // SAFETY: `GetDiskFreeSpaceExW` is a documented, thread-safe kernel32 function. `wide` is a
        // NUL-terminated UTF-16 string (no NUL inside, checked above) that lives for the whole call;
        // `free` is a live, aligned u64 owned by this frame that it writes; the other two out
        // pointers are null, which the function allows. Nothing is kept after it returns.
        let ok = unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut free, std::ptr::null_mut(), std::ptr::null_mut()) } != 0;
        ok.then_some(free)
    }
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
mod macos {
    use std::os::fd::AsRawFd;

    unsafe extern "C" {
        #[link_name = "fsync"]
        fn c_fsync(fd: std::ffi::c_int) -> std::ffi::c_int;
        fn malloc_zone_pressure_relief(zone: *mut std::ffi::c_void, goal: usize) -> usize;
    }

    pub fn release() -> usize {
        // SAFETY: `malloc_zone_pressure_relief` is a documented, thread-safe libSystem function
        // (malloc/malloc.h). A null zone means "every zone" and a goal of 0 means "as much as
        // possible". It only returns already-free pages to the system: it reads and writes no
        // memory we own, takes no pointers we must keep alive, and has no failure mode beyond
        // releasing 0 bytes.
        unsafe { malloc_zone_pressure_relief(std::ptr::null_mut(), 0) }
    }

    pub fn fsync(file: &std::fs::File) -> std::io::Result<()> {
        loop {
            // SAFETY: `fsync` (libSystem, unistd.h) takes a file descriptor by value and touches no
            // memory of ours. The descriptor is open for the whole call: `file` is borrowed.
            if unsafe { c_fsync(file.as_raw_fd()) } == 0 {
                return Ok(());
            }
            let e = std::io::Error::last_os_error();
            if e.kind() != std::io::ErrorKind::Interrupted {
                return Err(e);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::release_free_memory;

    #[test]
    fn the_free_space_of_the_drive_of_a_folder_is_known() {
        let dir = std::env::temp_dir();
        let free = super::free_disk_space(&dir);
        assert!(free.is_some_and(|b| b > 0), "{free:?}");
        assert_eq!(super::free_disk_space(&dir.join("no-such-folder/below")).is_some(), free.is_some());
        assert_eq!(super::free_disk_space(std::path::Path::new("")), None);
    }

    #[test]
    fn df_output_is_read_or_refused() {
        let ok = "Filesystem 1024-blocks Used Available Capacity Mounted on\n/dev/x 1000 400 600 40% /my drive\n";
        assert_eq!(super::parse_df(ok), Some(600 * 1024));
        for bad in ["", "header only", "h\n/dev/x 1 2", "h\n/dev/x 1 2 -5 9%", "h\n/dev/x 1 2 99999999999999999999 1%"] {
            assert_eq!(super::parse_df(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn freed_large_blocks_can_be_released_and_memory_stays_usable() {
        let blocks: Vec<Vec<u8>> = (0..8).map(|i| vec![i as u8; 16 << 20]).collect();
        let sum: u64 = blocks.iter().map(|b| u64::from(b[b.len() - 1])).sum();
        assert_eq!(sum, (0..8u64).sum());
        drop(blocks);
        let released = release_free_memory();
        if cfg!(not(any(target_os = "macos", all(target_os = "linux", target_env = "gnu")))) {
            assert_eq!(released, 0);
        }
        let again = vec![7u8; 16 << 20];
        assert_eq!(again[again.len() - 1], 7);
    }

    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    #[test]
    fn glibc_releases_what_worker_threads_freed() {
        drop(vec![1u8; 20 << 20]);
        let workers: Vec<_> = (0..4)
            .map(|t| {
                std::thread::spawn(move || {
                    let blocks: Vec<Vec<u8>> = (0..6).map(|i| vec![(t * 6 + i) as u8; 12 << 20]).collect();
                    let kept = vec![t as u8; 4096];
                    (blocks.iter().map(|b| u64::from(b[b.len() - 1])).sum::<u64>(), kept)
                })
            })
            .collect();
        let done: Vec<(u64, Vec<u8>)> = workers.into_iter().filter_map(|h| h.join().ok()).collect();
        assert_eq!(done.iter().map(|d| d.0).sum::<u64>(), (0..24u64).sum());
        assert_eq!(release_free_memory(), 1, "freed arena pages were returned");
        drop(done);
        let again = vec![9u8; 12 << 20];
        assert_eq!(again[again.len() - 1], 9);
    }

    #[test]
    fn lowered_threads_keep_working() {
        {
            let (changed, sum) = std::thread::spawn(|| (super::lowest_thread_priority(), (0..1000u64).sum::<u64>())).join().unwrap();
            assert_eq!(sum, 499_500);
            assert_eq!(changed, cfg!(windows));
        }
        {
            let (changed, again, sum) = std::thread::spawn(|| {
                let changed = super::lower_thread_priority();
                let again = super::lower_thread_priority();
                (changed, again, (0..1000u64).sum::<u64>())
            })
            .join()
            .unwrap();
            assert_eq!(sum, 499_500);
            assert_eq!(changed, cfg!(windows));
            assert_eq!(again, cfg!(windows));
        }
        {
            let (changed, sum) = std::thread::spawn(|| (super::background_thread_priority(), (0..1000u64).sum::<u64>())).join().unwrap();
            assert_eq!(sum, 499_500);
            assert_eq!(changed, cfg!(any(windows, target_os = "android", all(target_os = "linux", target_env = "gnu"))));
        }
    }

    #[test]
    fn fsync_flushes_an_open_file_and_reports_errors() {
        use std::io::Write;
        let p = std::env::temp_dir().join(format!("lc-sysmem-fsync-{}", std::process::id()));
        let mut f = std::fs::File::create(&p).unwrap();
        f.write_all(b"data").unwrap();
        super::fsync(&f).unwrap();
        assert_eq!(std::fs::read(&p).unwrap(), b"data");
        let _ = std::fs::remove_file(&p);
        if let Ok(d) = std::fs::File::open(std::env::temp_dir()) {
            let _ = super::fsync(&d);
        }
    }
}
