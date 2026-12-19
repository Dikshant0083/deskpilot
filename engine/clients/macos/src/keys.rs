//! Key names -> macOS virtual key codes and modifier flags, as the Freefall
//! macOS app (FreefallCore/Keys.swift) and the brain name them.

const CODES: &[(&str, u16)] = &[
    ("a", 0), ("s", 1), ("d", 2), ("f", 3), ("h", 4), ("g", 5), ("z", 6), ("x", 7), ("c", 8), ("v", 9),
    ("b", 11), ("q", 12), ("w", 13), ("e", 14), ("r", 15), ("y", 16), ("t", 17), ("o", 31), ("u", 32),
    ("i", 34), ("p", 35), ("l", 37), ("j", 38), ("k", 40), ("n", 45), ("m", 46),
    ("1", 18), ("2", 19), ("3", 20), ("4", 21), ("6", 22), ("5", 23), ("9", 25), ("7", 26), ("8", 28), ("0", 29),
    ("=", 24), ("+", 24), ("-", 27), ("]", 30), ("[", 33), ("'", 39), (";", 41), ("\\", 42), (",", 43), ("/", 44),
    (".", 47), ("`", 50),
    ("return", 36), ("tab", 48), ("space", 49), ("delete", 51), ("escape", 53),
    ("forwarddelete", 117), ("home", 115), ("end", 119), ("pageup", 116), ("pagedown", 121),
    ("left", 123), ("right", 124), ("down", 125), ("up", 126), ("help", 114), ("capslock", 57),
    ("f1", 122), ("f2", 120), ("f3", 99), ("f4", 118), ("f5", 96), ("f6", 97), ("f7", 98), ("f8", 100),
    ("f9", 101), ("f10", 109), ("f11", 103), ("f12", 111),
    ("volumeup", 72), ("volumedown", 73), ("mute", 74),
    ("cmd", 55), ("shift", 56), ("option", 58), ("control", 59), ("fn", 63),
    ("rightcmd", 54), ("rightshift", 60), ("rightoption", 61), ("rightcontrol", 62),
];

const ALIASES: &[(&str, &str)] = &[
    ("command", "cmd"), ("meta", "cmd"), ("super", "cmd"), ("win", "cmd"),
    ("alt", "option"), ("opt", "option"), ("ctrl", "control"), ("ctl", "control"),
    ("enter", "return"), ("ret", "return"), ("esc", "escape"),
    ("backspace", "delete"), ("bksp", "delete"), ("del", "forwarddelete"),
    ("pgup", "pageup"), ("pgdn", "pagedown"), ("page_up", "pageup"), ("page_down", "pagedown"),
    ("arrowleft", "left"), ("arrowright", "right"), ("arrowup", "up"), ("arrowdown", "down"),
    ("spacebar", "space"),
];

pub const ESCAPE: u16 = 53;

/// CGEventFlags bits: shift, control, option, command.
pub const MODIFIER_MASK: u64 = 0x0002_0000 | 0x0004_0000 | 0x0008_0000 | 0x0010_0000;

fn normalize(name: &str) -> String {
    let k = name.trim().to_lowercase();
    ALIASES.iter().find(|(a, _)| *a == k).map_or(k, |(_, n)| n.to_string())
}

/// The key code of a key name; None when unknown.
/// shortcut: ANSI positions, so on AZERTY "a" types "q"; read the layout (UCKeyTranslate) to upgrade.
pub fn code(name: &str) -> Option<u16> {
    let k = normalize(name);
    CODES.iter().find(|(n, _)| *n == k).map(|(_, c)| *c)
}

/// The CGEventFlags bit a modifier key sets; 0 for other keys.
pub fn flag(name: &str) -> u64 {
    match normalize(name).trim_start_matches("right") {
        "shift" => 0x0002_0000,
        "control" => 0x0004_0000,
        "option" => 0x0008_0000,
        "cmd" => 0x0010_0000,
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_aliases() {
        assert_eq!(code("Return"), Some(36));
        assert_eq!(code("enter"), code("return"));
        assert_eq!(code("ctrl"), Some(59));
        assert_eq!(code("backspace"), Some(51));
        assert_eq!(code("nope"), None);
        assert_eq!(flag("ctrl") | flag("cmd") | flag("rightshift"), 0x0004_0000 | 0x0010_0000 | 0x0002_0000);
        assert_eq!(flag("a"), 0);
    }
}
