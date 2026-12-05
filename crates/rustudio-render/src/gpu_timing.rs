//! RUSTUDIO_GPU_TIMING=1: GPU time per pass group, from timestamp queries.
//!
//! `begin(device, encoder)` writes a timestamp; each `mark(encoder, label)`
//! writes another and books the GPU time since the previous one to `label`.
//! `end_frame` resolves the frame's queries into a read-back buffer (a ring
//! of a few, so nothing waits for the GPU) and collects frames that have
//! finished. `take()` hands the bench the per-label milliseconds and each
//! finished frame's total (the sum of its spans: the timed encoders only, not
//! egui's own pass or the present). Results lag the frame they measure by a
//! frame or two. Needs the adapter's TIMESTAMP_QUERY and
//! TIMESTAMP_QUERY_INSIDE_ENCODERS. Automatic quality uses the scene's
//! encoder start and end timestamps in both timing modes.

use std::sync::atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use egui_wgpu::wgpu;

const MAX_QUERIES: u32 = 256;
const RING: usize = 4;
const FREE: u8 = 0;
const MAPPING: u8 = 1;
const MAPPED: u8 = 2;
const MAP_FAILED: u8 = 3;

fn benchmark_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("RUSTUDIO_GPU_TIMING").is_some())
}

/// Whether a timestamp was written since the last `end_frame`.
static RECORDED: AtomicBool = AtomicBool::new(false);
/// Read-back slots waiting on the GPU. While this is zero and nothing was
/// recorded, `end_frame` has no work at all: no queries to resolve, no buffer to
/// collect, and nothing for a `device.poll` to advance.
static IN_FLIGHT: AtomicUsize = AtomicUsize::new(0);

static AUTOMATIC: AtomicBool = AtomicBool::new(false);
/// The adaptive resolution governor (G2) needs the scene span too, and it runs
/// on the *Custom* quality preset where `AUTOMATIC` is off — that is exactly
/// where the phone measurements were taken. Sticky for the same reason as
/// `AUTOMATIC`: the setting can be switched on after startup, and `features`
/// already keeps TIMESTAMP_QUERY available for it.
static SCENE_WANTED: AtomicBool = AtomicBool::new(false);

pub(crate) fn set_automatic(enabled: bool) {
    AUTOMATIC.store(enabled, Ordering::Relaxed);
}

/// Ask for the scene's GPU span without a quality profile or a profiler run.
pub fn set_scene_wanted(enabled: bool) {
    SCENE_WANTED.store(enabled, Ordering::Relaxed);
}

fn on() -> bool {
    benchmark_enabled()
        || AUTOMATIC.load(Ordering::Relaxed)
        || SCENE_WANTED.load(Ordering::Relaxed)
        || rustudio_core::profiler::gpu_wanted()
}

/// Every labelled span is timed (the bench or the profiler wants them), not
/// only the scene span automatic quality reads.
fn detailed() -> bool {
    benchmark_enabled() || rustudio_core::profiler::gpu_wanted()
}

/// Keep timestamp queries available if Automatic is selected after startup.
pub fn features(adapter: wgpu::Features) -> wgpu::Features {
    adapter & (wgpu::Features::TIMESTAMP_QUERY | wgpu::Features::TIMESTAMP_QUERY_INSIDE_ENCODERS)
}

/// Why there is no GPU scene sample to show.
///
/// H1: these are three different facts and the HUD used to print one label for
/// all of them. I2 disarms the timestamp queries whenever the viewport holds
/// its target, so a *healthy* phone reported "driver unsupported" — the same
/// phone that showed a real span seconds earlier when it was struggling. That
/// reads as flaky hardware when it is the governor doing its job.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SceneTiming {
    /// The adapter cannot time inside encoders. No number will ever arrive.
    Unsupported,
    /// Timestamps work, but nothing asked for them this frame (I2).
    NotRequested,
    /// Armed; the readback has not landed yet.
    Pending,
}

/// Which of the three reasons applies right now. Cheap: two atomics and a
/// `OnceLock`, no device access.
pub fn scene_timing() -> SceneTiming {
    if UNSUPPORTED.get().is_some() {
        SceneTiming::Unsupported
    } else if !on() {
        SceneTiming::NotRequested
    } else {
        SceneTiming::Pending
    }
}

pub fn last_scene_ms() -> Option<f32> {
    if !on() {
        return None;
    }
    STATE.lock().unwrap_or_else(|e| e.into_inner()).as_mut()?.last_scene_ms.take()
}

struct Slot {
    set: wgpu::QuerySet,
    resolve: wgpu::Buffer,
    read: wgpu::Buffer,
    spans: Vec<(u32, u32, &'static str)>,
    scene_span: Option<(u32, u32)>,
    used: u32,
    state: Arc<AtomicU8>,
    /// The profiler's clock when the frame's work was submitted (where its
    /// GPU spans are placed on the timeline).
    cpu_ns: u64,
}

struct State {
    slots: Vec<Slot>,
    cur: Option<usize>,
    last: Option<u32>,
    encoder_start: Option<u32>,
    period_ns: f64,
    results: Vec<(&'static str, f64)>,
    totals: Vec<f64>,
    last_scene_ms: Option<f32>,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);
static UNSUPPORTED: OnceLock<()> = OnceLock::new();

fn init(device: &wgpu::Device, queue: &wgpu::Queue) -> Option<State> {
    let need = wgpu::Features::TIMESTAMP_QUERY | wgpu::Features::TIMESTAMP_QUERY_INSIDE_ENCODERS;
    if !device.features().contains(need) {
        UNSUPPORTED.get_or_init(|| eprintln!("RUSTUDIO_GPU_TIMING: the adapter has no timestamp queries inside encoders"));
        return None;
    }
    // The bench (core) asks for the timings through this callback.
    rustudio_core::bench::set_gpu_timing(take);
    let bytes = MAX_QUERIES as u64 * 8;
    let slots = (0..RING)
        .map(|_| Slot {
            set: device.create_query_set(&wgpu::QuerySetDescriptor {
                label: Some("gpu timing"),
                ty: wgpu::QueryType::Timestamp,
                count: MAX_QUERIES,
            }),
            resolve: device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("gpu timing resolve"),
                size: bytes,
                usage: wgpu::BufferUsages::QUERY_RESOLVE | wgpu::BufferUsages::COPY_SRC,
                mapped_at_creation: false,
            }),
            read: device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("gpu timing read"),
                size: bytes,
                usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }),
            spans: Vec::new(),
            scene_span: None,
            used: 0,
            state: Arc::new(AtomicU8::new(FREE)),
            cpu_ns: 0,
        })
        .collect();
    Some(State {
        slots,
        cur: Some(0),
        last: None,
        encoder_start: None,
        period_ns: queue.get_timestamp_period() as f64,
        results: Vec::new(),
        totals: Vec::new(),
        last_scene_ms: None,
    })
}


fn write(st: &mut State, encoder: &mut wgpu::CommandEncoder) -> Option<u32> {
    let slot = &mut st.slots[st.cur?];
    if slot.used >= MAX_QUERIES {
        return None;
    }
    let i = slot.used;
    encoder.write_timestamp(&slot.set, i);
    slot.used += 1;
    RECORDED.store(true, Ordering::Relaxed);
    Some(i)
}

/// Starts a timed run of work in `encoder` (each encoder that is timed).
pub fn begin(device: &wgpu::Device, queue: &wgpu::Queue, encoder: &mut wgpu::CommandEncoder) {
    if !on() || UNSUPPORTED.get().is_some() {
        return;
    }
    let mut g = STATE.lock().unwrap_or_else(|e| e.into_inner());
    if g.is_none() {
        *g = init(device, queue);
    }
    let Some(st) = g.as_mut() else { return };
    st.last = write(st, encoder);
    st.encoder_start = st.last;
}

/// Books the GPU time since the last `begin` / `mark` in this encoder to `label`.
pub fn mark(encoder: &mut wgpu::CommandEncoder, label: &'static str) {
    if !on() || (!detailed() && label != "gpu: post") {
        return;
    }
    let mut g = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let Some(st) = g.as_mut() else { return };
    let Some(prev) = st.last else { return };
    let Some(i) = write(st, encoder) else { return };
    let cur = st.cur.unwrap_or(0);
    let slot = &mut st.slots[cur];
    slot.spans.push((prev, i, label));
    if label == "gpu: post" {
        slot.scene_span = st.encoder_start.map(|start| (start, i));
    }
    st.last = Some(i);
}

/// Whether `end_frame` has nothing to do: no timestamp was written this frame
/// and no read-back is outstanding. Then there are no queries to resolve, no
/// buffer to collect, and nothing a `device.poll` could advance.
///
/// Every frame that reuses the cached scene texture writes no timestamps, so
/// during a chrome animation this is true on *every* frame -- which is where
/// the poll and the ring scan were being paid for nothing.
fn end_frame_is_idle(recorded: bool, in_flight: usize) -> bool {
    !recorded && in_flight == 0
}

/// Once per frame, after the frame's work is submitted: resolve this frame's
/// queries and collect earlier frames that finished.
pub fn end_frame(device: &wgpu::Device, queue: &wgpu::Queue) {
    if !on() {
        return;
    }
    let _scope = rustudio_core::bench::scope("gpu_timing_end_frame");
    // Nothing was timed this frame and no read-back is outstanding: skip the
    // whole thing, `device.poll` included. This is not a rare case -- every
    // frame that reuses the cached scene texture writes no timestamps, so
    // during a chrome animation *every* frame landed here and paid for a
    // GPU poll and a ring scan that could not return anything. `last` and
    // `encoder_start` are already None (cleared by the previous end_frame, and
    // nothing has written since), so skipping is equivalent, not approximate.
    if end_frame_is_idle(RECORDED.swap(false, Ordering::AcqRel), IN_FLIGHT.load(Ordering::Acquire)) {
        rustudio_core::bench::add("count: gpu timing idle skips", 1.0, 1);
        return;
    }
    let mut g = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let Some(st) = g.as_mut() else { return };
    if let Some(cur) = st.cur {
        let slot = &mut st.slots[cur];
        if slot.used > 0 && !slot.spans.is_empty() {
            let mut enc = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("gpu timing") });
            enc.resolve_query_set(&slot.set, 0..slot.used, &slot.resolve, 0);
            enc.copy_buffer_to_buffer(&slot.resolve, 0, &slot.read, 0, slot.used as u64 * 8);
            queue.submit([enc.finish()]);
            slot.cpu_ns = rustudio_core::profiler::now_ns();
            slot.state.store(MAPPING, Ordering::Release);
            IN_FLIGHT.fetch_add(1, Ordering::AcqRel);
            let state = slot.state.clone();
            slot.read.slice(..slot.used as u64 * 8).map_async(wgpu::MapMode::Read, move |r| {
                state.store(if r.is_ok() { MAPPED } else { MAP_FAILED }, Ordering::Release);
            });
        } else {
            slot.used = 0;
            slot.spans.clear();
            slot.scene_span = None;
        }
    }
    st.last = None;
    st.encoder_start = None;
    let _ = device.poll(wgpu::PollType::Poll);
    let period = st.period_ns;
    for slot in st.slots.iter_mut() {
        let state = slot.state.load(Ordering::Acquire);
        if state == MAP_FAILED {
            slot.used = 0;
            slot.spans.clear();
            slot.scene_span = None;
            slot.state.store(FREE, Ordering::Release);
            IN_FLIGHT.fetch_sub(1, Ordering::AcqRel);
            continue;
        }
        if state != MAPPED {
            continue;
        }
        if let Ok(data) = slot.read.slice(..slot.used as u64 * 8).get_mapped_range() {
            let ts: Vec<u64> = data.chunks_exact(8).map(|c| u64::from_le_bytes(c.try_into().unwrap_or([0; 8]))).collect();
            if rustudio_core::profiler::active() {
                profile_slot(slot, &ts, period);
            }
            let mut total = 0.0;
            for (a, b, label) in &slot.spans {
                let ms = ts[*b as usize].wrapping_sub(ts[*a as usize]) as f64 * period / 1e6;
                // (a counter that went backwards or a bogus value: dropped)
                if !(0.0..1000.0).contains(&ms) {
                    continue;
                }
                total += ms;
                if benchmark_enabled() {
                    match st.results.iter_mut().find(|e| e.0 == *label) {
                        Some(e) => e.1 += ms,
                        None => st.results.push((label, ms)),
                    }
                }
            }
            // Detailed profiling also times effects, UI and extra submits.
            // Feed the controller the same viewport span in both modes.
            if let Some((a, b)) = slot.scene_span {
                let scene = ts[b as usize].wrapping_sub(ts[a as usize]) as f64 * period / 1e6;
                if scene > 0.0 && scene < 1000.0 {
                    st.last_scene_ms = Some(scene as f32);
                }
            }
            if benchmark_enabled() {
                st.totals.push(total);
            }
        }
        slot.read.unmap();
        slot.used = 0;
        slot.spans.clear();
        slot.scene_span = None;
        slot.state.store(FREE, Ordering::Release);
        IN_FLIGHT.fetch_sub(1, Ordering::AcqRel);
    }
    // The next free slot records the next frame; none free: that frame isn't timed.
    st.cur = st.slots.iter().position(|s| s.state.load(Ordering::Acquire) == FREE && s.used == 0);
}

/// Hands a finished frame's spans to the profiler's GPU lane. GPU and CPU
/// clocks aren't related: the frame's first timestamp is placed at the time
/// its work was submitted, the rest keep their offsets from it.
fn profile_slot(slot: &Slot, ts: &[u64], period: f64) {
    use rustudio_core::profiler::{frame_at, lane_span, Cat, FrameKind};
    let Some(base) = slot.spans.iter().map(|(a, _, _)| ts[*a as usize]).min() else { return };
    let at = |t: u64| slot.cpu_ns + (t.wrapping_sub(base) as f64 * period) as u64;
    frame_at(FrameKind::Gpu, slot.cpu_ns);
    let mut spans: Vec<_> = slot.spans.iter().filter(|(a, b, _)| ts[*b as usize] >= ts[*a as usize]).collect();
    spans.sort_by_key(|(_, b, _)| ts[*b as usize]);
    for (a, b, label) in spans {
        let (s, e) = (at(ts[*a as usize]), at(ts[*b as usize]));
        // (a counter that went backwards or a bogus value: dropped)
        if e.saturating_sub(s) < 1_000_000_000 {
            lane_span("GPU", label, Cat::Gpu, s, e);
        }
    }
}

/// The GPU milliseconds per label since the last call, and each finished
/// frame's total.
pub fn take() -> (Vec<(&'static str, f64)>, Vec<f64>) {
    if !on() {
        return (Vec::new(), Vec::new());
    }
    let mut g = STATE.lock().unwrap_or_else(|e| e.into_inner());
    match g.as_mut() {
        Some(st) => (std::mem::take(&mut st.results), std::mem::take(&mut st.totals)),
        None => (Vec::new(), Vec::new()),
    }
}

/// `queue.submit(bufs)`, timed as `label` (a timestamp before and after,
/// in their own command buffers) with the switch on. Doesn't disturb a
/// `begin`/`mark` run being recorded in another encoder meanwhile.
pub fn submit(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    label: &'static str,
    bufs: impl IntoIterator<Item = wgpu::CommandBuffer>,
) {
    if !detailed() || UNSUPPORTED.get().is_some() {
        queue.submit(bufs);
        return;
    }
    let saved = STATE.lock().unwrap_or_else(|e| e.into_inner())
        .as_ref().map(|s| (s.last, s.encoder_start));
    let mut a = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("gpu timing") });
    begin(device, queue, &mut a);
    let mut b = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("gpu timing") });
    mark(&mut b, label);
    if let Some(st) = STATE.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        (st.last, st.encoder_start) = saved.unwrap_or_default();
    }
    queue.submit(std::iter::once(a.finish()).chain(bufs).chain(std::iter::once(b.finish())));
}

/// The idle skip. A frame that reused the cached scene texture writes no
/// timestamps, so during a chrome animation every frame used to pay for a GPU
/// poll and a ring scan that could not return anything.
#[cfg(test)]
mod idle_skip_tests {
    use super::end_frame_is_idle;

    #[test]
    fn a_frame_with_nothing_recorded_and_nothing_in_flight_is_idle() {
        assert!(end_frame_is_idle(false, 0));
    }

    #[test]
    fn a_frame_that_recorded_timestamps_is_never_skipped() {
        // Its queries have to be resolved, or the span is lost.
        assert!(!end_frame_is_idle(true, 0));
        assert!(!end_frame_is_idle(true, 3));
    }

    #[test]
    fn an_outstanding_readback_is_never_skipped() {
        // The buffer may have landed; skipping would leave it mapped forever
        // and the ring would run out of slots.
        for n in 1..=4 {
            assert!(!end_frame_is_idle(false, n), "in_flight={n}");
        }
    }

    #[test]
    fn an_animation_run_is_all_idle_and_the_settle_frame_is_not() {
        // Twelve cached-reuse frames, then a fresh render. Only the last does
        // any timing work -- but the readback it starts keeps the next frames
        // non-idle until it lands, which is what keeps the ring draining.
        let mut in_flight = 0usize;
        let mut worked = 0;
        for recorded in [false; 12].iter().chain([true].iter()) {
            if !end_frame_is_idle(*recorded, in_flight) {
                worked += 1;
                if *recorded {
                    in_flight += 1;
                } else {
                    in_flight = in_flight.saturating_sub(1);
                }
            }
        }
        assert_eq!(worked, 1, "eleven of twelve frames cost nothing");
        assert_eq!(in_flight, 1, "and the readback is still tracked");
    }
}
