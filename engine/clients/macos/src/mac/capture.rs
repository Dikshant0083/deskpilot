//! ScreenCaptureKit stills (SCScreenshotManager, macOS 14). Private mode
//! renders only the bound app's windows (the window server composes nothing
//! else); full screen leaves out this app's own windows.

use std::ffi::c_void;
use std::sync::mpsc::channel;
use std::time::Duration;

use block2::RcBlock;
use core_foundation::base::CFRetain;
use core_graphics::display::CGDisplay;
use core_graphics::image::CGImage;
use foreign_types::ForeignType;
use freefall_client_core::backend::{Capture, Frame};
use freefall_client_core::privacy::{CapturePlan, TargetBinding, WindowInfo};
use freefall_client_core::protocol::DisplayInfo;
use objc2::encode::{Encode, Encoding};
use objc2::rc::{Allocated, Retained};
use objc2::runtime::AnyObject;
use objc2::{class, msg_send};
use objc2_foundation::{NSArray, NSError};

#[link(name = "ScreenCaptureKit", kind = "framework")]
unsafe extern "C" {}

/// Longest frame edge in pixels (the model gains nothing from more).
const MAX_EDGE: f64 = 1920.0;
/// Same quality as the Windows and macOS clients' frames.
const QUALITY: u8 = 70;
/// kCVPixelFormatType_32BGRA.
const BGRA: u32 = u32::from_be_bytes(*b"BGRA");
const WAIT: Duration = Duration::from_secs(5);

#[repr(C)]
#[derive(Clone, Copy)]
struct Rect {
    x: f64,
    y: f64,
    w: f64,
    h: f64,
}

// SAFETY: the same layout as CGRect on 64-bit macOS.
unsafe impl Encode for Rect {
    const ENCODING: Encoding = Encoding::Struct(
        "CGRect",
        &[
            Encoding::Struct("CGPoint", &[Encoding::Double, Encoding::Double]),
            Encoding::Struct("CGSize", &[Encoding::Double, Encoding::Double]),
        ],
    );
}

fn describe(err: *mut NSError) -> String {
    if err.is_null() {
        return "unknown error".into();
    }
    // SAFETY: a live NSError handed to the completion handler.
    unsafe { (*err).localizedDescription().to_string() }
}

/// The windows and apps ScreenCaptureKit may capture now.
fn shareable() -> Result<Retained<AnyObject>, String> {
    let (tx, rx) = channel::<Result<usize, String>>();
    let block = RcBlock::new(move |content: *mut AnyObject, err: *mut NSError| {
        // SAFETY: a live object or null; we keep our own reference.
        let r = unsafe { Retained::retain(content) }
            .map(|c| Retained::into_raw(c) as usize)
            .ok_or_else(|| describe(err));
        let _ = tx.send(r);
    });
    // SAFETY: the documented class method; the block lives until it is called.
    unsafe {
        let _: () = msg_send![class!(SCShareableContent), getShareableContentExcludingDesktopWindows: true, onScreenWindowsOnly: true, completionHandler: &*block];
    }
    let p = rx
        .recv_timeout(WAIT)
        .map_err(|_| "capture: no answer from ScreenCaptureKit")?
        .map_err(|e| format!("capture: {e} (allow Deskpilot in Screen Recording)"))?;
    // SAFETY: the reference taken in the block.
    unsafe { Retained::from_raw(p as *mut AnyObject) }.ok_or_else(|| "capture: no content".into())
}

fn objects(of: &AnyObject, list: &'static str) -> Vec<Retained<AnyObject>> {
    let arr: Option<Retained<NSArray<AnyObject>>> = match list {
        // SAFETY: both are NSArray properties of SCShareableContent.
        "displays" => unsafe { msg_send![of, displays] },
        _ => unsafe { msg_send![of, applications] },
    };
    arr.map(|a| a.iter().collect()).unwrap_or_default()
}

pub struct MacCapture {
    target: Option<TargetBinding>,
}

impl MacCapture {
    pub fn new(target: Option<TargetBinding>) -> Result<MacCapture, String> {
        Ok(MacCapture { target })
    }

    fn still(filter: &AnyObject, source: Rect, width: usize, height: usize) -> Result<CGImage, String> {
        // SAFETY: documented SCStreamConfiguration setters.
        let cfg: Retained<AnyObject> = unsafe { msg_send![class!(SCStreamConfiguration), new] };
        unsafe {
            let _: () = msg_send![&*cfg, setWidth: width];
            let _: () = msg_send![&*cfg, setHeight: height];
            let _: () = msg_send![&*cfg, setSourceRect: source];
            let _: () = msg_send![&*cfg, setPixelFormat: BGRA];
            let _: () = msg_send![&*cfg, setShowsCursor: true];
        }
        let (tx, rx) = channel::<Result<usize, String>>();
        let block = RcBlock::new(move |image: *mut c_void, err: *mut NSError| {
            let r = if image.is_null() {
                Err(describe(err))
            } else {
                // SAFETY: keep the image past the handler.
                Ok(unsafe { CFRetain(image as *const c_void) } as usize)
            };
            let _ = tx.send(r);
        });
        // SAFETY: the documented class method (macOS 14).
        unsafe {
            let _: () = msg_send![class!(SCScreenshotManager), captureImageWithFilter: filter, configuration: &*cfg, completionHandler: &*block];
        }
        let p = rx.recv_timeout(WAIT).map_err(|_| "capture: no picture in time")??;
        // SAFETY: the reference taken in the block (create rule).
        Ok(unsafe { CGImage::from_ptr(p as *mut _) })
    }

    fn jpeg(img: &CGImage) -> Result<(Vec<u8>, u32, u32), String> {
        let (w, h, row) = (img.width(), img.height(), img.bytes_per_row());
        if img.bits_per_pixel() != 32 || w == 0 || h == 0 || w > u16::MAX as usize || h > u16::MAX as usize {
            return Err("capture: unexpected picture format".into());
        }
        let data = img.data();
        let bytes = data.bytes();
        let mut packed = Vec::with_capacity(w * h * 4);
        for y in 0..h {
            packed.extend_from_slice(&bytes[y * row..y * row + w * 4]);
        }
        let mut out = Vec::new();
        jpeg_encoder::Encoder::new(&mut out, QUALITY)
            .encode(&packed, w as u16, h as u16, jpeg_encoder::ColorType::Bgra)
            .map_err(|e| format!("jpeg: {e}"))?;
        Ok((out, w as u32, h as u32))
    }
}

impl Capture for MacCapture {
    fn displays(&self) -> Vec<DisplayInfo> {
        CGDisplay::active_displays()
            .unwrap_or_default()
            .into_iter()
            .map(|id| {
                let d = CGDisplay::new(id);
                let b = d.bounds();
                let px = d.display_mode().map_or(b.size.width, |m| m.pixel_width() as f64);
                DisplayInfo {
                    id,
                    width_pt: b.size.width,
                    height_pt: b.size.height,
                    scale: if b.size.width > 0.0 { px / b.size.width } else { 1.0 },
                    origin: [b.origin.x, b.origin.y],
                }
            })
            .collect()
    }

    fn display_bounds(&self, display: u32) -> Option<[f64; 4]> {
        let ids = CGDisplay::active_displays().ok()?;
        ids.contains(&display).then(|| {
            let b = CGDisplay::new(display).bounds();
            [b.origin.x, b.origin.y, b.size.width, b.size.height]
        })
    }

    fn windows(&self) -> Vec<WindowInfo> {
        super::windows()
    }

    fn grab(&mut self, display: u32, plan: &CapturePlan) -> Result<Frame, String> {
        let bounds = self.display_bounds(display).ok_or("capture: that display is gone")?;
        let scale = self.displays().iter().find(|d| d.id == display).map_or(1.0, |d| d.scale);
        let content = shareable()?;
        let sc_display = objects(&content, "displays")
            .into_iter()
            // SAFETY: SCDisplay.displayID.
            .find(|d| {
                let id: u32 = unsafe { msg_send![&**d, displayID] };
                id == display
            })
            .ok_or("capture: ScreenCaptureKit does not list that display")?;
        let apps = objects(&content, "applications");
        let pid_of = |a: &AnyObject| -> u32 {
            // SAFETY: SCRunningApplication.processID.
            let pid: i32 = unsafe { msg_send![a, processID] };
            pid as u32
        };
        let private = plan.keep.is_some();
        let owner = if private {
            let t = self.target.ok_or("capture: Private mode without a bound target")?;
            if super::start_time(t.pid) != Some(t.start_time) {
                return Err("capture: the target app quit".into());
            }
            Some(t)
        } else {
            None
        };
        let none: Retained<NSArray<AnyObject>> = NSArray::from_slice(&[]);
        let alloc: Allocated<AnyObject> = unsafe { msg_send![class!(SCContentFilter), alloc] };
        let filter: Option<Retained<AnyObject>> = match owner {
            Some(t) => {
                let app = apps
                    .into_iter()
                    .find(|a| pid_of(a) == t.pid)
                    .ok_or("capture: no window of the target app on screen")?;
                let only = NSArray::from_retained_slice(&[app]);
                // SAFETY: documented initializer: only this app's windows.
                unsafe { msg_send![alloc, initWithDisplay: &*sc_display, includingApplications: &*only, exceptingWindows: &*none] }
            }
            None => {
                let me = std::process::id();
                let own: Vec<Retained<AnyObject>> = apps.into_iter().filter(|a| pid_of(a) == me).collect();
                let own = NSArray::from_retained_slice(&own);
                // SAFETY: documented initializer: the display without this app.
                unsafe { msg_send![alloc, initWithDisplay: &*sc_display, excludingApplications: &*own, exceptingWindows: &*none] }
            }
        };
        let filter = filter.ok_or("capture: no content filter")?;
        let r = plan.region;
        let source = Rect {
            x: r[0] - bounds[0],
            y: r[1] - bounds[1],
            w: r[2],
            h: r[3],
        };
        let fit = (MAX_EDGE / (r[2].max(r[3]) * scale)).min(1.0);
        let (w, h) = ((r[2] * scale * fit).round().max(1.0) as usize, (r[3] * scale * fit).round().max(1.0) as usize);
        let img = Self::still(&filter, source, w, h)?;
        let (jpeg, width, height) = Self::jpeg(&img)?;
        // The app could have quit while the picture was taken: never send a reused pid's pixels.
        if let Some(t) = owner
            && super::start_time(t.pid) != Some(t.start_time)
        {
            return Err("capture: the target app quit".into());
        }
        Ok(Frame { jpeg, width, height, owner })
    }
}
