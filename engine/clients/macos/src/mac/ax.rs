//! Accessibility (AXUIElement): the bound app's element table, and acting
//! on one element without the pointer. Only the bound process is read;
//! secure text fields and everything under them are never read.

use std::ffi::c_void;

use core_foundation::array::CFArray;
use core_foundation::base::{CFType, CFTypeRef, TCFType};
use core_foundation::boolean::CFBoolean;
use core_foundation::string::{CFString, CFStringRef};
use core_graphics::geometry::{CGPoint, CGSize};
use freefall_client_core::backend::{Accessibility, AxAction};
use freefall_client_core::privacy::{AxNode, TargetBinding};
use freefall_client_core::protocol::AxElement;

type AxRef = *const c_void;

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn AXUIElementCreateApplication(pid: i32) -> AxRef;
    fn AXUIElementCopyAttributeValue(e: AxRef, attr: CFStringRef, out: *mut CFTypeRef) -> i32;
    fn AXUIElementSetAttributeValue(e: AxRef, attr: CFStringRef, value: CFTypeRef) -> i32;
    fn AXUIElementPerformAction(e: AxRef, action: CFStringRef) -> i32;
    fn AXUIElementSetMessagingTimeout(e: AxRef, seconds: f32) -> i32;
    fn AXUIElementGetPid(e: AxRef, pid: *mut i32) -> i32;
    fn AXValueGetValue(v: CFTypeRef, kind: u32, out: *mut c_void) -> bool;
}

const AX_POINT: u32 = 1;
const AX_SIZE: u32 = 2;
/// Nodes read per table, as the macOS app's walk.
const MAX_NODES: usize = 4000;
const MAX_DEPTH: usize = 60;
const VALUE_LIMIT: usize = 200;

struct El(CFType);

impl El {
    fn ptr(&self) -> AxRef {
        self.0.as_CFTypeRef()
    }
    fn attr(&self, name: &'static str) -> Option<CFType> {
        let mut out: CFTypeRef = std::ptr::null();
        // SAFETY: a live element, a constant name and an out pointer.
        let rc = unsafe {
            AXUIElementCopyAttributeValue(self.ptr(), CFString::from_static_string(name).as_concrete_TypeRef(), &mut out)
        };
        // SAFETY: on success the value is ours (copy rule).
        (rc == 0 && !out.is_null()).then(|| unsafe { CFType::wrap_under_create_rule(out) })
    }
    fn text(&self, name: &'static str) -> Option<String> {
        let s = self.attr(name)?.downcast::<CFString>()?.to_string();
        let s = s.trim();
        (!s.is_empty()).then(|| s.to_string())
    }
    fn flag(&self, name: &'static str) -> Option<bool> {
        self.attr(name)?.downcast::<CFBoolean>().map(bool::from)
    }
    fn set(&self, name: &'static str, value: &CFType) -> bool {
        // SAFETY: live element and value.
        unsafe {
            AXUIElementSetAttributeValue(self.ptr(), CFString::from_static_string(name).as_concrete_TypeRef(), value.as_CFTypeRef()) == 0
        }
    }
    fn perform(&self, action: &'static str) -> bool {
        // SAFETY: live element, constant action name.
        unsafe { AXUIElementPerformAction(self.ptr(), CFString::from_static_string(action).as_concrete_TypeRef()) == 0 }
    }
    fn pid(&self) -> Option<u32> {
        let mut pid = 0;
        // SAFETY: live element and out pointer.
        (unsafe { AXUIElementGetPid(self.ptr(), &mut pid) } == 0).then_some(pid as u32)
    }
    fn list(&self, name: &'static str) -> Vec<El> {
        let Some(arr) = self.attr(name).and_then(|v| v.downcast::<CFArray>()) else { return Vec::new() };
        arr.iter()
            .filter(|p| !p.is_null())
            // SAFETY: AX arrays hold elements; we take our own reference.
            .map(|p| El(unsafe { CFType::wrap_under_get_rule(*p) }))
            .collect()
    }
    /// `[x, y, w, h]` in global points.
    fn frame(&self) -> Option<[f64; 4]> {
        let mut p = CGPoint::new(0.0, 0.0);
        let mut s = CGSize::new(0.0, 0.0);
        let pos = self.attr("AXPosition")?;
        let size = self.attr("AXSize")?;
        // SAFETY: AXPosition and AXSize are AXValues of these kinds.
        let ok = unsafe {
            AXValueGetValue(pos.as_CFTypeRef(), AX_POINT, (&mut p as *mut CGPoint).cast())
                && AXValueGetValue(size.as_CFTypeRef(), AX_SIZE, (&mut s as *mut CGSize).cast())
        };
        ok.then_some([p.x, p.y, s.width, s.height])
    }
}

fn app(pid: u32) -> El {
    // SAFETY: creates a new element (create rule).
    let e = El(unsafe { CFType::wrap_under_create_rule(AXUIElementCreateApplication(pid as i32)) });
    // SAFETY: a live element. A hung app costs at most a second per read.
    unsafe { AXUIElementSetMessagingTimeout(e.ptr(), 1.0) };
    // Chrome and Electron apps build their tree only when asked.
    e.set("AXManualAccessibility", &CFBoolean::true_value().as_CFType());
    e
}

/// Normalized role, and whether the node is a dialog.
pub fn role(ax_role: &str, subrole: &str) -> (&'static str, bool) {
    let r = match ax_role {
        "AXButton" | "AXPopUpButton" | "AXMenuButton" | "AXDisclosureTriangle" => "button",
        "AXTextField" | "AXTextArea" | "AXSearchField" | "AXSecureTextField" => "field",
        "AXComboBox" => "combobox",
        "AXLink" => "link",
        "AXRadioButton" if subrole == "AXTabButton" => "tab",
        "AXRadioButton" => "radio",
        "AXCheckBox" => "checkbox",
        "AXMenuItem" | "AXMenuBarItem" => "menuitem",
        "AXCell" => "cell",
        "AXRow" => "row",
        "AXSlider" | "AXIncrementor" => "slider",
        "AXStaticText" => "text",
        "AXImage" => "image",
        "AXWebArea" => "document",
        "AXWindow" | "AXSheet" => "window",
        _ => "group",
    };
    let dialog = ax_role == "AXSheet" || matches!(subrole, "AXDialog" | "AXSystemDialog");
    (r, dialog)
}

fn clip(s: String, n: usize) -> String {
    if s.chars().count() <= n { s } else { s.chars().take(n).collect() }
}

pub struct MacAx {
    background: bool,
    /// The last table's view (region in points, frame in pixels), to find an element again.
    view: Option<([f64; 4], [u32; 2])>,
}

impl MacAx {
    pub fn new(background: bool) -> MacAx {
        MacAx { background, view: None }
    }

    /// Read the tree; `flat` gets every listed node with its element, preorder.
    fn read(&self, target: TargetBinding, region: [f64; 4], frame: [u32; 2], flat: &mut Vec<(AxNode, El)>) -> Result<Vec<AxNode>, String> {
        if super::start_time(target.pid) != Some(target.start_time) {
            return Err("stale_target: the app quit".into());
        }
        let a = app(target.pid);
        let to_px = |r: [f64; 4]| {
            let sx = frame[0] as f64 / region[2];
            let sy = frame[1] as f64 / region[3];
            [
                ((r[0] - region[0]) * sx).round() as i64,
                ((r[1] - region[1]) * sy).round() as i64,
                (r[2] * sx).round() as i64,
                (r[3] * sy).round() as i64,
            ]
        };
        let mut budget = MAX_NODES;
        fn walk(e: El, depth: usize, budget: &mut usize, target: TargetBinding, to_px: &dyn Fn([f64; 4]) -> [i64; 4], flat: &mut Vec<(AxNode, El)>) -> Option<AxNode> {
            if *budget == 0 || depth > MAX_DEPTH || e.pid() != Some(target.pid) {
                return None;
            }
            *budget -= 1;
            let ax_role = e.text("AXRole")?;
            let subrole = e.text("AXSubrole").unwrap_or_default();
            let (r, dialog) = role(&ax_role, &subrole);
            let secure = subrole == "AXSecureTextField" || ax_role == "AXSecureTextField";
            let rect = e.frame().map(to_px).unwrap_or_default();
            let text_like = matches!(r, "field" | "combobox");
            let mut node = AxNode {
                role: r.to_string(),
                title: e.text("AXTitle"),
                label: e.text("AXDescription").or_else(|| e.text("AXHelp")),
                placeholder: e.text("AXPlaceholderValue"),
                id: e.text("AXIdentifier"),
                value: (text_like && !secure).then(|| e.text("AXValue")).flatten().map(|v| clip(v, VALUE_LIMIT)),
                enabled: e.flag("AXEnabled").unwrap_or(true),
                secure,
                owner: Some(target),
                rect,
                dialog: dialog && !secure,
                children: Vec::new(),
            };
            let kids = if secure { Vec::new() } else { e.list("AXChildren") };
            flat.push((node.clone(), e));
            for k in kids {
                if let Some(c) = walk(k, depth + 1, budget, target, to_px, flat) {
                    node.children.push(c);
                }
            }
            Some(node)
        }
        Ok(a.list("AXWindows")
            .into_iter()
            .filter_map(|w| walk(w, 0, &mut budget, target, &to_px, flat))
            .collect())
    }
}

impl Accessibility for MacAx {
    fn front(&mut self) -> Option<TargetBinding> {
        super::front()
    }

    fn focused(&mut self, target: TargetBinding) -> Option<(String, String)> {
        let e = El(app(target.pid).attr("AXFocusedUIElement")?);
        if e.pid() != Some(target.pid) || super::start_time(target.pid) != Some(target.start_time) {
            return None;
        }
        let ax_role = e.text("AXRole")?;
        let subrole = e.text("AXSubrole").unwrap_or_default();
        if subrole == "AXSecureTextField" || ax_role == "AXSecureTextField" {
            return None;
        }
        let title = e.text("AXTitle").or_else(|| e.text("AXDescription")).unwrap_or_default();
        Some((role(&ax_role, &subrole).0.to_string(), clip(title, 60)))
    }

    fn tree(&mut self, target: TargetBinding, region: [f64; 4], frame: [u32; 2]) -> Result<Vec<AxNode>, String> {
        self.view = Some((region, frame));
        self.read(target, region, frame, &mut Vec::new())
    }

    fn act(&mut self, target: TargetBinding, element: &AxElement, action: &AxAction) -> Result<&'static str, String> {
        let (region, frame) = self.view.ok_or("stale_target: no element table yet")?;
        let mut flat = Vec::new();
        self.read(target, region, frame, &mut flat)?;
        let close = |a: i64, b: i64| (a - b).abs() <= 1;
        let (node, el) = flat
            .into_iter()
            .find(|(n, _)| {
                !n.secure
                    && n.role == element.role
                    && (&n.title, &n.label, &n.id) == (&element.title, &element.label, &element.id)
                    && close(n.rect[0], element.x)
                    && close(n.rect[1], element.y)
                    && close(n.rect[2], element.w)
                    && close(n.rect[3], element.h)
            })
            .ok_or("stale_target: the element moved or is gone")?;
        let field = matches!(node.role.as_str(), "field" | "combobox" | "document");
        let focus = matches!(action, AxAction::Focus) || (matches!(action, AxAction::Press) && field);
        if focus && self.background {
            return Err("background_focus: focusing would steal the foreground in Background mode; use coordinates or Drive mode".into());
        }
        match action {
            _ if focus => el
                .set("AXFocused", &CFBoolean::true_value().as_CFType())
                .then_some("ax-focus")
                .ok_or_else(|| "bad_command: the element cannot take focus".into()),
            AxAction::Press => el
                .perform("AXPress")
                .then_some("ax-press")
                .ok_or_else(|| "bad_command: element has no press action".into()),
            AxAction::Insert(text) => {
                // Unreadable text is never replaced: append to what is there, or refuse.
                let current = el
                    .attr("AXValue")
                    .and_then(|v| v.downcast::<CFString>())
                    .map(|v| v.to_string())
                    .ok_or("bad_command: could not read the current field value")?;
                let value = CFString::new(&format!("{current}{text}"));
                el.set("AXValue", &value.as_CFType())
                    .then_some("ax-value")
                    .ok_or_else(|| "bad_command: element takes no text".into())
            }
            AxAction::Focus => unreachable!("handled above"),
        }
    }
}
