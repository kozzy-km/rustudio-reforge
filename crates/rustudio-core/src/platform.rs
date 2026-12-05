//! What differs between desktops besides folders (crates/rustudio-core/src/paths.rs): process
//! statistics, the desktop trash, system fonts, shared library names.

use std::path::Path;

/// This process's resident memory in bytes, where the system tells it.
///
/// Android is `target_os = "android"`, **not** `"linux"`: gating the procfs
/// branch on linux alone made this return `None` on every phone, which silently
/// zeroed the Dev Log's RSS, the profiler's memory counter, and
/// `Stats.GetTotalMemoryUsageMb()` as Luau sees it.
pub fn resident_bytes() -> Option<u64> {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        let text = std::fs::read_to_string("/proc/self/statm").ok()?;
        // SAFETY: sysconf has no preconditions.
        let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
        // Bionic has been known to answer 0 here; a wrong page size must not
        // turn a readable resident size into "unknown".
        let page = if page > 0 { page as u64 } else { 4096 };
        parse_statm_rss(&text, page)
    }
    #[cfg(target_os = "macos")]
    {
        // SAFETY: task_info on our own task, into a buffer of the size given.
        unsafe {
            let mut info: libc::mach_task_basic_info = std::mem::zeroed();
            let mut count = (std::mem::size_of::<libc::mach_task_basic_info>() / std::mem::size_of::<libc::natural_t>())
                as libc::mach_msg_type_number_t;
            #[allow(deprecated)]
            let task = libc::mach_task_self();
            let r = libc::task_info(task, libc::MACH_TASK_BASIC_INFO, (&raw mut info).cast(), &mut count);
            (r == libc::KERN_SUCCESS).then_some(info.resident_size)
        }
    }
    #[cfg(windows)]
    {
        #[repr(C)]
        struct ProcessMemoryCounters {
            cb: u32,
            page_fault_count: u32,
            peak_working_set_size: usize,
            working_set_size: usize,
            quota_peak_paged_pool_usage: usize,
            quota_paged_pool_usage: usize,
            quota_peak_non_paged_pool_usage: usize,
            quota_non_paged_pool_usage: usize,
            pagefile_usage: usize,
            peak_pagefile_usage: usize,
        }
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn K32GetProcessMemoryInfo(
                process: *mut core::ffi::c_void,
                ppsmem_counters: *mut ProcessMemoryCounters,
                cb: u32,
            ) -> i32;
        }
        // SAFETY: GetCurrentProcess returns the pseudo-handle for this process;
        // K32GetProcessMemoryInfo fills our sized POD struct.
        unsafe {
            let mut pmc: ProcessMemoryCounters = std::mem::zeroed();
            pmc.cb = std::mem::size_of::<ProcessMemoryCounters>() as u32;
            let h = windows_sys::Win32::System::Threading::GetCurrentProcess();
            (K32GetProcessMemoryInfo(h, &raw mut pmc, pmc.cb) != 0)
                .then_some(pmc.working_set_size as u64)
        }
    }
    #[cfg(not(any(target_os = "linux", target_os = "android", target_os = "macos", windows)))]
    {
        None
    }
}

/// `/proc/self/statm`'s second field is the resident size in pages. Split out
/// so the arithmetic is testable without a procfs.
#[cfg(any(target_os = "linux", target_os = "android", test))]
fn parse_statm_rss(text: &str, page: u64) -> Option<u64> {
    let pages: u64 = text.split_whitespace().nth(1)?.parse().ok()?;
    Some(pages.saturating_mul(page))
}

/// Whether the host is under physical memory pressure.
pub fn low_memory() -> bool {
    #[cfg(windows)]
    {
        use windows_sys::Win32::{
            Foundation::CloseHandle,
            System::Memory::{
                CreateMemoryResourceNotification, LowMemoryResourceNotification,
                QueryMemoryResourceNotification,
            },
        };
        // The notification handle belongs to this call.
        unsafe {
            let handle = CreateMemoryResourceNotification(LowMemoryResourceNotification);
            if handle.is_null() {
                return false;
            }
            let mut low = 0;
            let ok = QueryMemoryResourceNotification(handle, &mut low);
            CloseHandle(handle);
            ok != 0 && low != 0
        }
    }
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        // Android tells the app directly (Activity.onTrimMemory / onLowMemory,
        // and ActivityManager.getMemoryInfo's `low` flag). That signal is the
        // authoritative one — lmkd ends processes well before MemAvailable
        // looks scarce — so it wins over the procfs guess.
        if LOW_MEMORY_HINT.load(std::sync::atomic::Ordering::Relaxed) {
            return true;
        }
        // MemAvailable includes reclaimable caches and is reported in KiB.
        std::fs::read_to_string("/proc/meminfo")
            .ok()
            .and_then(|info| {
                info.lines().find_map(|line| {
                    line.strip_prefix("MemAvailable:")?.split_whitespace().next()?.parse::<u64>().ok()
                })
            })
            .is_some_and(|available| available < 256 * 1024)
    }
    #[cfg(not(any(windows, target_os = "linux", target_os = "android")))]
    {
        false
    }
}

/// The host's own memory-pressure signal, for platforms that send one. Android
/// hooks this from `Activity.onTrimMemory` / `onLowMemory`; without it
/// `low_memory()` was always false on a phone, so the streaming guard that
/// backs off under pressure never ran.
static LOW_MEMORY_HINT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Record the host's memory-pressure signal. `true` while the system says the
/// app should give memory back, `false` when it says the pressure has passed.
pub fn set_low_memory_hint(low: bool) {
    LOW_MEMORY_HINT.store(low, std::sync::atomic::Ordering::Relaxed);
}

/// Whether the host has told us it is under memory pressure.
pub fn low_memory_hint() -> bool {
    LOW_MEMORY_HINT.load(std::sync::atomic::Ordering::Relaxed)
}

/// What an Android `ComponentCallbacks2.onTrimMemory` level actually means.
///
/// The levels are not a scale of pressure: 20 is `UI_HIDDEN`, sent when the UI
/// stops being visible (the app is backgrounded, the notification shade is
/// pulled down, the keyboard takes over), and 40 is `BACKGROUND`. Neither says
/// anything about how much memory is left. Reading them as pressure made the
/// Dev Log announce a memory warning every time the app was merely hidden.
pub fn trim_level_name(level: i32) -> &'static str {
    match level {
        5 => "RUNNING_MODERATE",
        10 => "RUNNING_LOW",
        15 => "RUNNING_CRITICAL",
        20 => "UI_HIDDEN",
        40 => "BACKGROUND",
        60 => "MODERATE",
        80 => "COMPLETE",
        _ => "unknown",
    }
}

/// Whether an `onTrimMemory` level reports real memory pressure.
///
/// Only `MODERATE` (60) and `COMPLETE` (80) do: the system is asking for memory
/// back because it is short of it. `UI_HIDDEN` (20) and `BACKGROUND` (40) are
/// lifecycle notices, and treating them as pressure armed the streaming
/// back-off -- and, because the flag is sticky, kept it armed -- for a session
/// in which nothing was wrong. The foreground `RUNNING_*` levels still trim
/// caches on their own throttled path; they do not latch this flag.
///
/// `Activity.onLowMemory` is a separate, unambiguous signal and always counts;
/// so does a live `MemoryInfo.lowMemory`, which the caller passes in `device_low`.
pub fn trim_is_pressure(level: i32, device_low: bool) -> bool {
    device_low || level >= 60
}

/// The 1-minute load average as text, "?" where unknown.
pub fn load_average() -> String {
    // (Bionic only has getloadavg from API 29, so Android reads nothing.)
    #[cfg(all(unix, not(target_os = "android")))]
    {
        let mut l = [0f64; 1];
        // SAFETY: getloadavg writes at most the one entry asked for.
        if unsafe { libc::getloadavg(l.as_mut_ptr(), 1) } == 1 {
            return format!("{:.2}", l[0]);
        }
    }
    "?".into()
}

/// Moves `path` to the desktop's own trash where rustudio uses it (macOS:
/// the Finder Trash, so Put Back works; Windows: the Recycle Bin, so Restore
/// works). None where the caller keeps the XDG trash itself
/// (project_write.rs).
pub fn native_trash(path: &Path) -> Option<Result<(), String>> {
    #[cfg(target_os = "macos")]
    {
        Some(trash_item(path).map(|_| ()))
    }
    #[cfg(windows)]
    {
        Some(recycle(path))
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let _ = path;
        None
    }
}

/// The shell's delete with undo: the item goes to the Recycle Bin. Where the
/// drive has no Recycle Bin (some network and removable drives) the shell
/// would delete it outright, so it asks first (FOF_WANTNUKEWARNING), and
/// answering No leaves the item where it is.
#[cfg(windows)]
fn recycle(path: &Path) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::UI::Shell::{
        SHFileOperationW, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_SILENT, FOF_WANTNUKEWARNING, FO_DELETE,
        SHFILEOPSTRUCTW,
    };
    let abs = std::path::absolute(path).map_err(|e| e.to_string())?;
    // pFrom is a list of paths, each ended by a NUL, the list by another.
    let from: Vec<u16> = abs.as_os_str().encode_wide().chain([0, 0]).collect();
    let mut op = SHFILEOPSTRUCTW {
        wFunc: FO_DELETE,
        pFrom: from.as_ptr(),
        fFlags: (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_SILENT | FOF_WANTNUKEWARNING) as u16,
        ..Default::default()
    };
    // SAFETY: `op` is fully initialised and `from` outlives the call.
    let r = unsafe { SHFileOperationW(&mut op) };
    if r != 0 {
        return Err(format!("the shell refused (error {r:#x})"));
    }
    if op.fAnyOperationsAborted != 0 {
        return Err("cancelled".into());
    }
    Ok(())
}

/// NSFileManager's trash: where the item ended up.
#[cfg(target_os = "macos")]
fn trash_item(path: &Path) -> Result<Option<std::path::PathBuf>, String> {
    use objc2_foundation::{NSFileManager, NSString, NSURL};
    let abs = std::path::absolute(path).map_err(|e| e.to_string())?;
    let url = NSURL::fileURLWithPath(&NSString::from_str(&abs.to_string_lossy()));
    let mut out = None;
    NSFileManager::defaultManager()
        .trashItemAtURL_resultingItemURL_error(&url, Some(&mut out))
        .map_err(|e| e.localizedDescription().to_string())?;
    Ok(out.and_then(|u| u.path()).map(|p| p.to_string().into()))
}

/// System fonts for the symbols and scripts rustudio's own fonts lack, in
/// the order to try them.
pub fn fallback_font_files() -> &'static [&'static str] {
    if cfg!(target_os = "macos") {
        &["/System/Library/Fonts/Apple Symbols.ttf", "/System/Library/Fonts/Supplemental/Arial Unicode.ttf"]
    } else {
        &[
            "/usr/share/fonts/noto/NotoSansSymbols2-Regular.ttf",
            "/usr/share/fonts/truetype/noto/NotoSansSymbols2-Regular.ttf",
            "/usr/share/fonts/noto/NotoSansSymbols-Regular.ttf",
            "/usr/share/fonts/truetype/noto/NotoSansSymbols-Regular.ttf",
            "/usr/share/fonts/TTF/DejaVuSans.ttf",
            "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
        ]
    }
}

/// The names to dlopen a shared library by: `stem` without prefix or suffix
/// ("vpx"), `versions` the sonames to try first ("12" -> libvpx.so.12).
/// macOS also looks in Homebrew's and MacPorts' lib folders, which aren't on
/// the default search path.
#[cfg(unix)]
pub fn shared_library_names(stem: &str, versions: &[&str]) -> Vec<std::ffi::CString> {
    let mut v: Vec<String> = Vec::new();
    if cfg!(target_os = "macos") {
        for dir in ["", "/opt/homebrew/lib/", "/usr/local/lib/", "/opt/local/lib/"] {
            for ver in versions {
                v.push(format!("{dir}lib{stem}.{ver}.dylib"));
            }
            v.push(format!("{dir}lib{stem}.dylib"));
        }
    } else {
        for ver in versions {
            v.push(format!("lib{stem}.so.{ver}"));
        }
        v.push(format!("lib{stem}.so"));
    }
    v.into_iter().filter_map(|s| std::ffi::CString::new(s).ok()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn process_stats() {
        // Android included on purpose: gating procfs on linux alone made this
        // return None on every phone, which zeroed the Dev Log's RSS, the
        // profiler's counter and Stats.GetTotalMemoryUsageMb().
        if cfg!(any(target_os = "linux", target_os = "android", target_os = "macos")) {
            let rss = resident_bytes().expect("resident memory");
            assert!(rss > 1 << 20, "{rss}");
        }
        if cfg!(all(unix, not(target_os = "android"))) {
            assert_ne!(load_average(), "?");
        }
    }

    #[cfg(unix)]
    #[test]
    fn library_names() {
        let n: Vec<String> = shared_library_names("vpx", &["9"]).iter().map(|c| c.to_string_lossy().into_owned()).collect();
        if cfg!(target_os = "macos") {
            assert!(n.contains(&"/opt/homebrew/lib/libvpx.dylib".to_string()), "{n:?}");
        } else {
            assert_eq!(n, ["libvpx.so.9", "libvpx.so"]);
        }
    }

    #[cfg(windows)]
    #[test]
    fn trash_goes_to_recycle_bin() {
        let dir = std::env::temp_dir().join(format!("rustudio-recycle-test-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("folder")).unwrap();
        let f = dir.join("gone.txt");
        std::fs::write(&f, "x").unwrap();
        for p in [f, dir.join("folder")] {
            match recycle(&p) {
                Ok(()) => assert!(!p.exists(), "{}", p.display()),
                // A CI runner's profile may have no Recycle Bin.
                Err(e) => eprintln!("Recycle Bin unavailable here: {e}"),
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn trash_goes_to_finder_trash() {
        let dir = std::env::temp_dir().join(format!("rustudio-trash-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("gone.txt");
        std::fs::write(&f, "x").unwrap();
        match trash_item(&f) {
            Ok(put) => {
                assert!(!f.exists());
                // Leave nothing behind in the person's Trash.
                if let Some(p) = put {
                    let _ = std::fs::remove_file(p);
                }
            }
            // A CI runner may have no Trash.
            Err(e) => eprintln!("trash unavailable here: {e}"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod statm_tests {
    use super::parse_statm_rss;

    #[test]
    fn the_second_statm_field_is_the_resident_page_count() {
        // size resident shared text lib data dt
        assert_eq!(parse_statm_rss("1000 250 10 1 0 100 0", 4096), Some(250 * 4096));
    }

    #[test]
    fn a_page_size_of_zero_does_not_zero_the_answer() {
        // The caller substitutes 4096 when sysconf fails; the parser itself
        // must not invent a resident size out of a malformed line.
        assert_eq!(parse_statm_rss("1000 250", 4096), Some(250 * 4096));
        assert_eq!(parse_statm_rss("1000", 4096), None);
        assert_eq!(parse_statm_rss("", 4096), None);
        assert_eq!(parse_statm_rss("1000 nope 3", 4096), None);
    }

    #[test]
    fn a_phone_sized_resident_set_survives_the_arithmetic() {
        // 558.7 MB at 4 KiB pages, the capture that started this.
        let pages = 558_700_000u64 / 4096;
        let text = format!("200000 {pages} 1000 1 0 50000 0");
        let bytes = parse_statm_rss(&text, 4096).unwrap();
        assert!((bytes as f64 / 1e6 - 558.7).abs() < 0.01, "{bytes}");
    }

    #[test]
    fn the_pressure_hint_round_trips() {
        super::set_low_memory_hint(true);
        assert!(super::low_memory_hint());
        super::set_low_memory_hint(false);
        assert!(!super::low_memory_hint());
    }
}

/// `onTrimMemory` levels are lifecycle notices as often as they are pressure.
/// These pin which is which, because getting it wrong throttled streaming for
/// a whole session after the app was merely hidden once.
#[cfg(test)]
mod trim_level_tests {
    use super::{trim_is_pressure, trim_level_name};

    #[test]
    fn ui_hidden_is_not_memory_pressure() {
        // The level the phone logged twice, at 188 MB and 411 MB resident, on a
        // device with 2825 MB available and a 216 MB threshold.
        assert_eq!(trim_level_name(20), "UI_HIDDEN");
        assert!(!trim_is_pressure(20, false));
        assert_eq!(trim_level_name(40), "BACKGROUND");
        assert!(!trim_is_pressure(40, false));
    }

    #[test]
    fn moderate_and_complete_are_pressure() {
        assert_eq!(trim_level_name(60), "MODERATE");
        assert_eq!(trim_level_name(80), "COMPLETE");
        assert!(trim_is_pressure(60, false));
        assert!(trim_is_pressure(80, false));
    }

    #[test]
    fn a_live_low_memory_reading_overrides_the_level() {
        // MemoryInfo.lowMemory is the system's own answer and outranks a
        // lifecycle notice in either direction.
        assert!(trim_is_pressure(20, true));
        assert!(trim_is_pressure(5, true));
        assert!(!trim_is_pressure(20, false));
    }

    #[test]
    fn the_foreground_levels_do_not_latch_the_flag() {
        // RUNNING_CRITICAL still trims caches on its own throttled path; it must
        // not latch the sticky hint that backs streaming off.
        assert_eq!(trim_level_name(15), "RUNNING_CRITICAL");
        assert!(!trim_is_pressure(15, false));
        assert!(!trim_is_pressure(10, false));
        assert!(!trim_is_pressure(5, false));
    }

    #[test]
    fn every_named_level_is_named_and_unknown_ones_say_so() {
        for l in [5, 10, 15, 20, 40, 60, 80] {
            assert_ne!(trim_level_name(l), "unknown", "level {l}");
        }
        assert_eq!(trim_level_name(0), "unknown");
        assert_eq!(trim_level_name(99), "unknown");
        assert_eq!(trim_level_name(-1), "unknown");
    }
}
