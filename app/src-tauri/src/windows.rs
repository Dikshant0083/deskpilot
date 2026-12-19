//! The three windows: the main one, the small status pill that floats while
//! the agent works, and the click-through overlay that draws its cursor.

use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::json;
use tauri::{
    AppHandle, Emitter, LogicalSize, Manager, PhysicalPosition, WebviewUrl, WebviewWindow, WebviewWindowBuilder,
};

const PILL: (f64, f64) = (440.0, 60.0);
const PILL_ASKING: (f64, f64) = (440.0, 168.0);

/// The main window was minimized for the running task, not by the user.
static TUCKED: AtomicBool = AtomicBool::new(false);

pub fn create(app: &AppHandle) -> tauri::Result<()> {
    WebviewWindowBuilder::new(app, "main", WebviewUrl::App("index.html".into()))
        .title("Deskpilot")
        .inner_size(460.0, 700.0)
        .min_inner_size(380.0, 520.0)
        .build()?;
    floating(app, "pill", "pill.html")?
        .inner_size(PILL.0, PILL.1)
        .build()?;
    let overlay = floating(app, "overlay", "overlay.html")?.build()?;
    overlay.set_ignore_cursor_events(true)
}

fn floating<'a>(
    app: &'a AppHandle,
    label: &str,
    page: &str,
) -> tauri::Result<WebviewWindowBuilder<'a, tauri::Wry, AppHandle>> {
    Ok(WebviewWindowBuilder::new(app, label, WebviewUrl::App(page.into()))
        .title("Deskpilot")
        .transparent(true)
        .decorations(false)
        .shadow(false)
        .resizable(false)
        .always_on_top(true)
        .skip_taskbar(true)
        .focused(false)
        .focusable(false)
        .visible(false)
        // The agent must not see its own prompts in the screenshots.
        .content_protected(!visible_in_captures()))
}

/// Development only: let screenshots show the floating windows.
fn visible_in_captures() -> bool {
    cfg!(debug_assertions) && std::env::var_os("DESKPILOT_SHOW_IN_CAPTURES").is_some()
}

pub fn show_main(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.unminimize();
        let _ = w.show();
        let _ = w.set_focus();
    }
}

/// Show what fits the phase: the pill while something happens, and the main
/// window out of the way while the agent has the real mouse.
pub fn follow(app: &AppHandle, phase: &str, mode: &str) {
    let active = matches!(phase, "listening" | "live" | "working" | "waiting");
    if let Some(pill) = app.get_webview_window("pill") {
        if active {
            place_pill(&pill, if phase == "waiting" { PILL_ASKING } else { PILL });
        }
        if pill.is_visible().unwrap_or(false) != active {
            let _ = if active { pill.show() } else { pill.hide() };
        }
    }
    let Some(main) = app.get_webview_window("main") else { return };
    if !visible_in_captures() {
        let _ = main.set_content_protected(active);
    }
    if matches!(phase, "working" | "live") && mode == "drive" {
        if !main.is_minimized().unwrap_or(true) && main.is_visible().unwrap_or(false) {
            TUCKED.store(true, Ordering::Relaxed);
            let _ = main.minimize();
        }
    } else if !active && TUCKED.swap(false, Ordering::Relaxed) {
        let _ = main.unminimize();
    }
}

fn place_pill(pill: &WebviewWindow, (w, h): (f64, f64)) {
    let Ok(Some(m)) = pill.primary_monitor() else { return };
    let (scale, area) = (m.scale_factor(), m.work_area());
    let _ = pill.set_size(LogicalSize::new(w, h));
    let x = area.position.x as f64 + (area.size.width as f64 - w * scale) / 2.0;
    let y = area.position.y as f64 + area.size.height as f64 - (h + 20.0) * scale;
    let _ = pill.set_position(PhysicalPosition::new(x, y));
}

/// Physical pixels per unit of the agent's coordinates: Windows reports
/// physical pixels, macOS points.
fn per_unit(scale: f64) -> f64 {
    if cfg!(target_os = "macos") { scale } else { 1.0 }
}

/// `[x, y, w, h]` in the agent's coordinates.
fn rect(pos: PhysicalPosition<i32>, size: tauri::PhysicalSize<u32>, scale: f64) -> [f64; 4] {
    let u = per_unit(scale);
    [pos.x as f64 / u, pos.y as f64 / u, size.width as f64 / u, size.height as f64 / u]
}

fn inside([x, y, w, h]: [f64; 4], (px, py): (f64, f64)) -> bool {
    px >= x && py >= y && px < x + w && py < y + h
}

/// Glide the drawn cursor to a point. False when no monitor shows it.
pub fn point_at(app: &AppHandle, x: f64, y: f64) -> bool {
    let Some(overlay) = app.get_webview_window("overlay") else { return false };
    let monitors = overlay.available_monitors().unwrap_or_default();
    let Some((m, r)) = monitors
        .iter()
        .map(|m| (m, rect(*m.position(), *m.size(), m.scale_factor())))
        .find(|(_, r)| inside(*r, (x, y)))
    else {
        return false;
    };
    if overlay.outer_position().ok() != Some(*m.position()) || overlay.inner_size().ok() != Some(*m.size()) {
        let _ = overlay.set_position(*m.position());
        let _ = overlay.set_size(*m.size());
    }
    if !overlay.is_visible().unwrap_or(false) {
        let _ = overlay.show();
    }
    let css = per_unit(m.scale_factor()) / m.scale_factor();
    let _ = app.emit_to("overlay", "pointer", json!({ "x": (x - r[0]) * css, "y": (y - r[1]) * css }));
    true
}

pub fn hide_pointer(app: &AppHandle) {
    if let Some(overlay) = app.get_webview_window("overlay")
        && overlay.is_visible().unwrap_or(false)
    {
        let _ = overlay.hide();
    }
}

/// Real input about to land on one of our own windows: the agent must never
/// answer its own "Are you sure?" or change its own settings.
/// `at_pointer`: a button goes down where the pointer already is.
pub fn is_ours(app: &AppHandle, points: &[(f64, f64)], at_pointer: bool, keys: bool) -> bool {
    ["main", "pill"]
        .iter()
        .filter_map(|l| app.get_webview_window(l))
        .filter(|w| w.is_visible().unwrap_or(true) && !w.is_minimized().unwrap_or(false))
        .any(|w| {
            // Not readable: refuse rather than guess.
            let (Ok(pos), Ok(size), Ok(scale)) = (w.outer_position(), w.outer_size(), w.scale_factor()) else {
                return true;
            };
            let r = rect(pos, size, scale);
            let pointer = || match app.cursor_position() {
                Ok(p) => inside(r, (p.x / per_unit(scale), p.y / per_unit(scale))),
                Err(_) => true,
            };
            (keys && w.is_focused().unwrap_or(true))
                || points.iter().any(|p| inside(r, *p))
                || (at_pointer && pointer())
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edges_belong_to_one_window_only() {
        let r = [100.0, 50.0, 200.0, 100.0];
        assert!(inside(r, (100.0, 50.0)));
        assert!(inside(r, (299.9, 149.9)));
        assert!(!inside(r, (300.0, 60.0)));
        assert!(!inside(r, (99.9, 60.0)));
    }
}
