//! A listen-only CGEventTap on its own run loop thread: tells the session
//! when the user touches the mouse or keyboard and when Esc is pressed. It
//! never changes or blocks an event. Needs Accessibility (or Input Monitoring).

use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use core_foundation::base::TCFType;
use core_foundation::runloop::{CFRunLoop, kCFRunLoopCommonModes};
use core_graphics::event::{CGEventTap, CGEventTapLocation, CGEventTapOptions, CGEventTapPlacement, CGEventType, EventField};
use freefall_client_core::safety::{UserEvent, UserEventKind};

use crate::keys;

static CLOCK: OnceLock<Instant> = OnceLock::new();
/// The tap's mach port, to turn it back on when the system turns it off.
static TAP: AtomicUsize = AtomicUsize::new(0);

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGEventTapEnable(tap: *const std::ffi::c_void, enable: bool);
}

fn now() -> f64 {
    CLOCK.get_or_init(Instant::now).elapsed().as_secs_f64()
}

pub struct Monitor {
    rx: Receiver<UserEvent>,
    /// The tap thread's run loop, to stop it.
    run_loop: usize,
}

// SAFETY: the run loop pointer is only used to call CFRunLoopStop, which is thread-safe.
unsafe impl Send for Monitor {}

impl Monitor {
    pub fn start() -> Result<Monitor, String> {
        now();
        let (tx, rx) = channel();
        let (ready_tx, ready_rx) = channel::<Result<usize, String>>();
        std::thread::Builder::new()
            .name("freefall-input-monitor".into())
            .spawn(move || {
                let kinds = vec![
                    CGEventType::KeyDown,
                    CGEventType::KeyUp,
                    CGEventType::LeftMouseDown,
                    CGEventType::RightMouseDown,
                    CGEventType::OtherMouseDown,
                    CGEventType::LeftMouseUp,
                    CGEventType::RightMouseUp,
                    CGEventType::MouseMoved,
                    CGEventType::LeftMouseDragged,
                    CGEventType::RightMouseDragged,
                    CGEventType::ScrollWheel,
                ];
                let tap = CGEventTap::new(
                    CGEventTapLocation::Session,
                    CGEventTapPlacement::HeadInsertEventTap,
                    CGEventTapOptions::ListenOnly,
                    kinds,
                    move |_, kind, event| {
                        let kind = match kind {
                            CGEventType::KeyDown => UserEventKind::KeyDown {
                                escape: event.get_integer_value_field(EventField::KEYBOARD_EVENT_KEYCODE) == keys::ESCAPE as i64,
                            },
                            CGEventType::KeyUp => UserEventKind::KeyUp,
                            CGEventType::LeftMouseDown | CGEventType::RightMouseDown | CGEventType::OtherMouseDown => {
                                UserEventKind::MouseDown
                            }
                            CGEventType::LeftMouseUp | CGEventType::RightMouseUp => UserEventKind::MouseUp,
                            CGEventType::ScrollWheel => UserEventKind::Scroll,
                            CGEventType::MouseMoved | CGEventType::LeftMouseDragged | CGEventType::RightMouseDragged => {
                                UserEventKind::MouseMove
                            }
                            CGEventType::TapDisabledByTimeout | CGEventType::TapDisabledByUserInput => {
                                // The system turned the tap off (a slow callback): Esc twice
                                // must keep working, so turn it back on.
                                let port = TAP.load(Ordering::SeqCst);
                                if port != 0 {
                                    // SAFETY: the port lives as long as the tap, which outlives its callback.
                                    unsafe { CGEventTapEnable(port as *const _, true) };
                                }
                                return None;
                            }
                            _ => return None,
                        };
                        let _ = tx.send(UserEvent {
                            kind,
                            tag: event.get_integer_value_field(EventField::EVENT_SOURCE_USER_DATA),
                            t: now(),
                        });
                        None
                    },
                );
                let tap = match tap {
                    Ok(t) => t,
                    Err(()) => {
                        let _ = ready_tx.send(Err(
                            "monitor: cannot watch the keyboard and mouse (allow Deskpilot in Accessibility)".into(),
                        ));
                        return;
                    }
                };
                let Ok(source) = tap.mach_port.create_runloop_source(0) else {
                    let _ = ready_tx.send(Err("monitor: no run loop source".into()));
                    return;
                };
                let run_loop = CFRunLoop::get_current();
                // SAFETY: kCFRunLoopCommonModes is a constant CFString.
                run_loop.add_source(&source, unsafe { kCFRunLoopCommonModes });
                TAP.store(tap.mach_port.as_concrete_TypeRef() as usize, Ordering::SeqCst);
                tap.enable();
                let _ = ready_tx.send(Ok(run_loop.as_concrete_TypeRef() as usize));
                CFRunLoop::run_current();
            })
            .map_err(|e| format!("monitor: {e}"))?;
        let run_loop = ready_rx
            .recv_timeout(Duration::from_secs(5))
            .map_err(|_| "monitor: tap thread did not start")??;
        Ok(Monitor { rx, run_loop })
    }

    /// Everything the user did since the last call.
    pub fn drain(&self) -> Vec<UserEvent> {
        self.rx.try_iter().collect()
    }
}

impl Drop for Monitor {
    fn drop(&mut self) {
        // SAFETY: the tap thread's run loop lives until its thread ends; stopping it ends the thread.
        unsafe {
            let rl = CFRunLoop::wrap_under_get_rule(self.run_loop as core_foundation::runloop::CFRunLoopRef);
            rl.stop();
        }
    }
}
