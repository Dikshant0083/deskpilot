//! CGEvent input. Drive mode posts to the HID stream (the real pointer
//! moves); background mode posts to the bound process only. Every event
//! carries EVENT_TAG, so the input monitor never reads it as the user.

use std::time::{Duration, Instant};

use core_graphics::event::{CGEvent, CGEventFlags, CGEventTapLocation, CGEventType, CGMouseButton, EventField, ScrollEventUnit};
use core_graphics::event_source::{CGEventSource, CGEventSourceStateID};
use core_graphics::geometry::CGPoint;
use freefall_client_core::backend::Input;
use freefall_client_core::lines::Button;
use freefall_client_core::plan::{Held, PlannedEvent};
use freefall_client_core::privacy::TargetBinding;
use freefall_client_core::protocol::Mode;
use freefall_client_core::safety::EVENT_TAG;

use crate::keys;

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGEventSourceFlagsState(state: i32) -> u64;
    fn CGEventSetLocation(event: *mut std::ffi::c_void, at: CGPoint);
}

/// kCGMouseEventWindowUnderMousePointer(ThatCanHandleThisEvent): a click
/// posted to a process skips the window server's hit test and needs them.
const WINDOW_UNDER_POINTER: u32 = 91;
const WINDOW_THAT_CAN_HANDLE: u32 = 92;
/// Longest text in one keyboard event (CGEventKeyboardSetUnicodeString keeps 20).
const UNICODE_CHUNK: usize = 20;

#[derive(Clone, Copy, PartialEq)]
enum To {
    System,
    Pid(u32),
}

pub struct MacInput {
    source: CGEventSource,
    held: Held,
    at: Option<CGPoint>,
    last_click: Option<(Instant, CGPoint, i64)>,
}

fn cg_button(b: &Button) -> (CGEventType, CGEventType, CGEventType, CGMouseButton) {
    match b {
        Button::Left => (CGEventType::LeftMouseDown, CGEventType::LeftMouseUp, CGEventType::LeftMouseDragged, CGMouseButton::Left),
        Button::Right => (CGEventType::RightMouseDown, CGEventType::RightMouseUp, CGEventType::RightMouseDragged, CGMouseButton::Right),
        Button::Middle => (CGEventType::OtherMouseDown, CGEventType::OtherMouseUp, CGEventType::OtherMouseDragged, CGMouseButton::Center),
    }
}

impl MacInput {
    pub fn new() -> Result<MacInput, String> {
        let source = CGEventSource::new(CGEventSourceStateID::Private).map_err(|()| "input: no event source")?;
        Ok(MacInput {
            source,
            held: Held::default(),
            at: None,
            last_click: None,
        })
    }

    fn here(&self) -> CGPoint {
        self.at.or_else(|| self.pointer().map(|(x, y)| CGPoint::new(x, y))).unwrap_or(CGPoint::new(0.0, 0.0))
    }

    /// Modifier flags of the keys the agent holds now.
    fn held_flags(&self) -> u64 {
        self.held.keys().iter().map(|k| keys::flag(k)).fold(0, |a, b| a | b)
    }

    fn send(&self, ev: &CGEvent, to: To, flags: u64) {
        ev.set_integer_value_field(EventField::EVENT_SOURCE_USER_DATA, EVENT_TAG);
        ev.set_flags(CGEventFlags::from_bits_truncate(flags));
        match to {
            To::System => ev.post(CGEventTapLocation::HID),
            To::Pid(pid) => ev.post_to_pid(pid as libc::pid_t),
        }
    }

    fn one(&mut self, e: &PlannedEvent, to: To) -> Result<(), String> {
        let fail = |what: &str| format!("input: could not create a {what} event");
        let flags = self.held_flags();
        match e {
            PlannedEvent::Sleep { ms } => std::thread::sleep(Duration::from_millis(*ms)),
            PlannedEvent::MouseMove { x, y } => {
                let p = CGPoint::new(*x, *y);
                let (kind, button) = match self.held.buttons().first() {
                    Some(b) => {
                        let (_, _, drag, cg) = cg_button(b);
                        (drag, cg)
                    }
                    None => (CGEventType::MouseMoved, CGMouseButton::Left),
                };
                let ev = CGEvent::new_mouse_event(self.source.clone(), kind, p, button).map_err(|()| fail("move"))?;
                self.window_fields(&ev, to, p);
                self.send(&ev, to, flags);
                self.at = Some(p);
            }
            PlannedEvent::MouseDown { button } | PlannedEvent::MouseUp { button } => {
                let down = matches!(e, PlannedEvent::MouseDown { .. });
                let (d, u, _, cg) = cg_button(button);
                let p = self.here();
                // A second click at the same place soon after is a double click.
                let count = match (down, self.last_click) {
                    (true, Some((t, q, n))) if t.elapsed() < Duration::from_millis(500) && (q.x - p.x).abs() < 4.0 && (q.y - p.y).abs() < 4.0 => n + 1,
                    (true, _) => 1,
                    (false, last) => last.map_or(1, |(_, _, n)| n),
                };
                if down {
                    self.last_click = Some((Instant::now(), p, count));
                }
                let ev = CGEvent::new_mouse_event(self.source.clone(), if down { d } else { u }, p, cg).map_err(|()| fail("button"))?;
                ev.set_integer_value_field(EventField::MOUSE_EVENT_CLICK_STATE, count);
                self.window_fields(&ev, to, p);
                self.send(&ev, to, flags);
            }
            PlannedEvent::Scroll { dx, dy } => {
                let ev = CGEvent::new_scroll_event(self.source.clone(), ScrollEventUnit::LINE, 2, *dy as i32, *dx as i32, 0)
                    .map_err(|()| fail("scroll"))?;
                // SAFETY: a live event and a plain point.
                unsafe { CGEventSetLocation(foreign_types::ForeignType::as_ptr(&ev).cast(), self.here()) };
                self.send(&ev, to, flags);
            }
            PlannedEvent::KeyDown { key } | PlannedEvent::KeyUp { key } => {
                let down = matches!(e, PlannedEvent::KeyDown { .. });
                let code = keys::code(key).ok_or_else(|| format!("bad_command: unknown key {key:?}"))?;
                let ev = CGEvent::new_keyboard_event(self.source.clone(), code, down).map_err(|()| fail("key"))?;
                // A modifier's own event carries its flag while it is down.
                let own = if down { keys::flag(key) } else { 0 };
                self.send(&ev, to, (flags & !keys::flag(key)) | own);
            }
            PlannedEvent::Unicode { text } => {
                let units: Vec<u16> = text.encode_utf16().collect();
                for chunk in units.chunks(UNICODE_CHUNK) {
                    for down in [true, false] {
                        let ev = CGEvent::new_keyboard_event(self.source.clone(), 0, down).map_err(|()| fail("text"))?;
                        ev.set_string_from_utf16_unchecked(chunk);
                        self.send(&ev, to, flags);
                    }
                }
            }
        }
        self.held.apply(e);
        Ok(())
    }

    /// Background clicks name the bound app's window under the point.
    fn window_fields(&self, ev: &CGEvent, to: To, p: CGPoint) {
        let To::Pid(pid) = to else { return };
        let list = super::window_list();
        let inside = |w: &&super::Win| p.x >= w.rect[0] && p.y >= w.rect[1] && p.x < w.rect[0] + w.rect[2] && p.y < w.rect[1] + w.rect[3];
        if let Some(w) = list.iter().filter(|w| w.pid == pid).find(inside).or(list.iter().find(|w| w.pid == pid)) {
            ev.set_integer_value_field(WINDOW_UNDER_POINTER, w.id as i64);
            ev.set_integer_value_field(WINDOW_THAT_CAN_HANDLE, w.id as i64);
        }
    }

    fn run(&mut self, events: &[PlannedEvent], to: To) -> Result<(), String> {
        for e in events {
            if let Err(err) = self.one(e, to) {
                let _ = self.release_all();
                return Err(err);
            }
        }
        Ok(())
    }

    /// Private drive: every point lands on the bound app and keys go to it.
    fn require_on_target(&self, events: &[PlannedEvent], target: TargetBinding) -> Result<(), String> {
        let mut at = self.pointer();
        for e in events {
            match e {
                PlannedEvent::MouseMove { x, y } => at = Some((*x, *y)),
                PlannedEvent::MouseDown { .. } | PlannedEvent::MouseUp { .. } | PlannedEvent::Scroll { .. } => {
                    let (x, y) = at.ok_or("off_target_window: pointer position unknown")?;
                    if super::owner_at(x, y) != Some(target.pid) {
                        return Err("off_target_window".into());
                    }
                }
                PlannedEvent::KeyDown { .. } | PlannedEvent::Unicode { .. } if super::front() != Some(target) => {
                    return Err("off_target_window: the target app is not in front".into());
                }
                _ => {}
            }
        }
        Ok(())
    }
}

impl Input for MacInput {
    fn pointer(&self) -> Option<(f64, f64)> {
        let p = CGEvent::new(self.source.clone()).ok()?.location();
        Some((p.x, p.y))
    }

    fn name(&self) -> &'static str {
        "cgevent"
    }

    fn post(&mut self, events: &[PlannedEvent], mode: Mode, target: Option<TargetBinding>) -> Result<&'static str, String> {
        match mode {
            Mode::Background => {
                let t = target.ok_or("no_target_app")?;
                self.run(events, To::Pid(t.pid))?;
                Ok("pid-events")
            }
            Mode::Drive => {
                // The user holding a modifier would turn plain input into a shortcut.
                // SAFETY: a plain read of the keyboard state.
                let user = unsafe { CGEventSourceFlagsState(CGEventSourceStateID::HIDSystemState as i32) } & keys::MODIFIER_MASK;
                if user & !self.held_flags() != 0 {
                    return Err("bad_command: a modifier key is held down; let go of it and try again".into());
                }
                if let Some(t) = target {
                    self.require_on_target(events, t)?;
                }
                self.run(events, To::System)?;
                Ok("hid-events")
            }
            Mode::DryRun | Mode::Guide => Err("bad_command: nothing is posted in this mode".into()),
        }
    }

    fn held(&self) -> Vec<String> {
        self.held.names()
    }

    fn release_all(&mut self) -> Result<Vec<String>, String> {
        let names = self.held.names();
        for e in self.held.release_events() {
            let _ = self.one(&e, To::System);
        }
        self.held.clear();
        Ok(names)
    }

    fn let_go(&mut self) -> Result<Vec<String>, String> {
        let names = self.held.names();
        for e in self.held.let_go_events() {
            let _ = self.one(&e, To::System);
        }
        self.held.clear();
        Ok(names)
    }
}
