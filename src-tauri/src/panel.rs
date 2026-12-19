// Ported from upstream Panel/FloatingPanelController.swift, PanelPointerWatcher.swift
// and the drag half of FloatingPanel.sendEvent.
//! The floating panel window: transparent, always on top, never activated.
//!
//! Input model (same as upstream, re-expressed for Win32):
//! - The window is click-through (`WS_EX_TRANSPARENT`) everywhere except the visible shapes the UI
//!   reports (the rail's berth outline, the open card's bubble). A sampler on its own thread reads the
//!   cursor and flips the style, so the desktop behind the transparent margin keeps working. The test is
//!   the outline itself (`win::input_hit`, from `crate::outline`), not a bounding rect: a card's
//!   full-width hover band and a rail's rectangular corners must not take clicks.
//! - Hover enter *and* leave come from that sampler, never from DOM events:
//!   a non-activated WebView does not reliably deliver mouseleave.
//! - A press on the rail starts a drag that the sampler carries until the
//!   button is released; a release without movement is a click.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager, WebviewUrl, WebviewWindow, WebviewWindowBuilder};

use crate::placement::{Dock, Edge, Geometry, Layout, Placement, Rect, Size, DOCK_DISTANCE};
use crate::win;

pub const LABEL: &str = "panel";

/// Movement before a press becomes a drag, in DIPs.
const DRAG_SLOP: f64 = 3.0;

/// Windows difference: when the rail changes shape (dock <-> float, a turn between axes) the window
/// keeps covering the old shape until the UI says its animation has settled. If it never does, this
/// long after the change.
const SETTLE_FALLBACK: Duration = Duration::from_millis(1500);

// Windows difference: animate the HWND origin on upstream’s spring. Its final shrink changes
// only size, so WebView2 never has to repaint a rebased canvas at that boundary.
const GLIDE_RESPONSE: f64 = 0.32;
const GLIDE_DAMPING: f64 = 0.86;
/// The spring is at rest when it is within this of its end.
const GLIDE_REST: f64 = 0.0005;

/// How far along a spring (response 0.32, damping 0.86) is, `t` seconds after it started: 0 to 1.
fn spring(t: f64) -> f64 {
    let omega = 2.0 * std::f64::consts::PI / GLIDE_RESPONSE;
    let decay = GLIDE_DAMPING * omega;
    let damped = omega * (1.0 - GLIDE_DAMPING * GLIDE_DAMPING).sqrt();
    1.0 - (-decay * t).exp() * ((damped * t).cos() + decay / damped * (damped * t).sin())
}

#[derive(Default)]
pub struct PanelState {
    pub geometry: Option<Geometry>,
    pub placement: Placement,
    pub layout: Option<Layout>,
    pub hit_rects: Vec<Rect>,
    pub grab_area: Option<Rect>,
    pub monitor: Option<win::MonitorInfo>,
    press: Option<Press>,
    last_pointer: Option<(i32, i32)>,
    last_buttons: (bool, bool),
    pointer_dirty: bool,
    /// Windows difference: local canvas dimensions held until both springs settle.
    room: Option<Size>,
    glide: Option<Glide>,
    glide_thread: bool,
    ui_settled: bool,
    settle_by: Option<Instant>,
}

#[derive(Clone, Copy)]
struct Glide {
    since: Instant,
    /// The window's origin minus the placement's, DIPs, when it started.
    from: (f64, f64),
}

impl Glide {
    fn age(&self, now: Instant) -> f64 {
        now.saturating_duration_since(self.since).as_secs_f64()
    }

    /// What is left of `from` after `age` seconds.
    fn residual(&self, now: Instant) -> (f64, f64) {
        let left = 1.0 - spring(self.age(now));
        (self.from.0 * left, self.from.1 * left)
    }

    /// Whether it has come to rest (the spring never lands exactly: when it is within `GLIDE_REST`
    /// of its end, and past the first swing, where it starts out near it).
    fn done(&self, now: Instant) -> bool {
        self.age(now) > 0.1 && (1.0 - spring(self.age(now))).abs() < GLIDE_REST
    }
}

impl PanelState {
    fn display_update(&mut self, monitor: win::MonitorInfo, frame_px: Option<(i32, i32, i32, i32)>) -> Option<Layout> {
        let geometry = self.geometry?;
        let changed = self.monitor.as_ref() != Some(&monitor);
        // Keep an active drag authoritative unless its coordinate system changed.
        if !changed && self.press.is_some() {
            return None;
        }
        let natural = self.placement.layout(monitor.work_dip(), &geometry);
        if changed {
            self.room = None;
            self.glide = None;
        }
        let layout = self.show(natural, Instant::now());
        if !changed && frame_px == Some(win::frame_px(layout.frame, monitor.scale)) {
            return None;
        }
        self.press = None;
        self.last_pointer = None;
        self.last_buttons = (false, false);
        self.pointer_dirty = true;
        self.monitor = Some(monitor);
        self.layout = Some(layout);
        Some(layout)
    }

    /// Keep one local canvas throughout the morph, then shrink without rebasing its origin.
    fn show(&self, mut natural: Layout, now: Instant) -> Layout {
        if let Some(room) = self.room {
            natural.frame.w = natural.frame.w.max(room.w);
            natural.frame.h = natural.frame.h.max(room.h);
            natural.morph = true;
        }
        if let Some(glide) = self.glide {
            let (x, y) = glide.residual(now);
            natural.frame.x += x;
            natural.frame.y += y;
        }
        natural
    }

    fn commit(&mut self, natural: Layout, same_display: bool, now: Instant) -> Layout {
        if !same_display {
            self.room = None;
            self.glide = None;
        } else if let Some(prev) = self.layout.filter(|prev| prev.reshapes(&natural) || prev.edge != natural.edge) {
            self.room = Some(Size { w: prev.frame.w.max(natural.frame.w), h: prev.frame.h.max(natural.frame.h) });
            self.glide = Some(Glide { since: now, from: (prev.frame.x - natural.frame.x, prev.frame.y - natural.frame.y) });
            self.ui_settled = false;
            self.settle_by = Some(now + SETTLE_FALLBACK);
        }
        if self.glide.is_some_and(|g| g.done(now)) {
            self.glide = None;
        }
        let layout = self.show(natural, now);
        self.layout = Some(layout);
        layout
    }

    fn needs_glide_thread(&mut self) -> bool {
        if self.glide.is_some() && !self.glide_thread {
            self.glide_thread = true;
            true
        } else {
            false
        }
    }

    /// Time to shrink back to the rail's own window: nothing is pressed, and the UI has finished
    /// animating (or has had long enough).
    fn settle_due(&self, now: Instant) -> bool {
        self.room.is_some() && self.glide.is_none() && self.press.is_none() && (self.ui_settled || self.settle_by.is_some_and(|t| now >= t))
    }

    fn settle(&mut self) -> Option<(Layout, win::MonitorInfo)> {
        self.room.take()?;
        self.settle_by = None;
        let monitor = self.monitor.clone()?;
        let layout = self.placement.layout(monitor.work_dip(), &self.geometry?);
        self.layout = Some(layout);
        self.pointer_dirty = true;
        Some((layout, monitor))
    }

    fn same_display(&self, monitor: &win::MonitorInfo) -> bool {
        self.monitor.as_ref().is_some_and(|m| m.name == monitor.name && m.scale == monitor.scale)
    }

    fn record_pointer(&mut self, point: Option<(i32, i32)>, pressed: bool, dragging: bool) -> bool {
        let changed = self.pointer_dirty || point != self.last_pointer || (pressed, dragging) != self.last_buttons;
        self.pointer_dirty = false;
        self.last_pointer = point;
        self.last_buttons = (pressed, dragging);
        changed
    }
}

struct Press {
    /// Pointer minus rail origin, screen DIPs.
    grab: (f64, f64),
    start: (f64, f64),
    local: (f64, f64),
    dragging: bool,
}

pub type SharedPanel = Arc<Mutex<PanelState>>;

/// The pointer is on the panel or a press is under way: not a moment to move it.
pub fn is_busy(state: &PanelState) -> bool {
    state.press.is_some() || state.last_pointer.is_some()
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
struct PointerEvent {
    /// Window-local DIPs, or None once the pointer has left the window.
    point: Option<(f64, f64)>,
    pressed: bool,
    dragging: bool,
}

pub fn create(app: &AppHandle) -> tauri::Result<WebviewWindow> {
    let window = WebviewWindowBuilder::new(app, LABEL, WebviewUrl::App("panel.html".into()))
        .title("Pulse")
        .transparent(true)
        .decorations(false)
        .shadow(false)
        .always_on_top(true)
        .skip_taskbar(true)
        .resizable(false)
        .focused(false)
        .focusable(false)
        .visible(false)
        .inner_size(400.0, 600.0)
        .build()?;
    win::make_panel_window(&window);
    Ok(window)
}

/// Re-place the window from the stored placement and the UI's geometry.
pub fn place(app: &AppHandle, shared: &SharedPanel) {
    let Some(window) = app.get_webview_window(LABEL) else { return };
    let mut state = shared.lock().unwrap();
    let Some(geometry) = state.geometry else { return };
    let Some(monitor) = win::monitor_named(state.placement.display.as_deref()).or_else(win::primary_monitor) else { return };
    let natural = state.placement.layout(monitor.work_dip(), &geometry);
    let same_display = state.same_display(&monitor);
    let layout = state.commit(natural, same_display, Instant::now());
    state.monitor = Some(monitor.clone());
    let glide = state.needs_glide_thread();
    drop(state);
    if glide { start_glide(app.clone(), shared.clone()); }
    publish(app, &window, &monitor, layout);
}

fn start_glide(app: AppHandle, shared: SharedPanel) {
    std::thread::spawn(move || loop {
        let started = Instant::now();
        let _ = unsafe { windows::Win32::Graphics::Dwm::DwmFlush() };
        // DwmFlush returns at once when composition is off; do not spin.
        if started.elapsed() < Duration::from_millis(4) {
            std::thread::sleep(Duration::from_millis(8));
        }
        place(&app, &shared);
        let mut state = shared.lock().unwrap();
        if state.glide.is_none() {
            state.glide_thread = false;
            return;
        }
    });
}

/// The UI's animation of a change of shape has come to rest: shrink the window to the rail's own
/// frame (now, or once the button is released if the rail is still being dragged).
pub fn ui_settled(app: &AppHandle, shared: &SharedPanel) {
    {
        let mut state = shared.lock().unwrap();
        state.ui_settled = true;
        if !state.settle_due(Instant::now()) {
            return;
        }
    }
    settle(app, shared);
}

fn settle(app: &AppHandle, shared: &SharedPanel) {
    let Some(window) = app.get_webview_window(LABEL) else { return };
    let mut state = shared.lock().unwrap();
    let Some((layout, monitor)) = state.settle() else { return };
    let glide = state.needs_glide_thread();
    drop(state);
    if glide { start_glide(app.clone(), shared.clone()); }
    publish(app, &window, &monitor, layout);
}

// Windows difference: moving the HWND and publishing its coordinates belong to one UI-thread pass.
// Posting SetWindowPos off-thread and emitting immediately could deliver the future layout while the
// window was still at its old origin. No panel lock is held here (SetWindowPos sends window messages).
fn publish(app: &AppHandle, window: &WebviewWindow, monitor: &win::MonitorInfo, layout: Layout) {
    let next = app.clone();
    let window = window.clone();
    let scale = monitor.scale;
    let _ = app.run_on_main_thread(move || {
        win::set_frame_dip(&window, layout.frame, scale);
        crate::backdrop::sync_native(&next);
        let _ = next.emit_to(LABEL, "panel-layout", layout);
    });
}

/// Display changes do not change the device name. Refresh the cached DPI and
/// work area even while hidden, and repair a native DPI-suggested window frame.
pub fn reconcile_display(app: &AppHandle, shared: &SharedPanel) {
    let Some(window) = app.get_webview_window(LABEL) else { return };
    let mut state = shared.lock().unwrap();
    let Some(monitor) = win::monitor_named(state.placement.display.as_deref()).or_else(win::primary_monitor) else { return };
    let Some(layout) = state.display_update(monitor.clone(), win::window_rect_px(&window)) else { return };
    drop(state);
    // The sampler reports a fresh pointer even if it has not moved. Emitting a
    // reset here could race and overwrite that fresh event after unlocking.
    publish(app, &window, &monitor, layout);
}

pub fn start_sampler(app: AppHandle, shared: SharedPanel) {
    std::thread::spawn(move || {
        let mut last_active = Instant::now();
        loop {
            let near = tick(&app, &shared);
            if near {
                last_active = Instant::now();
            }
            // 60 Hz while the pointer is on or near the panel, ~8 Hz otherwise.
            let idle = last_active.elapsed() > Duration::from_millis(500);
            std::thread::sleep(Duration::from_millis(if idle { 120 } else { 16 }));
        }
    });
}

/// One sampler pass. Returns whether the pointer is over or near the window.
fn tick(app: &AppHandle, shared: &SharedPanel) -> bool {
    let Some(window) = app.get_webview_window(LABEL) else { return false };
    if !win::is_visible(&window) {
        return false;
    }
    if shared.lock().unwrap().settle_due(Instant::now()) {
        settle(app, shared);
    }
    let Some(cursor) = win::cursor_pos() else { return false };
    let button = win::left_button_down();

    let mut state = shared.lock().unwrap();
    let Some(frame_px) = win::window_rect_px(&window) else { return false };
    let scale = state.monitor.as_ref().map(|m| m.scale).unwrap_or(1.0);
    let local = (
        (cursor.0 - frame_px.0) as f64 / scale,
        (cursor.1 - frame_px.1) as f64 / scale,
    );
    let frame_w = (frame_px.2 - frame_px.0) as f64 / scale;
    let frame_h = (frame_px.3 - frame_px.1) as f64 / scale;
    let inside_window = local.0 >= 0.0 && local.1 >= 0.0 && local.0 < frame_w && local.1 < frame_h;
    let screen_dip = (cursor.0 as f64 / scale, cursor.1 as f64 / scale);

    // Drag carry / release.
    let mut click: Option<(f64, f64)> = None;
    if let Some(press) = state.press.as_mut() {
        if button {
            let moved = (screen_dip.0 - press.start.0).hypot(screen_dip.1 - press.start.1);
            if press.dragging || moved > DRAG_SLOP {
                press.dragging = true;
                let grab = press.grab;
                drop(state);
                carry(app, shared, &window, cursor, grab);
                state = shared.lock().unwrap();
            }
        } else {
            let press = state.press.take().unwrap();
            if !press.dragging {
                click = Some(press.local);
            }
        }
    }

    // Windows difference: the interactive region is the drawn outline, not the window rectangle.
    // Before the UI has reported any shapes, fall back to the rects it also sends (`set_hit_rects`):
    // coarse, but never leaving the rail unclickable. Once it has reported — even with no shapes —
    // the outlines decide, so an empty report stays click-through instead of blocking the desktop.
    let over_hit = inside_window
        && win::input_hit(local).unwrap_or_else(|| state.hit_rects.iter().any(|r| r.contains(local.0, local.1)));
    let pressed = state.press.is_some();
    let dragging = state.press.as_ref().is_some_and(|p| p.dragging);
    let wants_input = over_hit || pressed;
    let through = !wants_input;

    let rounded = inside_window.then(|| ((local.0 * 4.0) as i32, (local.1 * 4.0) as i32));
    // A stationary release must clear dragging in React too; otherwise the
    // hover card remains suppressed until a later pointer movement.
    let changed = state.record_pointer(rounded, pressed, dragging);
    drop(state);
    // Windows pitfall: the style write sends messages to the UI thread, so not under the panel lock.
    // The helper records the desired state every pass but only queues UI-thread work when Win32 has
    // drifted from it (Tao rewrites `GWL_EXSTYLE` on `show`), so a stationary pointer is cheap.
    win::set_click_through(&window, through);

    if changed || click.is_some() {
        let _ = app.emit_to(
            LABEL,
            "pointer",
            PointerEvent { point: inside_window.then_some(local), pressed, dragging },
        );
    }
    if let Some(point) = click {
        let _ = app.emit_to(LABEL, "rail-click", point);
    }
    inside_window || pressed
}

/// The UI saw a press inside the grab area at window-local `local`.
pub fn press(shared: &SharedPanel, local: (f64, f64)) {
    let mut state = shared.lock().unwrap();
    let (Some(layout), Some(monitor)) = (state.layout, state.monitor.clone()) else { return };
    let Some(grab_area) = state.grab_area.or(Some(layout.rail)) else { return };
    if !grab_area.contains(local.0, local.1) {
        return;
    }
    let Some(cursor) = win::cursor_pos() else { return };
    let screen = (cursor.0 as f64 / monitor.scale, cursor.1 as f64 / monitor.scale);
    let rail_origin = (layout.frame.x + layout.rail.x, layout.frame.y + layout.rail.y);
    state.press = Some(Press {
        grab: (screen.0 - rail_origin.0, screen.1 - rail_origin.1),
        start: screen,
        local,
        dragging: false,
    });
}

/// Upstream `FloatingPanel.carry()`: choose the landing dock from where the
/// pointer is, re-centre the grab when the rail changes shape, record, re-place.
fn carry(app: &AppHandle, shared: &SharedPanel, window: &WebviewWindow, cursor_px: (i32, i32), grab: (f64, f64)) {
    let Some(monitor) = win::monitor_at(cursor_px) else { return };
    let visible = monitor.work_dip();
    let pointer = (cursor_px.0 as f64 / monitor.scale, cursor_px.1 as f64 / monitor.scale);

    let mut state = shared.lock().unwrap();
    let (Some(geometry), Some(layout)) = (state.geometry, state.layout) else { return };
    let rail = Size { w: layout.rail.w, h: layout.rail.h };
    let current_vertical = state.placement.edge().is_vertical();

    let wanted = (
        (pointer.0 - grab.0).max(visible.x).min(visible.right() - rail.w),
        (pointer.1 - grab.1).max(visible.y).min(visible.bottom() - rail.h),
    );
    let rail_bottom = pointer.1 - grab.1 + rail.h;
    let stays_on_bottom = state.placement.dock == Dock::Edge(Edge::Bottom)
        && monitor.bounds_dip().bottom() - rail_bottom <= DOCK_DISTANCE;

    let dock = if !app.state::<crate::state::AppState>().settings().snaps_to_edges {
        Dock::Floating(current_vertical)
    } else if pointer.1 - visible.y <= DOCK_DISTANCE {
        Dock::Edge(Edge::Top)
    } else if stays_on_bottom || monitor.bounds_dip().bottom() - pointer.1 <= DOCK_DISTANCE {
        Dock::Edge(Edge::Bottom)
    } else if visible.bottom() - pointer.1 <= DOCK_DISTANCE {
        Dock::Floating(false)
    } else if wanted.0 - visible.x <= DOCK_DISTANCE {
        Dock::Edge(Edge::Left)
    } else if visible.right() - (wanted.0 + rail.w) <= DOCK_DISTANCE {
        Dock::Edge(Edge::Right)
    } else {
        Dock::Floating(current_vertical)
    };

    let landing_vertical = match dock {
        Dock::Edge(e) => e.is_vertical(),
        Dock::Floating(v) => v,
    };
    let landing_rail = geometry.for_dock(landing_vertical, matches!(dock, Dock::Edge(_))).rail;

    let mut new_grab = grab;
    let origin = if landing_vertical != current_vertical {
        new_grab = (landing_rail.w / 2.0, landing_rail.h / 2.0);
        (pointer.0 - new_grab.0, pointer.1 - new_grab.1)
    } else if landing_rail != rail {
        new_grab = (
            grab.0 - (rail.w - landing_rail.w) / 2.0,
            grab.1 - (rail.h - landing_rail.h) / 2.0,
        );
        (
            (pointer.0 - new_grab.0).max(visible.x).min(visible.right() - landing_rail.w),
            (pointer.1 - new_grab.1).max(visible.y).min(visible.bottom() - landing_rail.h),
        )
    } else {
        wanted
    };

    let (h, v) = Placement::ratios(origin, visible, landing_rail);
    state.placement = Placement { dock, horizontal_ratio: h, vertical_ratio: v, display: Some(monitor.name.clone()) };
    if let Some(press) = state.press.as_mut() {
        press.grab = new_grab;
    }
    let natural = state.placement.layout(visible, &geometry);
    let same_display = state.same_display(&monitor);
    let layout = state.commit(natural, same_display, Instant::now());
    state.monitor = Some(monitor.clone());
    let placement = state.placement.clone();
    let glide = state.needs_glide_thread();
    drop(state);
    if glide { start_glide(app.clone(), shared.clone()); }
    publish(app, window, &monitor, layout);
    crate::store::save_placement(app, &placement);
    let _ = app.emit("placement-changed", &placement);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::placement::Shapes;
    use windows::Win32::Foundation::RECT;

    fn monitor() -> win::MonitorInfo {
        win::MonitorInfo {
            name: "display".into(),
            bounds: RECT { left: 0, top: 0, right: 1920, bottom: 1080 },
            work: RECT { left: 0, top: 0, right: 1920, bottom: 1040 },
            scale: 1.0,
        }
    }

    fn state() -> PanelState {
        let shapes = Shapes { panel: Size { w: 342.0, h: 600.0 }, rail: Size { w: 64.0, h: 400.0 } };
        let mut state = PanelState {
            geometry: Some(Geometry {
                vertical_docked: shapes, vertical_free: shapes,
                horizontal_docked: shapes, horizontal_free: shapes,
            }),
            ..Default::default()
        };
        state.display_update(monitor(), None).unwrap();
        state
    }

    fn press() -> Press {
        Press { grab: (32.0, 20.0), start: (1800.0, 400.0), local: (310.0, 120.0), dragging: true }
    }

    #[test]
    fn same_display_dpi_change_reanchors_and_refreshes_hit_coordinates() {
        let mut state = state();
        state.press = Some(press());
        state.record_pointer(Some((1240, 480)), true, true);
        let mut target = monitor();
        target.scale = 1.5;
        let old_frame = win::frame_px(state.layout.unwrap().frame, 1.0);
        let layout = state.display_update(target.clone(), Some(old_frame)).unwrap();
        assert_eq!(win::frame_px(layout.frame, target.scale).2, target.work.right);
        assert_eq!(state.monitor.as_ref().unwrap().scale, 1.5);
        assert!(state.press.is_none() && state.last_pointer.is_none());
        assert!(state.record_pointer(None, false, false));
        // The pointer at the newly scaled ring still resolves to window-local DIPs.
        let ring_x_px = (layout.frame.x + layout.rail.x + 32.0) * target.scale;
        let local_x = (ring_x_px - layout.frame.x * target.scale) / state.monitor.unwrap().scale;
        assert!(layout.rail.contains(local_x, layout.rail.y + 20.0));
    }

    #[test]
    fn resolution_work_area_and_monitor_removal_recompute_layout() {
        let mut state = state();
        for target in [
            win::MonitorInfo { bounds: RECT { right: 2560, bottom: 1440, ..monitor().bounds }, work: RECT { right: 2560, bottom: 1400, ..monitor().work }, ..monitor() },
            win::MonitorInfo { work: RECT { left: 80, top: 40, right: 1840, bottom: 1000 }, ..monitor() },
            win::MonitorInfo { name: "fallback display".into(), ..monitor() },
        ] {
            let layout = state.display_update(target.clone(), None).unwrap();
            assert_eq!(layout.frame.right(), target.work_dip().right());
            assert_eq!(state.monitor.as_ref(), Some(&target));
            assert_eq!(state.placement.vertical_ratio, 0.5);
            assert_eq!(state.placement.dock, Dock::Edge(Edge::Right));
        }
    }

    #[test]
    fn native_frame_drift_is_repaired_without_interrupting_an_unchanged_drag() {
        let mut state = state();
        let expected = win::frame_px(state.layout.unwrap().frame, 1.0);
        assert!(state.display_update(monitor(), Some(expected)).is_none());
        state.press = Some(press());
        assert!(state.display_update(monitor(), Some((0, 0, 342, 600))).is_none());
        assert!(state.press.is_some());
        state.press = None;
        let layout = state.display_update(monitor(), Some((0, 0, 342, 600))).unwrap();
        assert_eq!(win::frame_px(layout.frame, 1.0), expected);
    }

    fn turned_state() -> PanelState {
        let v = Shapes { panel: Size { w: 342.0, h: 600.0 }, rail: Size { w: 64.0, h: 400.0 } };
        let h = Shapes { panel: Size { w: 600.0, h: 400.0 }, rail: Size { w: 400.0, h: 64.0 } };
        let mut state = state();
        state.geometry = Some(Geometry { vertical_docked: v, vertical_free: v, horizontal_docked: h, horizontal_free: h });
        state.display_update(monitor(), None);
        state
    }

    #[test]
    fn a_change_of_shape_keeps_the_old_window_until_the_ui_settles() {
        let mut state = turned_state();
        let now = Instant::now();
        let before = state.layout.unwrap();
        state.placement.dock = Dock::Edge(Edge::Top);
        let natural = state.placement.layout(monitor().work_dip(), &state.geometry.unwrap());
        let layout = state.commit(natural, true, now);
        assert!(layout.morph);
        assert_eq!((layout.frame.x, layout.frame.y), (before.frame.x, before.frame.y));
        assert_eq!(layout.rail, natural.rail);
        assert!(layout.frame.w >= before.frame.w.max(natural.frame.w));
        assert!(layout.frame.h >= before.frame.h.max(natural.frame.h));
        assert!(state.glide.is_some());
        // The grown layout is what later placements (a drag tick, a display change) show too.
        assert_eq!(state.show(natural, now), layout);
        assert!(!state.settle_due(now));
        state.ui_settled = true;
        assert!(!state.settle_due(now));
        let finished_at = now + Duration::from_secs(2);
        let finished = state.commit(natural, true, finished_at);
        assert!(state.glide.is_none());
        assert!(state.settle_due(finished_at));
        state.press = Some(press());
        assert!(!state.settle_due(finished_at));
        state.press = None;
        let (settled, _) = state.settle().unwrap();
        assert_eq!(settled, natural);
        assert_eq!((settled.frame.x, settled.frame.y), (finished.frame.x, finished.frame.y));
        assert!(!settled.morph && state.room.is_none() && state.settle().is_none());
    }

    #[test]
    fn the_window_settles_on_its_own_if_the_ui_never_reports() {
        let mut state = turned_state();
        let now = Instant::now();
        state.placement.dock = Dock::Floating(true);
        let natural = state.placement.layout(monitor().work_dip(), &state.geometry.unwrap());
        state.commit(natural, true, now);
        assert!(!state.settle_due(now + Duration::from_millis(1000)));
        let finished_at = now + Duration::from_secs(2);
        let finished = state.commit(natural, true, finished_at);
        assert!(state.glide.is_none());
        assert!(state.settle_due(finished_at));
        let (settled, _) = state.settle().unwrap();
        assert_eq!(settled, natural);
        assert_eq!((settled.frame.x, settled.frame.y), (finished.frame.x, finished.frame.y));
    }

    fn assert_morph_keeps_origin_until_shrink(state: &mut PanelState, dock: Dock, now: Instant) {
        let before = state.layout.unwrap();
        state.placement.dock = dock;
        let natural = state.placement.layout(monitor().work_dip(), &state.geometry.unwrap());
        let started = state.commit(natural, true, now);
        assert_eq!((started.frame.x, started.frame.y), (before.frame.x, before.frame.y));
        assert_eq!(started.rail, natural.rail);
        assert!(started.frame.w >= before.frame.w.max(natural.frame.w));
        assert!(started.frame.h >= before.frame.h.max(natural.frame.h));
        assert!(started.morph && state.glide.is_some());

        let finished_at = now + Duration::from_secs(2);
        let finished = state.commit(natural, true, finished_at);
        assert!(state.glide.is_none());
        assert!(state.settle_due(finished_at));
        let (settled, _) = state.settle().unwrap();
        assert_eq!(settled, natural);
        assert_eq!((settled.frame.x, settled.frame.y), (finished.frame.x, finished.frame.y));
    }

    #[test]
    fn four_axis_rotation_keeps_the_window_origin_continuous() {
        let mut state = turned_state();
        let now = Instant::now();
        for (step, dock) in [
            Dock::Edge(Edge::Top),
            Dock::Edge(Edge::Left),
            Dock::Edge(Edge::Bottom),
            Dock::Edge(Edge::Right),
        ].into_iter().enumerate() {
            assert_morph_keeps_origin_until_shrink(&mut state, dock, now + Duration::from_secs(step as u64 * 3));
        }
    }

    #[test]
    fn docking_and_floating_on_one_axis_keep_the_window_origin_continuous() {
        let mut state = turned_state();
        let now = Instant::now();
        assert_morph_keeps_origin_until_shrink(&mut state, Dock::Floating(true), now);
        assert_morph_keeps_origin_until_shrink(&mut state, Dock::Edge(Edge::Right), now + Duration::from_secs(3));
    }

    #[test]
    fn same_shape_or_another_display_does_not_grow_the_window() {
        let mut state = turned_state();
        let now = Instant::now();
        let natural = state.placement.layout(monitor().work_dip(), &state.geometry.unwrap());
        assert!(!state.commit(natural, true, now).morph);
        state.placement.dock = Dock::Edge(Edge::Top);
        let turned = state.placement.layout(monitor().work_dip(), &state.geometry.unwrap());
        let layout = state.commit(turned, false, now);
        assert!(!layout.morph && layout == turned && state.room.is_none());
    }

    #[test]
    fn stationary_drag_release_reports_state_change_for_hover_card() {
        let mut state = state();
        let point = Some((1240, 480));
        assert!(state.record_pointer(point, true, true));
        assert!(!state.record_pointer(point, true, true));
        assert!(state.record_pointer(point, false, false));
        assert!(!state.record_pointer(point, false, false));
    }
}
