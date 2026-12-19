//! macOS backends for the Freefall client: ScreenCaptureKit capture,
//! Accessibility (AXUIElement) element tables, CGEvent input and a
//! listen-only CGEventTap for Esc twice and user takeover. The decisions
//! (what may be captured, read or typed) live in freefall-client-core; this
//! crate only talks to the OS. Empty on other systems.

#[cfg(target_os = "macos")]
mod mac;
#[cfg(target_os = "macos")]
pub use mac::*;

/// macOS key codes (ANSI layout). OS-neutral so it is tested everywhere.
pub mod keys;
