//! UI motion: the app's animation layer.
//!
//! Design goals, in order: **fluid**, **cheap**, **optional**.
//!
//! - *Fluid*: short durations (90-260 ms) with an ease-out curve, so a control
//!   reacts immediately and settles softly. Entrances get a barely-there
//!   overshoot, which is what reads as "professional" rather than "bouncy".
//! - *Cheap*: no threads, no timers, no per-frame allocation and no retained
//!   scene graph. Every animation is one `f32` in egui's own animation map,
//!   driven by the frame's timestamp. egui asks for a redraw **only while a
//!   value is still moving**, so an idle screen schedules no extra frames and
//!   costs no extra battery. Nothing here runs when nothing is changing.
//! - *Optional*: `Settings > Interface > Interface animations` (or
//!   `RUSTUDIO_ANIMATIONS=0`) turns the whole layer off. Disabled, every helper
//!   returns its target immediately and never touches the animation map, so
//!   the UI is instant and allocation-free.
//!
//! Two layers work together:
//!
//! 1. `theme::apply_to_egui` sets `Style::animation_time`, which makes **every**
//!    standard egui widget (buttons, checkboxes, sliders, collapsible headers,
//!    menus, dock tabs) cross-fade between its inactive/hovered/active visuals.
//!    That is egui's built-in interpolation, so it is free of extra code here.
//! 2. This module adds the app-level motion egui does not do on its own: cards
//!    that lift on hover, windows and modals that fade and rise in, tab
//!    indicators that slide, toasts, and the startup entrance.
//!
//! ```ignore
//! let t = motion::hover(ui.ctx(), resp.id, resp.hovered());
//! let bg = motion::mix(pal.card, pal.card_hover, t);
//! let r = motion::lift(rect, t, 2.0);
//! ```

use std::sync::atomic::{AtomicBool, Ordering};

use egui::{Color32, Context, Id, Pos2, Rect};

/// Hover / focus feedback: the fastest tier, so it never feels laggy.
pub const HOVER: f32 = 0.13;
/// Press feedback and small state flips.
pub const PRESS: f32 = 0.10;
/// Cards, tabs, rows: a touch slower so the movement is readable.
pub const CARD: f32 = 0.20;
/// Panels collapsing/expanding, rails, dock chrome.
pub const PANEL: f32 = 0.26;
/// Windows, modals, panels appearing. Long enough to read the travel, short
/// enough that the window is usable before you notice the wait.
pub const WINDOW: f32 = 0.30;
/// The startup entrance, the one place a longer beat is welcome.
pub const ENTER: f32 = 0.55;

static ENABLED: AtomicBool = AtomicBool::new(true);

/// Test-only access to the global switch, shared by every module whose tests
/// depend on it. Cargo runs tests in parallel threads, so a test that turns
/// motion off must hold [`test_support::toggle_guard`] or it will flake the
/// animation tests running beside it.
#[cfg(test)]
pub(crate) mod test_support {
    use std::sync::{Mutex, MutexGuard};

    static LOCK: Mutex<()> = Mutex::new(());

    pub fn toggle_guard() -> MutexGuard<'static, ()> {
        LOCK.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn set_enabled(on: bool) {
        super::ENABLED.store(on, std::sync::atomic::Ordering::Relaxed);
    }

    /// Hold the lock *and* pin the switch for the duration of a test, restoring
    /// it on drop. Every test whose behaviour depends on the switch must use
    /// this: taking the lock only in the test that turns motion *off* still
    /// leaves the tests beside it reading whatever value that one left behind.
    pub struct Pinned {
        _lock: MutexGuard<'static, ()>,
        prev: bool,
    }

    impl Drop for Pinned {
        fn drop(&mut self) {
            set_enabled(self.prev);
        }
    }

    pub fn pin(on: bool) -> Pinned {
        let lock = toggle_guard();
        let prev = super::enabled();
        set_enabled(on);
        Pinned { _lock: lock, prev }
    }
}

/// Re-reads the user's preference. Called once per frame (a single lock read),
/// never per widget.
pub fn refresh() {
    ENABLED.store(
        rustudio_core::rustudio_settings::ui_animations(),
        Ordering::Relaxed,
    );
}

/// Whether motion is on. When off, every helper below is a no-op passthrough.
pub fn enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

/// The duration to hand egui's own widget interpolation (`Style::animation_time`).
pub fn widget_animation_time() -> f32 {
    if enabled() { HOVER } else { 0.0 }
}

// ---------------------------------------------------------------------------
// UI-only animation frames: let the 3D viewport rest while the chrome moves.
//
// Opening a panel or switching a ribbon tab drives `request_repaint()` at the
// display rate for a fifth of a second. Without this, every one of those frames
// also re-renders the whole 3D scene on the GPU even though nothing in the world
// changed — the single biggest reason those animations used to tank the frame
// rate on a phone. The animation drivers mark the frame here; the viewport reads
// the mark and reuses its last rendered texture instead of re-rendering.
//
// Two slots, swapped once per frame in `finish_frame`: a driver marks `next`
// during the frame, and the viewport reads `current` (the previous frame's
// mark). The one-frame lag is invisible across a 0.2 s animation and makes the
// signal independent of whether the animating panel draws before or after the
// viewport in the dock.
// ---------------------------------------------------------------------------

/// Mark this frame as driven by a UI-only animation (a panel entrance/exit, a
/// ribbon height chase, the tab pill). The viewport may reuse its cached scene
/// texture on the following frame instead of re-rendering the world.
pub fn mark_ui_anim(ctx: &Context) {
    if !enabled() {
        return;
    }
    ctx.data_mut(|d| d.insert_temp(Id::new("rforge_ui_anim_next"), true));
}

/// Whether the previous frame was a UI-only animation frame. Read by the 3D
/// viewport to decide whether it can reuse its last rendered texture.
pub fn ui_anim_frame(ctx: &Context) -> bool {
    ctx.data(|d| d.get_temp::<bool>(Id::new("rforge_ui_anim_current")).unwrap_or(false))
}

/// Whether an animation has marked *this* frame already. The chrome panels draw
/// before the viewport, so on the first frame of a ribbon height chase this is
/// true while `ui_anim_frame` is still false. OR-ing the two slots is what makes
/// the target hold start on the first moving frame instead of one frame late —
/// that late frame was a full render-target rebuild at an intermediate size.
pub fn ui_anim_marked(ctx: &Context) -> bool {
    ctx.data(|d| d.get_temp::<bool>(Id::new("rforge_ui_anim_next")).unwrap_or(false))
}

/// Either slot: the frame is animating, whether the mark landed before or after
/// the viewport drew. Order-independent, and inclusive at both ends.
pub fn ui_anim_now(ctx: &Context) -> bool {
    ui_anim_frame(ctx) || ui_anim_marked(ctx)
}

/// End-of-frame swap: this frame's marks become the next frame's signal, and the
/// marks reset. Call once per frame after every animation driver has run.
pub fn end_ui_anim_frame(ctx: &Context) {
    ctx.data_mut(|d| {
        let next = d.get_temp::<bool>(Id::new("rforge_ui_anim_next")).unwrap_or(false);
        d.insert_temp(Id::new("rforge_ui_anim_current"), next);
        d.insert_temp(Id::new("rforge_ui_anim_next"), false);
    });
}

/// Ease-out cubic: quick to react, soft to land.
fn out_cubic(t: f32) -> f32 {
    let u = 1.0 - t.clamp(0.0, 1.0);
    1.0 - u * u * u
}

/// Ease-out with a small overshoot, for entrances. Peaks around 1.02.
fn out_back(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    let u = t - 1.0;
    let s = 0.9;
    1.0 + (s + 1.0) * u * u * u + s * u * u
}

/// Ease-out with a livelier overshoot (peaks around 1.10). This is what makes a
/// window or panel read as "springing into place" instead of just fading up.
fn out_spring(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    let u = t - 1.0;
    let s = 1.9;
    1.0 + (s + 1.0) * u * u * u + s * u * u
}

/// The springy curve applied to an already-normalised progress (0..1).
pub fn spring(t: f32) -> f32 {
    out_spring(t)
}

/// Animate towards `target` over `secs`. Returns `target` instantly when motion
/// is off or `secs` is zero.
pub fn value(ctx: &Context, id: Id, target: f32, secs: f32) -> f32 {
    if !enabled() || secs <= 0.0 {
        return target;
    }
    ctx.animate_value_with_time(id, target, secs)
}

/// 0.0 -> 1.0 while `on`, eased. The workhorse for hover/presence.
fn bool_eased(ctx: &Context, id: Id, on: bool, secs: f32, ease: fn(f32) -> f32) -> f32 {
    if !enabled() || secs <= 0.0 {
        return if on { 1.0 } else { 0.0 };
    }
    ctx.animate_bool_with_time_and_easing(id, on, secs, ease)
}

/// Hover progress for a control (0 = resting, 1 = fully hovered).
pub fn hover(ctx: &Context, id: Id, hovered: bool) -> f32 {
    bool_eased(ctx, id, hovered, HOVER, out_cubic)
}

/// Press progress for a control (0 = released, 1 = fully pressed).
pub fn press(ctx: &Context, id: Id, pressed: bool) -> f32 {
    bool_eased(ctx, id, pressed, PRESS, out_cubic)
}

/// Presence of something that appears/disappears (window, modal, toast).
/// Slight overshoot on the way in, plain ease on the way out.
pub fn presence(ctx: &Context, id: Id, open: bool) -> f32 {
    bool_eased(ctx, id, open, WINDOW, out_back)
}

/// Like [`presence`] but springier: for windows and panels, where the overshoot
/// is what makes the movement noticeable.
pub fn spring_presence(ctx: &Context, id: Id, open: bool) -> f32 {
    bool_eased(ctx, id, open, WINDOW, out_spring)
}

/// A state flip over `secs` with the springy curve (collapse/expand, rail moves).
pub fn spring_value(ctx: &Context, id: Id, on: bool, secs: f32) -> f32 {
    bool_eased(ctx, id, on, secs, out_spring)
}

/// A plain eased state flip over `secs`, honouring the motion switch. Use this
/// instead of calling `ctx.animate_bool_with_time` directly, so the user's
/// "Interface animations" setting actually reaches every animated surface.
pub fn flip(ctx: &Context, id: Id, on: bool, secs: f32) -> f32 {
    bool_eased(ctx, id, on, secs, out_cubic)
}

/// Ease-out cubic applied to an already-normalised progress (0..1).
pub fn ease_out(t: f32) -> f32 {
    out_cubic(t)
}

/// Time-based entrance progress, for anything that knows when it appeared.
///
/// egui's animation map returns the target on the very first call, so it cannot
/// animate a *first* appearance. Driving an entrance from an `Instant` instead
/// needs no retained state at all: no map entry, no seeding frame, and the
/// caller simply stops asking for redraws once the value reaches 1.
pub fn progress(elapsed_secs: f32, dur: f32) -> f32 {
    if !enabled() || dur <= 0.0 {
        return 1.0;
    }
    out_cubic((elapsed_secs / dur).clamp(0.0, 1.0))
}

/// True while a time-based entrance still needs frames.
pub fn settling(elapsed_secs: f32, dur: f32) -> bool {
    enabled() && elapsed_secs < dur
}

// ------------------------------------------------------------------ paint helpers
//
// All of these are pure arithmetic: no allocation, no painter state.

/// Linear blend between two colours (`t` = 0 gives `a`, 1 gives `b`).
pub fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    if t <= 0.0 {
        return a;
    }
    if t >= 1.0 {
        return b;
    }
    let l = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgba_unmultiplied(l(a.r(), b.r()), l(a.g(), b.g()), l(a.b(), b.b()), l(a.a(), b.a()))
}

/// Multiply a colour's alpha, for fades.
/// A real radial gradient, as a triangle fan with per-vertex alpha.
///
/// Stacked translucent circles read as visible rings on a phone panel, which is
/// what makes a "glow" look cheap. This interpolates alpha across the radius
/// instead, so the falloff is continuous and there is no banding. Four rings
/// approximate a smooth shoulder; 48 segments keep the rim round at any size.
///
/// `peak` is the opacity at the centre (0..1). Nothing is drawn at `peak <= 0`.
pub fn radial_glow(p: &egui::Painter, center: Pos2, radius: f32, color: Color32, peak: f32) {
    if peak <= 0.002 || radius <= 0.5 || color.a() == 0 {
        return;
    }
    const SEG: usize = 48;
    const RINGS: [(f32, f32); 4] = [(0.0, 1.0), (0.30, 0.62), (0.60, 0.22), (1.0, 0.0)];
    let mut mesh = egui::epaint::Mesh::default();
    for (frac, mul) in RINGS {
        let r = radius * frac;
        let col = fade(color, peak * mul);
        if frac == 0.0 {
            mesh.vertices.push(egui::epaint::Vertex {
                pos: center,
                uv: egui::epaint::WHITE_UV,
                color: col,
            });
            continue;
        }
        for s in 0..SEG {
            let a = std::f32::consts::TAU * (s as f32 / SEG as f32);
            mesh.vertices.push(egui::epaint::Vertex {
                pos: center + egui::vec2(a.cos(), a.sin()) * r,
                uv: egui::epaint::WHITE_UV,
                color: col,
            });
        }
    }
    // Centre fan, then a quad strip between each pair of rings.
    for s in 0..SEG {
        let n = (s + 1) % SEG;
        mesh.indices.extend_from_slice(&[0, 1 + s as u32, 1 + n as u32]);
    }
    for ring in 0..2 {
        let a0 = 1 + ring * SEG;
        let b0 = a0 + SEG;
        for s in 0..SEG {
            let n = (s + 1) % SEG;
            let (a, an) = (a0 + s, a0 + n);
            let (b, bn) = (b0 + s, b0 + n);
            mesh.indices.extend_from_slice(&[
                a as u32, b as u32, bn as u32,
                a as u32, bn as u32, an as u32,
            ]);
        }
    }
    p.add(egui::Shape::mesh(mesh));
}

/// A vertical (or horizontal, with `horizontal`) two-colour gradient fill.
/// Two triangles, so it costs the same as a flat rect.
pub fn gradient(p: &egui::Painter, r: Rect, from: Color32, to: Color32, horizontal: bool) {
    if r.width() <= 0.0 || r.height() <= 0.0 {
        return;
    }
    let (a, b, c, d) = if horizontal {
        (from, to, to, from)
    } else {
        (from, from, to, to)
    };
    let mut mesh = egui::epaint::Mesh::default();
    for (pos, color) in [
        (r.min, a),
        (egui::pos2(r.max.x, r.min.y), b),
        (r.max, c),
        (egui::pos2(r.min.x, r.max.y), d),
    ] {
        mesh.vertices.push(egui::epaint::Vertex {
            pos,
            uv: egui::epaint::WHITE_UV,
            color,
        });
    }
    mesh.indices.extend_from_slice(&[0, 1, 2, 0, 2, 3]);
    p.add(egui::Shape::mesh(mesh));
}

/// Per-item progress for a list that appears or leaves as a group.
///
/// `t` is the group's 0..1 clock; item `i` of `n` starts at `spread * i / n` and
/// then runs for the remaining `1 - spread` of the clock. With `spread == 0`
/// every item moves together. The result is eased, so callers can use it
/// directly as an opacity or a slide fraction.
pub fn stagger(i: usize, n: usize, t: f32, spread: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    if spread <= 0.0 || n <= 1 {
        return out_cubic(t);
    }
    let lead = spread * (i as f32 / (n - 1) as f32).clamp(0.0, 1.0);
    out_cubic(((t - lead) / (1.0 - spread)).clamp(0.0, 1.0))
}

/// Scale a colour's opacity by `t`, preserving its hue.
///
/// `Color32` stores **premultiplied** alpha, so multiplying all four channels is
/// exactly an opacity change: the unmultiplied colour underneath is untouched.
/// That makes this the right tool both for fading something in over time and for
/// a fixed translucent wash or glow (`fade(pal.accent_hero, 0.08)`).
///
/// Do not rebuild the colour with `from_rgba_unmultiplied(c.r(), ..)`: `r()`/`g()`/
/// `b()` are already premultiplied, so that would multiply the alpha in twice and
/// come out visibly too dark.
pub fn fade(c: Color32, t: f32) -> Color32 {
    c.gamma_multiply(t.clamp(0.0, 1.0))
}

/// One exponential-chase step of `shown` toward `target`, where `tau` is the
/// time constant in seconds (smaller = snappier). Frame-rate independent: the
/// result depends on elapsed time, not on how many frames covered it, so a
/// 120 Hz phone and a 30 Hz one sweep at the same speed.
///
/// Use this for values that arrive in bursts (download counters, byte totals)
/// where [`value`]'s fixed-duration tween would restart on every update.
pub fn chase(shown: f32, target: f32, dt: f32, tau: f32) -> f32 {
    if !enabled() || tau <= 0.0 {
        return target;
    }
    let k = 1.0 - (-dt.clamp(0.0, 0.1) / tau).exp();
    let next = shown + (target - shown) * k;
    // Snap the last sliver so a bar reaches exactly 100% instead of crawling.
    if (target - next).abs() < 0.0005 { target } else { next }
}

/// Smoothstepped ping-pong in 0..1 at `speed` cycles per second, for
/// indeterminate progress: a pill that slows at each end instead of snapping
/// back. Pure function of time, so it holds no state.
pub fn pingpong(time: f32, speed: f32) -> f32 {
    let phase = ((time * speed).rem_euclid(2.0) - 1.0).abs();
    phase * phase * (3.0 - 2.0 * phase)
}

/// Raise a rect by `px` as `t` goes 0 -> 1 (the card "lift" on hover).
pub fn lift(r: Rect, t: f32, px: f32) -> Rect {
    r.translate(egui::vec2(0.0, -px * t.clamp(0.0, 1.0)))
}

/// Shift a rect down by `px` while `t` is 0, settling at `t` = 1 (entrance rise).
pub fn rise(r: Rect, t: f32, px: f32) -> Rect {
    r.translate(egui::vec2(0.0, px * (1.0 - t.clamp(0.0, 1.0))))
}

/// Scale a rect about its centre (`s` = 1 leaves it untouched).
pub fn scale(r: Rect, s: f32) -> Rect {
    Rect::from_center_size(r.center(), r.size() * s)
}

/// Scale a rect about an arbitrary anchor, so a window can shrink towards the
/// rail it is minimizing to instead of towards its own centre.
pub fn scale_about(r: Rect, s: f32, anchor: Pos2) -> Rect {
    let s = s.max(0.0);
    Rect::from_min_max(
        anchor + (r.min - anchor) * s,
        anchor + (r.max - anchor) * s,
    )
}

/// A press "squeeze": 1.0 resting, visibly smaller while pressed. Deep enough
/// to read on a phone, where there is no cursor to confirm the hit.
pub fn press_scale(pressed: f32) -> f32 {
    1.0 - 0.09 * pressed.clamp(0.0, 1.0)
}

/// Entrance scale paired with [`spring_presence`]: starts clearly small and
/// springs past 1.0 before settling, which is what makes an opening window
/// noticeable rather than a plain fade.
pub fn presence_scale(t: f32) -> f32 {
    0.90 + 0.10 * t
}

/// A drop shadow that grows with `t`, for lifted cards and focused windows.
/// Returns `None` at rest so callers add no shape at all when nothing moved.
pub fn shadow(r: Rect, t: f32, radius: u8, color: Color32) -> Option<egui::epaint::RectShape> {
    let t = t.clamp(0.0, 1.0);
    if t <= 0.001 {
        return None;
    }
    let s = egui::epaint::Shadow {
        offset: [0, (2.0 + 6.0 * t) as i8],
        blur: (4.0 + 18.0 * t) as u8,
        spread: 0,
        color: fade(color, t),
    };
    Some(s.as_shape(r, egui::CornerRadius::same(radius)))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Shared with the other modules' tests (see `motion::test_support`).
    use super::test_support::toggle_guard;

    #[test]
    fn easing_endpoints_are_exact() {
        for f in [out_cubic, out_back, out_spring] {
            assert!((f(0.0) - 0.0).abs() < 1e-6, "start");
            assert!((f(1.0) - 1.0).abs() < 1e-6, "end");
        }
    }

    #[test]
    fn ease_out_is_front_loaded() {
        // Half way through the clock, most of the distance is already covered.
        assert!(out_cubic(0.5) > 0.8);
    }

    #[test]
    fn overshoot_is_subtle() {
        let peak = (0..=100).map(|i| out_back(i as f32 / 100.0)).fold(0.0_f32, f32::max);
        assert!(peak > 1.0 && peak < 1.05, "peak {peak}");
    }

    #[test]
    fn spring_overshoots_more_than_the_soft_entrance() {
        let peak = |f: fn(f32) -> f32| {
            (0..=200).map(|i| f(i as f32 / 200.0)).fold(0.0_f32, f32::max)
        };
        let soft = peak(out_back);
        let lively = peak(out_spring);
        assert!(lively > soft, "spring {lively} should beat soft {soft}");
        // Noticeable, but not a cartoon bounce.
        assert!(lively > 1.06 && lively < 1.16, "spring peak {lively}");
        assert!((out_spring(1.0) - 1.0).abs() < 1e-6, "must settle exactly");
    }

    #[test]
    fn scale_about_keeps_the_anchor_fixed() {
        let r = Rect::from_min_max(egui::pos2(10.0, 20.0), egui::pos2(110.0, 220.0));
        let anchor = r.min;
        let shrunk = scale_about(r, 0.5, anchor);
        assert_eq!(shrunk.min, anchor, "anchor corner must not move");
        assert_eq!(shrunk.size(), r.size() * 0.5);
        assert_eq!(scale_about(r, 1.0, anchor), r);
        // Collapsing to nothing lands exactly on the anchor.
        let zero = scale_about(r, 0.0, r.max);
        assert_eq!(zero.min, r.max);
        assert_eq!(zero.max, r.max);
    }

    #[test]
    fn shadow_is_absent_at_rest() {
        let r = Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(10.0, 10.0));
        assert!(shadow(r, 0.0, 8, Color32::BLACK).is_none());
        assert!(shadow(r, 1.0, 8, Color32::BLACK).is_some());
    }

    #[test]
    fn mix_clamps_and_matches_endpoints() {
        let a = Color32::from_rgb(10, 20, 30);
        let b = Color32::from_rgb(200, 100, 50);
        assert_eq!(mix(a, b, 0.0), a);
        assert_eq!(mix(a, b, 1.0), b);
        assert_eq!(mix(a, b, -1.0), a);
        assert_eq!(mix(a, b, 2.0), b);
    }

    #[test]
    fn lift_and_rise_are_inverse_at_rest() {
        let r = Rect::from_min_size(egui::pos2(0.0, 10.0), egui::vec2(5.0, 5.0));
        assert_eq!(lift(r, 0.0, 3.0), r);
        assert_eq!(rise(r, 1.0, 3.0), r);
        assert_eq!(lift(r, 1.0, 3.0).min.y, 7.0);
        assert_eq!(rise(r, 0.0, 3.0).min.y, 13.0);
    }

    #[test]
    fn disabled_motion_is_a_passthrough() {
        let _guard = toggle_guard();
        let was = enabled();
        ENABLED.store(false, Ordering::Relaxed);
        let ctx = Context::default();
        assert_eq!(value(&ctx, Id::new("m"), 0.25, WINDOW), 0.25);
        assert_eq!(hover(&ctx, Id::new("m"), true), 1.0);
        assert_eq!(hover(&ctx, Id::new("m"), false), 0.0);
        assert_eq!(presence(&ctx, Id::new("m"), true), 1.0);
        assert_eq!(widget_animation_time(), 0.0);
        assert_eq!(chase(0.1, 0.9, 0.016, WINDOW), 0.9, "no easing when off");
        ENABLED.store(was, Ordering::Relaxed);
    }

    #[test]
    fn chase_moves_toward_target_without_overshoot() {
        let _guard = toggle_guard();
        let mut v = 0.0;
        for _ in 0..300 {
            let next = chase(v, 1.0, 1.0 / 60.0, 0.22);
            assert!(next >= v && next <= 1.0, "monotonic and bounded: {v} -> {next}");
            v = next;
        }
        assert_eq!(v, 1.0, "settles exactly on the target");
    }

    #[test]
    fn chase_is_frame_rate_independent() {
        let _guard = toggle_guard();
        // One long frame and five short ones covering the same 0.1 s must land
        // in the same place, or the meter would speed up on faster devices.
        let one = chase(0.0, 1.0, 0.1, 0.22);
        let mut many = 0.0;
        for _ in 0..5 {
            many = chase(many, 1.0, 0.02, 0.22);
        }
        assert!((one - many).abs() < 0.001, "{one} vs {many}");
    }

    #[test]
    fn chase_snaps_the_final_sliver_and_honours_the_toggle() {
        let _guard = toggle_guard();
        assert_eq!(chase(0.9999, 1.0, 0.0, 0.22), 1.0);
        assert_eq!(chase(0.4, 0.4, 0.016, 0.22), 0.4);
        assert_eq!(chase(0.1, 0.9, 0.016, 0.0), 0.9, "zero tau is instant");
    }

    #[test]
    fn pingpong_stays_in_range_and_reverses() {
        for i in 0..400 {
            let v = pingpong(i as f32 * 0.017, 0.85);
            assert!((0.0..=1.0).contains(&v), "out of range: {v}");
        }
        assert!(pingpong(0.0, 0.85) > 0.99);
        assert!(pingpong(1.0 / 0.85, 0.85) < 0.01);
        // Negative time must not produce a negative fraction.
        assert!((0.0..=1.0).contains(&pingpong(-3.7, 0.85)));
    }

    #[test]
    fn fade_scales_opacity_without_shifting_hue() {
        // Color32 is premultiplied, so the check is on the *unmultiplied* colour:
        // halving the opacity must not change the hue underneath.
        let c = Color32::from_rgb(10, 20, 30);
        let half = fade(c, 0.5);
        assert_eq!(half.a(), 128);
        let un = half.to_srgba_unmultiplied();
        assert_eq!([un[0], un[1], un[2]], [10, 20, 30]);
        assert_eq!(fade(c, 0.0), Color32::TRANSPARENT);
        assert_eq!(fade(c, 1.0), c);
        assert_eq!(fade(c, 2.0), c, "clamped, never brightens");
        // Already-translucent colours scale from their own alpha, not from opaque.
        let wash = fade(c, 0.5);
        assert_eq!(fade(wash, 0.5).a(), 64);
    }

    #[test]
    fn ui_anim_marks_publish_on_the_frame_swap() {
        let _pin = test_support::pin(true);
        let c = Context::default();
        // Nothing marked: the viewport must render normally.
        assert!(!ui_anim_frame(&c));
        mark_ui_anim(&c);
        // The mark is for the *next* frame, so the current one is still clear.
        assert!(!ui_anim_frame(&c), "a mark must not leak into its own frame");
        end_ui_anim_frame(&c);
        assert!(ui_anim_frame(&c), "the swap publishes the mark");
        // A quiet frame (no new mark) clears the signal again.
        end_ui_anim_frame(&c);
        assert!(!ui_anim_frame(&c), "the signal must not stick once motion settles");
    }

    #[test]
    fn ui_anim_now_sees_the_mark_on_the_frame_it_lands() {
        let _pin = test_support::pin(true);
        let c = Context::default();
        assert!(!ui_anim_now(&c));
        // The ribbon draws before the viewport, so this is the state the
        // viewport sees on the *first* frame of a height chase. Reading only
        // `current` missed it and rebuilt the render target at an intermediate
        // size -- the tab-switch dip.
        mark_ui_anim(&c);
        assert!(!ui_anim_frame(&c), "the previous-frame slot is still clear");
        assert!(ui_anim_now(&c), "but this frame is already animating");
        end_ui_anim_frame(&c);
        assert!(ui_anim_now(&c), "and it stays animating across the swap");
        end_ui_anim_frame(&c);
        assert!(!ui_anim_now(&c), "and clears once the motion settles");
    }

    #[test]
    fn ui_anim_now_is_order_independent() {
        let _pin = test_support::pin(true);
        let c = Context::default();
        // Marked after the viewport drew (a panel below it in the frame): the
        // previous-frame slot carries it, and the answer is the same.
        mark_ui_anim(&c);
        end_ui_anim_frame(&c);
        let after = ui_anim_now(&c);
        let c2 = Context::default();
        mark_ui_anim(&c2);
        let before = ui_anim_now(&c2);
        assert!(after && before, "either slot means the frame is animating");
    }

    #[test]
    fn motion_off_never_marks_a_ui_anim_frame() {
        let _pin = test_support::pin(false);
        let c = Context::default();
        mark_ui_anim(&c);
        end_ui_anim_frame(&c);
        assert!(!ui_anim_frame(&c), "with animations off the viewport always renders");
        assert!(!ui_anim_now(&c), "and the viewport never holds its target");
    }
}
