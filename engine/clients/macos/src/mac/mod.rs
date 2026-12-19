//! The real macOS backends. Every decision (what may be captured, read or
//! typed) is made in freefall-client-core; these only talk to the OS.

pub mod ax;
pub mod capture;
pub mod input;
pub mod monitor;

use core_foundation::array::CFArray;
use core_foundation::base::{CFType, TCFType};
use core_foundation::dictionary::CFDictionary;
use core_foundation::number::CFNumber;
use core_foundation::string::CFString;
use core_graphics::geometry::CGRect;
use core_graphics::window::{
    copy_window_info, kCGNullWindowID, kCGWindowListExcludeDesktopElements, kCGWindowListOptionOnScreenOnly,
};
use freefall_client_core::backend::Backends;
use freefall_client_core::privacy::{ProcessProbe, TargetBinding, WindowInfo};
use freefall_client_core::session::UserMonitor;

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn AXIsProcessTrusted() -> bool;
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGPreflightScreenCaptureAccess() -> bool;
    fn CGRequestScreenCaptureAccess() -> bool;
}

/// One on-screen window as the window server lists it, front to back.
#[derive(Debug, Clone)]
pub struct Win {
    pub id: u32,
    pub pid: u32,
    pub app: String,
    pub title: String,
    pub rect: [f64; 4],
}

/// Normal (layer 0) on-screen windows, frontmost first.
pub fn window_list() -> Vec<Win> {
    let Some(list) = copy_window_info(
        kCGWindowListOptionOnScreenOnly | kCGWindowListExcludeDesktopElements,
        kCGNullWindowID,
    ) else {
        return Vec::new();
    };
    let list: CFArray = list;
    let mut out = Vec::new();
    for item in list.iter() {
        // SAFETY: every item of CGWindowListCopyWindowInfo is a CFDictionary.
        let d: CFDictionary<CFString, CFType> =
            unsafe { CFDictionary::wrap_under_get_rule(*item as core_foundation::dictionary::CFDictionaryRef) };
        let num = |k: &'static str| {
            d.find(CFString::from_static_string(k))
                .and_then(|v| v.downcast::<CFNumber>())
                .and_then(|n| n.to_i64())
        };
        let text = |k: &'static str| {
            d.find(CFString::from_static_string(k))
                .and_then(|v| v.downcast::<CFString>())
                .map(|s| s.to_string())
                .unwrap_or_default()
        };
        if num("kCGWindowLayer") != Some(0) {
            continue;
        }
        let (Some(id), Some(pid)) = (num("kCGWindowNumber"), num("kCGWindowOwnerPID")) else { continue };
        let Some(bounds) = d
            .find(CFString::from_static_string("kCGWindowBounds"))
            .and_then(|v| v.downcast::<CFDictionary>())
            .and_then(|b| CGRect::from_dict_representation(&b))
        else {
            continue;
        };
        if bounds.size.width < 8.0 || bounds.size.height < 8.0 {
            continue;
        }
        out.push(Win {
            id: id as u32,
            pid: pid as u32,
            app: text("kCGWindowOwnerName"),
            // Empty without Screen Recording permission.
            title: text("kCGWindowName"),
            rect: [bounds.origin.x, bounds.origin.y, bounds.size.width, bounds.size.height],
        });
    }
    out
}

/// Process start time in microseconds since the epoch: pins a pid, which
/// the system can reuse.
pub fn start_time(pid: u32) -> Option<u64> {
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as i32;
    // SAFETY: info is valid for `size` bytes.
    let n = unsafe { libc::proc_pidinfo(pid as i32, libc::PROC_PIDTBSDINFO, 0, (&mut info as *mut libc::proc_bsdinfo).cast(), size) };
    (n == size && info.pbi_pid == pid).then(|| info.pbi_start_tvsec * 1_000_000 + info.pbi_start_tvusec)
}

pub fn binding(pid: u32) -> Option<TargetBinding> {
    start_time(pid).map(|start_time| TargetBinding { pid, start_time })
}

pub struct MacProbe;

impl ProcessProbe for MacProbe {
    fn start_time(&self, pid: u32) -> Option<u64> {
        start_time(pid)
    }
}

/// Every on-screen window with its owner, for Private mode.
pub fn windows() -> Vec<WindowInfo> {
    window_list()
        .into_iter()
        .filter_map(|w| {
            Some(WindowInfo {
                owner: binding(w.pid)?,
                rect: w.rect,
                on_screen: true,
            })
        })
        .collect()
}

/// The app in front: the owner of the frontmost normal window, never this process.
pub fn front() -> Option<TargetBinding> {
    let me = std::process::id();
    window_list().into_iter().find(|w| w.pid != me).and_then(|w| binding(w.pid))
}

/// The owner of the frontmost normal window under a global point.
pub fn owner_at(x: f64, y: f64) -> Option<u32> {
    window_list()
        .into_iter()
        .find(|w| x >= w.rect[0] && y >= w.rect[1] && x < w.rect[0] + w.rect[2] && y < w.rect[1] + w.rect[3])
        .map(|w| w.pid)
}

/// Nothing process-wide to set up: Quartz coordinates are already points.
pub fn init() -> Result<(), String> {
    Ok(())
}

/// The app instance named `name` (its menu-bar name, case ignored) with the
/// frontmost window. When none matches, the error lists the apps on screen.
pub fn find_target(name: &str) -> Result<TargetBinding, String> {
    let want = name.trim().trim_end_matches(".app").to_lowercase();
    let list = window_list();
    let w = list.iter().find(|w| w.app.to_lowercase() == want).ok_or_else(|| {
        let mut names: Vec<&str> = list.iter().map(|w| w.app.as_str()).collect();
        names.dedup();
        format!("no window of an app named {name:?} is on screen (on screen: {})", names.join(", "))
    })?;
    binding(w.pid).ok_or_else(|| format!("{name} quit"))
}

/// Apps with an on-screen window, frontmost first: (name, window title).
pub fn apps() -> Vec<(String, String)> {
    let me = std::process::id();
    let mut out: Vec<(String, String)> = Vec::new();
    for w in window_list() {
        if w.pid != me && !w.app.is_empty() && !out.iter().any(|(n, _)| *n == w.app) {
            let title = if w.title.is_empty() { w.app.clone() } else { w.title };
            out.push((w.app, title));
        }
    }
    out
}

/// What the user still has to allow in System Settings > Privacy & Security.
/// Asks for Screen Recording once, so the app appears in that list.
pub fn missing_permissions() -> Vec<String> {
    let mut out = Vec::new();
    // SAFETY: plain queries.
    unsafe {
        if !AXIsProcessTrusted() {
            out.push("Accessibility".to_string());
        }
        if !CGPreflightScreenCaptureAccess() {
            CGRequestScreenCaptureAccess();
            out.push("Screen Recording".to_string());
        }
    }
    out
}

/// Capture, Accessibility, input and the process probe. `target` is the
/// bound instance in Private mode; None for full screen.
pub fn backends(target: Option<TargetBinding>, background: bool) -> Result<Backends, String> {
    Ok(Backends {
        capture: Box::new(capture::MacCapture::new(target)?),
        ax: Box::new(ax::MacAx::new(background)),
        input: Box::new(input::MacInput::new()?),
        probe: Box::new(MacProbe),
    })
}

/// Esc twice and user takeover, from a listen-only event tap.
pub fn monitor() -> Result<UserMonitor, String> {
    let m = monitor::Monitor::start()?;
    Ok(Box::new(move || m.drain()))
}
