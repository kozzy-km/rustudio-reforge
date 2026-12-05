//! Dev Log: a bounded, in-app record of what the editor did, and a breakdown
//! of where the process's memory went.
//!
//! Why this exists: on a phone there is no console. `adb logcat` needs a cable
//! and a desktop, and the profiler needs a capture to be exported and opened
//! somewhere else. When something looks wrong — a stutter on a tab switch, a
//! jump in resident memory, a resolution that never climbs — the person holding
//! the device has no way to read what the app thinks it is doing. This is that
//! way: Settings → Dev Log, with copy buttons, so a report can be pasted
//! straight into a message.
//!
//! Two independent halves:
//!
//! * **The console** ([`push`]) is a ring of [`Entry`] with a hard cap on both
//!   count and total text bytes, so the log can never become the memory problem
//!   it is meant to diagnose. Oldest entries go first. [`set_paused`] freezes
//!   appending so a line can be read and copied without moving.
//! * **The memory breakdown** ([`set_bytes`]) is a registry of named byte
//!   counts that subsystems report as they allocate. [`mem_rows`] returns them
//!   in a fixed order next to the resident size, so the *unattributed* remainder
//!   is visible rather than hidden: a breakdown that always adds up to RSS
//!   would be lying.
//!
//! Nothing here is enabled by a flag: the caps make it cheap enough to always
//! keep, which is what makes it useful after something has already happened.

use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::Instant;

/// Most entries kept. Older ones are dropped, and counted in [`dropped`].
pub const MAX_ENTRIES: usize = 4000;
/// Most text bytes kept, across all entries. The ring is bounded by whichever
/// of the two caps bites first, so a few huge lines cannot push everything
/// else out, and many small ones cannot grow without limit.
pub const MAX_TEXT_BYTES: usize = 512 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Info,
    Warn,
    Error,
}

impl Level {
    pub fn label(self) -> &'static str {
        match self {
            Level::Info => "INFO",
            Level::Warn => "WARN",
            Level::Error => "ERROR",
        }
    }
}

/// Which part of the app an entry came from. Keeps the console filterable
/// without parsing the text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Area {
    General,
    Render,
    Ui,
    Memory,
    Script,
    Assets,
    Network,
    Input,
}

impl Area {
    pub const ALL: [Area; 8] = [
        Area::General,
        Area::Render,
        Area::Ui,
        Area::Memory,
        Area::Script,
        Area::Assets,
        Area::Network,
        Area::Input,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Area::General => "General",
            Area::Render => "Render",
            Area::Ui => "UI",
            Area::Memory => "Memory",
            Area::Script => "Script",
            Area::Assets => "Assets",
            Area::Network => "Network",
            Area::Input => "Input",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Entry {
    /// Seconds since the first entry, so the timeline is monotonic.
    pub at: f64,
    pub level: Level,
    pub area: Area,
    pub text: String,
    /// How many times the same line arrived in a row after the first. A script
    /// erroring every frame must not evict the rest of the history, so repeats
    /// fold into the entry instead of pushing a new one.
    pub repeats: u32,
}

impl Entry {
    /// One console line, as it is shown and as it is copied.
    pub fn line(&self) -> String {
        let base = format!(
            "[{:>9.3}] {:<5} {:<7} {}",
            self.at,
            self.level.label(),
            self.area.label(),
            self.text
        );
        if self.repeats > 0 {
            format!("{base}  (x{})", self.repeats + 1)
        } else {
            base
        }
    }
}

struct Ring {
    entries: VecDeque<Entry>,
    text_bytes: usize,
    dropped: u64,
    paused: bool,
}

impl Ring {
    const fn new() -> Self {
        Self { entries: VecDeque::new(), text_bytes: 0, dropped: 0, paused: false }
    }

    fn push(&mut self, level: Level, area: Area, text: String) {
        if self.paused {
            return;
        }
        // The same line twice in a row folds into a repeat count. Without this
        // a per-frame script error fills the ring in a second and the events
        // that explain it are gone.
        if let Some(last) = self.entries.back_mut() {
            if last.level == level && last.area == area && last.text == text {
                last.repeats = last.repeats.saturating_add(1);
                return;
            }
        }
        self.text_bytes += text.len();
        self.entries.push_back(Entry { at: now(), level, area, text, repeats: 0 });
        while self.entries.len() > MAX_ENTRIES || self.text_bytes > MAX_TEXT_BYTES {
            match self.entries.pop_front() {
                Some(old) => {
                    self.text_bytes = self.text_bytes.saturating_sub(old.text.len());
                    self.dropped += 1;
                }
                None => break,
            }
        }
    }
}

static RING: Mutex<Ring> = Mutex::new(Ring::new());

fn start() -> &'static Instant {
    static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    START.get_or_init(Instant::now)
}

/// Seconds since the first Dev Log use. Monotonic, and cheap enough per entry.
pub fn now() -> f64 {
    start().elapsed().as_secs_f64()
}

pub fn push(level: Level, area: Area, text: impl Into<String>) {
    if let Ok(mut r) = RING.lock() {
        r.push(level, area, text.into());
    }
}

pub fn event(area: Area, text: impl Into<String>) {
    push(Level::Info, area, text);
}

pub fn warn(area: Area, text: impl Into<String>) {
    push(Level::Warn, area, text);
}

pub fn error(area: Area, text: impl Into<String>) {
    push(Level::Error, area, text);
}

/// A snapshot of the console, oldest first. Cloned so the lock is not held
/// while the UI lays out text.
pub fn entries() -> Vec<Entry> {
    RING.lock().map(|r| r.entries.iter().cloned().collect()).unwrap_or_default()
}

pub fn clear() {
    if let Ok(mut r) = RING.lock() {
        r.entries.clear();
        r.text_bytes = 0;
        r.dropped = 0;
    }
}

/// Freeze appending, so a line can be read and copied while the app runs.
pub fn set_paused(paused: bool) {
    if let Ok(mut r) = RING.lock() {
        r.paused = paused;
    }
}

pub fn paused() -> bool {
    RING.lock().map(|r| r.paused).unwrap_or(false)
}

/// How many entries the caps have dropped since the last [`clear`].
pub fn dropped() -> u64 {
    RING.lock().map(|r| r.dropped).unwrap_or(0)
}

/// Text bytes currently held (the ring's own footprint, reported in the
/// breakdown so the instrument accounts for itself).
pub fn text_bytes() -> usize {
    RING.lock().map(|r| r.text_bytes).unwrap_or(0)
}

// ---------------------------------------------------------------------------
// Memory breakdown
// ---------------------------------------------------------------------------

/// A named allocation the app can account for. The order here is the order the
/// breakdown shows, biggest-picture first.
pub const MEM_KEYS: &[(&str, &str)] = &[
    ("Font atlas (CPU)", "The glyph atlas image kept in RAM by epaint."),
    ("Font atlas (GPU)", "The same atlas as a GPU texture."),
    ("Atlas prewarm pool", "GPU textures made ahead of an atlas doubling, not yet used."),
    ("3D render targets", "Scene colour, depth, MSAA and post-FX textures at the current scale."),
    ("Panel snapshots", "Retained paint of inactive docked panels (Explorer / Properties / Output)."),
    ("Texture pixels (loose)", "Decoded image pixels held in RAM before upload, capped by the texture cache."),
    ("Meshes", "GPU vertex + index slabs holding every loaded mesh."),
    ("Part textures (GPU)", "Uploaded part textures with their mip chains, SurfaceAppearance maps and emissive masks."),
    ("Material arrays (GPU)", "Studio's material albedo, surface and emission arrays, every layer and mip."),
    ("Material packs (CPU)", "Material packs' retained colour previews and shader constants in RAM."),
    ("Terrain & grass (GPU)", "Terrain and decoration-grass vertex buffers, including the recycled pool."),
    ("Instances (GPU)", "Per-frame and static instance buffers."),
    ("Luau heaps", "Play VM heaps (server + client); 0 while not playing."),
    ("Output log", "The Output panel's retained lines."),
    ("Dev Log buffer", "This console's own capped text."),
];

static MEM: Mutex<Vec<(&'static str, u64)>> = Mutex::new(Vec::new());

/// Report how many bytes `key` currently holds. Subsystems call this where
/// they allocate; the Dev Log only reads. Keys not in [`MEM_KEYS`] are kept
/// and shown after the known ones, so a new pool is visible without editing
/// this list.
pub fn set_bytes(key: &'static str, bytes: u64) {
    let Ok(mut m) = MEM.lock() else { return };
    match m.iter_mut().find(|(k, _)| *k == key) {
        Some(row) => row.1 = bytes,
        None => m.push((key, bytes)),
    }
}

#[derive(Debug, Clone)]
pub struct MemRow {
    pub name: String,
    pub note: String,
    pub bytes: u64,
    /// False when no subsystem has reported this pool yet. H1's lesson: a
    /// figure the app cannot measure must not be printed as if it could, so
    /// these rows read "not measured" rather than a confident 0.0 MB.
    pub reported: bool,
}

/// The breakdown in display order, plus the resident size and the part no
/// subsystem has accounted for. The remainder is shown on purpose: it is the
/// honest answer to "where did the rest go".
pub fn mem_rows() -> (Vec<MemRow>, u64, u64) {
    let reported = MEM.lock().map(|m| m.clone()).unwrap_or_default();
    let mut rows = Vec::new();
    let mut attributed = 0u64;
    for (key, note) in MEM_KEYS {
        let found = reported.iter().find(|(k, _)| k == key);
        let bytes = found.map(|(_, b)| *b).unwrap_or(0);
        attributed += bytes;
        rows.push(MemRow {
            name: (*key).to_string(),
            note: (*note).to_string(),
            bytes,
            reported: found.is_some(),
        });
    }
    for (key, bytes) in &reported {
        if MEM_KEYS.iter().any(|(k, _)| k == key) {
            continue;
        }
        attributed += bytes;
        rows.push(MemRow { name: (*key).to_string(), note: String::new(), bytes: *bytes, reported: true });
    }
    let rss = crate::platform::resident_bytes().unwrap_or(0);
    (rows, rss, rss.saturating_sub(attributed))
}

/// Bytes reported for one key, 0 if nothing has reported it yet.
pub fn bytes(key: &str) -> u64 {
    MEM.lock().ok().and_then(|m| m.iter().find(|(k, _)| *k == key).map(|(_, b)| *b)).unwrap_or(0)
}

/// Total bytes reported by subsystems (not RSS).
pub fn attributed_bytes() -> u64 {
    MEM.lock().map(|m| m.iter().map(|(_, b)| *b).sum()).unwrap_or(0)
}

// ---------------------------------------------------------------------------
// Device / build facts, and the copyable report
// ---------------------------------------------------------------------------

static DEVICE: Mutex<Vec<(&'static str, String)>> = Mutex::new(Vec::new());

/// Record a fact about this device or build once (GPU, driver, version…).
pub fn set_device(key: &'static str, value: impl Into<String>) {
    let Ok(mut d) = DEVICE.lock() else { return };
    let value = value.into();
    match d.iter_mut().find(|(k, _)| *k == key) {
        Some(row) => row.1 = value,
        None => d.push((key, value)),
    }
}

pub fn device_rows() -> Vec<(String, String)> {
    DEVICE
        .lock()
        .map(|d| d.iter().map(|(k, v)| ((*k).to_string(), v.clone())).collect())
        .unwrap_or_default()
}

/// Format bytes the way the rest of the app does (MB with one decimal).
pub fn fmt_bytes(bytes: u64) -> String {
    let mb = bytes as f64 / (1024.0 * 1024.0);
    if mb >= 1024.0 {
        format!("{:.2} GB", mb / 1024.0)
    } else {
        format!("{mb:.1} MB")
    }
}

/// Everything the Dev Log knows, as one plain-text block: the thing the
/// "Copy full report" button puts on the clipboard.
pub fn report_text() -> String {
    let mut out = String::new();
    out.push_str("RForge Dev Log report\n");
    out.push_str("=====================\n\n");
    out.push_str("-- Device / build --\n");
    for (k, v) in device_rows() {
        out.push_str(&format!("{k}: {v}\n"));
    }
    out.push_str("\n-- Memory --\n");
    let (rows, rss, rest) = mem_rows();
    out.push_str(&format!("Resident (RSS): {}\n", fmt_bytes(rss)));
    for r in &rows {
        let figure = if r.reported { fmt_bytes(r.bytes) } else { "not measured".to_string() };
        out.push_str(&format!("{:<22} {:>12}\n", r.name, figure));
    }
    out.push_str(&format!("{:<22} {:>10}\n", "Unattributed", fmt_bytes(rest)));
    out.push_str("\n-- Timings (cumulative ms; only while the Dev Log page is open) --\n");
    let (timings, counters) = crate::bench::split_totals();
    for (name, ms, calls) in &timings {
        out.push_str(&crate::bench::format_total(name, *ms, *calls));
        out.push('\n');
    }
    if timings.is_empty() && counters.is_empty() {
        out.push_str("(none: section timing is off unless the Dev Log page is open)\n");
    }
    if !counters.is_empty() {
        out.push_str("\n-- Counters (mean reading, not milliseconds) --\n");
        for (name, total, calls) in &counters {
            out.push_str(&crate::bench::format_total(name, *total, *calls));
            out.push('\n');
        }
    }
    out.push_str("\n-- Console --\n");
    for e in entries() {
        out.push_str(&e.line());
        out.push('\n');
    }
    let dropped = dropped();
    if dropped > 0 {
        out.push_str(&format!("({dropped} older entries dropped by the cap)\n"));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The ring and the registries are process-global, so these tests share
    /// them. `reset` hands back the guard: holding it for the whole test is what
    /// keeps cargo's parallel test threads from interleaving.
    static TEST_LOCK: Mutex<()> = Mutex::new(());

    fn reset() -> std::sync::MutexGuard<'static, ()> {
        let guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        clear();
        set_paused(false);
        guard
    }

    #[test]
    fn the_ring_drops_oldest_and_counts_them() {
        let _g = reset();
        for i in 0..(MAX_ENTRIES + 10) {
            event(Area::General, format!("line {i}"));
        }
        let e = entries();
        assert_eq!(e.len(), MAX_ENTRIES);
        assert_eq!(dropped(), 10);
        assert!(e[0].text.ends_with("10"), "oldest kept should be line 10: {}", e[0].text);
    }

    #[test]
    fn the_text_cap_bites_before_the_count_cap() {
        let _g = reset();
        // Distinct lines on purpose: identical consecutive ones fold into a
        // repeat count (the flood guard), which would never reach the cap.
        let big = "x".repeat(4096);
        for i in 0..(MAX_TEXT_BYTES / 4096 + 20) {
            event(Area::General, format!("{i} {big}"));
        }
        assert!(text_bytes() <= MAX_TEXT_BYTES, "{}", text_bytes());
        assert!(entries().len() < MAX_ENTRIES);
        assert!(dropped() > 0);
    }

    #[test]
    fn a_repeated_line_folds_instead_of_evicting_the_history() {
        let _g = reset();
        event(Area::General, "the thing that matters");
        for _ in 0..500 {
            error(Area::Script, "same error every frame");
        }
        let e = entries();
        assert_eq!(e.len(), 2, "the flood must not push the first line out");
        assert_eq!(e[0].text, "the thing that matters");
        assert_eq!(e[1].repeats, 499);
        assert!(e[1].line().ends_with("(x500)"), "{}", e[1].line());
        // A different line breaks the run and is kept on its own.
        event(Area::General, "something else");
        assert_eq!(entries().len(), 3);
    }

    #[test]
    fn pausing_freezes_the_console() {
        let _g = reset();
        event(Area::General, "before");
        set_paused(true);
        event(Area::General, "while paused");
        assert_eq!(entries().len(), 1);
        set_paused(false);
        event(Area::General, "after");
        assert_eq!(entries().len(), 2);
    }

    #[test]
    fn the_breakdown_shows_the_unattributed_remainder() {
        let _g = reset();
        set_bytes("Font atlas (CPU)", 32 * 1024 * 1024);
        let (rows, rss, rest) = mem_rows();
        let atlas = rows.iter().find(|r| r.name == "Font atlas (CPU)").unwrap();
        assert_eq!(atlas.bytes, 32 * 1024 * 1024);
        // RSS is whatever this test process uses; the remainder must never
        // underflow, and attribution must never exceed it in the report.
        assert_eq!(rest, rss.saturating_sub(attributed_bytes()));
        set_bytes("Font atlas (CPU)", 0);
    }

    #[test]
    fn a_pool_nothing_reports_is_not_shown_as_zero() {
        let _g = reset();
        let (rows, _, _) = mem_rows();
        let meshes = rows.iter().find(|r| r.name == "Meshes").unwrap();
        assert!(!meshes.reported, "nothing reports Meshes yet");
        assert_eq!(meshes.bytes, 0);
        assert!(report_text().contains("not measured"));
        set_bytes("Meshes", 4096);
        let (rows, _, _) = mem_rows();
        assert!(rows.iter().find(|r| r.name == "Meshes").unwrap().reported);
        set_bytes("Meshes", 0);
    }

    #[test]
    fn an_unknown_pool_is_still_shown() {
        let _g = reset();
        set_bytes("Test pool", 1234);
        let (rows, _, _) = mem_rows();
        assert!(rows.iter().any(|r| r.name == "Test pool" && r.bytes == 1234));
        set_bytes("Test pool", 0);
    }

    #[test]
    fn the_report_contains_every_section() {
        let _g = reset();
        set_device("Test device", "unit test");
        event(Area::Render, "a render event");
        let text = report_text();
        assert!(text.contains("-- Device / build --"));
        assert!(text.contains("-- Memory --"));
        assert!(text.contains("-- Timings (cumulative ms; only while the Dev Log page is open) --"));
        assert!(text.contains("-- Console --"));
        assert!(text.contains("a render event"));
        assert!(text.contains("Resident (RSS)"));
    }

    #[test]
    fn formatting_reads_like_the_rest_of_the_app() {
        let _g = reset();
        assert_eq!(fmt_bytes(0), "0.0 MB");
        assert_eq!(fmt_bytes(1024 * 1024), "1.0 MB");
        assert_eq!(fmt_bytes(192 * 1024 * 1024), "192.0 MB");
        assert_eq!(fmt_bytes(2 * 1024 * 1024 * 1024), "2.00 GB");
    }
}
