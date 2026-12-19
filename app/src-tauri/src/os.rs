//! The one place that knows which OS this is.

use freefall_client_core::backend::Backends;
use freefall_client_core::privacy::TargetBinding;
use freefall_client_core::session::UserMonitor;

#[derive(Debug, Clone, serde::Serialize, PartialEq)]
pub struct AppInfo {
    /// What `find_target` takes: the executable (Windows) or app name (macOS).
    pub name: String,
    pub title: String,
}

#[cfg(windows)]
mod imp {
    use std::time::{Duration, Instant};

    use super::*;
    use freefall_windows::win::{self, monitor::Monitor, probe};

    pub const PLATFORM: &str = "windows";
    pub const CLIENT_NAME: &str = "freefall-windows/0.3";

    pub use win::{backends, find_target, init};

    pub fn monitor() -> Result<UserMonitor, String> {
        let m = Monitor::start()?;
        Ok(Box::new(move || m.drain()))
    }

    /// Apps with a visible window, topmost first, one entry per app.
    pub fn apps() -> Vec<AppInfo> {
        let mut out: Vec<AppInfo> = Vec::new();
        for (hwnd, w) in probe::windows() {
            if !w.on_screen || w.owner.pid == std::process::id() {
                continue;
            }
            let title = probe::title(hwnd);
            let Some(path) = probe::image_path(w.owner.pid) else { continue };
            let file = path.rsplit('\\').next().unwrap_or_default();
            let name = file.strip_suffix(".exe").unwrap_or(file).to_string();
            if !title.is_empty() && !out.iter().any(|a| a.name == name) {
                out.push(AppInfo { name, title });
            }
        }
        out
    }

    /// Nothing to grant on Windows.
    pub fn missing_permissions() -> Vec<String> {
        Vec::new()
    }

    /// Open or bring forward an app by its Start menu name. Get-StartApps
    /// lists desktop and Store apps alike; the name is only ever compared,
    /// never put in a command.
    pub fn open_app(name: &str) -> Result<(), String> {
        let known = super::best_match(&APPS.lock().unwrap_or_else(|e| e.into_inner()), name).cloned();
        let app = match known {
            Some(app) => app,
            None => {
                list_apps()?; // installed since the last look
                let apps = APPS.lock().unwrap_or_else(|e| e.into_inner());
                super::best_match(&apps, name).cloned().ok_or_else(|| format!("no app named {name:?} is installed"))?
            }
        };
        let before = probe::front();
        std::process::Command::new("explorer.exe")
            .arg(format!("shell:AppsFolder\\{}", app.id))
            .spawn()
            .map_err(|e| format!("cannot open {}: {e}", app.name))?;
        wait_in_front(&app.name, before)
    }

    static APPS: std::sync::Mutex<Vec<super::StartApp>> = std::sync::Mutex::new(Vec::new());

    /// Windows takes seconds to list its apps, so it is asked ahead of the first `open`.
    pub fn list_apps() -> Result<(), String> {
        use std::os::windows::process::CommandExt;
        const NO_WINDOW: u32 = 0x0800_0000;
        let out = std::process::Command::new("powershell")
            .args([
                "-NoProfile",
                "-Command",
                "[Console]::OutputEncoding=[Text.Encoding]::UTF8; Get-StartApps | ConvertTo-Json -Compress",
            ])
            .creation_flags(NO_WINDOW)
            .output()
            .map_err(|e| format!("cannot list apps: {e}"))?;
        let apps: Vec<super::StartApp> =
            serde_json::from_slice(&out.stdout).map_err(|e| format!("cannot list apps: {e}"))?;
        *APPS.lock().unwrap_or_else(|e| e.into_inner()) = apps;
        Ok(())
    }

    /// Open a window of one Chrome profile. `who` is only compared with the
    /// profiles Chrome lists; the command gets that profile's own folder name.
    pub fn open_chrome_profile(who: &str) -> Result<(), String> {
        let state = std::env::var("LOCALAPPDATA")
            .ok()
            .and_then(|d| std::fs::read(format!("{d}\\Google\\Chrome\\User Data\\Local State")).ok())
            .ok_or("Chrome has no profiles on this computer")?;
        let state: serde_json::Value =
            serde_json::from_slice(&state).map_err(|e| format!("cannot read Chrome's profiles: {e}"))?;
        let dir = super::chrome_profile(&state, who)?;
        let before = probe::front();
        chrome(&format!("--profile-directory={dir}"))?;
        // Always a new window; another profile's, already in front, does not count.
        wait_in_front("The Chrome profile", before)
    }

    fn chrome(arg: &str) -> Result<(), String> {
        let exe = ["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"]
            .iter()
            .filter_map(|v| std::env::var(v).ok())
            .map(|d| std::path::Path::new(&d).join("Google\\Chrome\\Application\\chrome.exe"))
            .find(|p| p.is_file())
            .ok_or("Chrome is not installed")?;
        std::process::Command::new(exe)
            .arg(arg)
            .spawn()
            .map(drop)
            .map_err(|e| format!("cannot open Chrome: {e}"))
    }

    /// A web link in Chrome, whatever the default browser is. The link starts
    /// with http, so Chrome cannot take it for a switch.
    pub fn open_in_chrome(link: &str) -> Result<(), String> {
        let before = probe::front();
        chrome(link)?;
        wait_in_front("Google Chrome", before)
    }

    fn program_of(hwnd: isize) -> String {
        probe::image_path(probe::owner_of(probe::hwnd(hwnd)).0).unwrap_or_default().to_lowercase()
    }

    /// The program in front, to find again what was just opened.
    pub fn front() -> String {
        program_of(probe::front())
    }

    /// Bring the topmost window of `program` (the end of its path) forward. False: it has none.
    pub fn switch_to(program: &str) -> bool {
        if !program.is_empty() && front().ends_with(program) {
            return true;
        }
        let window = probe::windows()
            .into_iter()
            .map(|(h, _)| h)
            .find(|h| !program.is_empty() && !probe::title(*h).is_empty() && program_of(*h).ends_with(program));
        let Some(window) = window else { return false };
        probe::switch_to(window);
        for _ in 0..20 {
            if probe::front() == window {
                return true;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        false
    }

    /// The brain types right after `open`: until the app is in front and takes
    /// keys, its text would go to another window or nowhere.
    fn wait_in_front(name: &str, before: isize) -> Result<(), String> {
        const GIVE_UP: Duration = Duration::from_secs(8);
        // shortcut: a fixed time (Calculator loses keys typed at once, not after 300 ms),
        // ask the app over UI Automation if a slower one still loses its first keys.
        const SETTLED: Duration = Duration::from_millis(700);
        let start = Instant::now();
        let (mut last, mut since) = (0, start);
        while start.elapsed() < GIVE_UP {
            let h = probe::front();
            if h != last {
                (last, since) = (h, Instant::now());
            }
            if since.elapsed() >= SETTLED && h != 0 {
                let pid = probe::owner_of(probe::hwnd(h)).0;
                let exe = probe::image_path(pid).unwrap_or_default();
                if pid != std::process::id() && (h != before || super::is_window_of(name, &probe::title(h), &exe)) {
                    return Ok(());
                }
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        Err(format!("{name} did not come to the front"))
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use super::*;

    pub const PLATFORM: &str = "macos";
    pub const CLIENT_NAME: &str = "freefall-macos/0.3";

    pub use freefall_macos::{backends, find_target, init, missing_permissions, monitor};

    pub fn apps() -> Vec<AppInfo> {
        freefall_macos::apps()
            .into_iter()
            .map(|(name, title)| AppInfo { name, title })
            .collect()
    }

    /// `open -a` finds apps itself.
    pub fn list_apps() -> Result<(), String> {
        Ok(())
    }

    pub fn open_app(name: &str) -> Result<(), String> {
        let status = std::process::Command::new("/usr/bin/open")
            .args(["-a", name])
            .status()
            .map_err(|e| format!("cannot open {name}: {e}"))?;
        status.success().then_some(()).ok_or_else(|| format!("no app named {name:?} is installed"))
    }

    pub fn open_chrome_profile(_who: &str) -> Result<(), String> {
        Err("opening a Chrome profile by name works on Windows only".into())
    }

    pub fn open_in_chrome(link: &str) -> Result<(), String> {
        let status = std::process::Command::new("/usr/bin/open")
            .args(["-a", "Google Chrome", link])
            .status()
            .map_err(|e| format!("cannot open Chrome: {e}"))?;
        status.success().then_some(()).ok_or_else(|| "Chrome is not installed".into())
    }

    // shortcut: the program in front is not read on a Mac, so a link without "Chrome" goes to
    // the default browser and every repeat runs (`open -a` only switches to a running app).
    pub fn front() -> String {
        String::new()
    }

    pub fn switch_to(_program: &str) -> bool {
        false
    }
}

pub use imp::*;

// The signatures every OS module has.
const _: fn(Option<TargetBinding>, bool) -> Result<Backends, String> = backends;
const _: fn(&str) -> Result<TargetBinding, String> = find_target;

#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Clone, serde::Deserialize)]
struct StartApp {
    #[serde(rename = "Name")]
    name: String,
    #[serde(rename = "AppID")]
    id: String,
}

/// The app called `name`: the same name first, then the shortest one that
/// starts with it or holds it as whole words ("Chrome" is "Google Chrome").
#[cfg_attr(not(windows), allow(dead_code))]
fn best_match<'a>(apps: &'a [StartApp], name: &str) -> Option<&'a StartApp> {
    let want = name.trim().to_lowercase();
    let want = want.strip_suffix(".exe").unwrap_or(&want);
    if want.is_empty() {
        return None;
    }
    let rank = |a: &StartApp| {
        let n = a.name.to_lowercase();
        if n == want {
            Some(0)
        } else if n.starts_with(&format!("{want} ")) {
            Some(1)
        } else if format!(" {n} ").contains(&format!(" {want} ")) {
            Some(2)
        } else {
            None
        }
    };
    apps.iter()
        .filter_map(|a| rank(a).map(|r| ((r, a.name.len()), a)))
        .min_by_key(|(r, _)| *r)
        .map(|(_, a)| a)
}

/// The folder of the Chrome profile called `who`: its name, its Google account's
/// name or email. Spoken names are not exact, so a shared first name is enough
/// when only one profile has it; two never become a guess.
#[cfg_attr(not(windows), allow(dead_code))]
fn chrome_profile(state: &serde_json::Value, who: &str) -> Result<String, String> {
    let words = |s: &str| -> Vec<String> {
        s.to_lowercase().split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).map(str::to_string).collect()
    };
    let want = words(who);
    let profiles: Vec<(&String, Vec<String>)> = state["profile"]["info_cache"]
        .as_object()
        .map(|o| {
            o.iter()
                .map(|(dir, p)| {
                    let fields = ["name", "gaia_name", "user_name"];
                    (dir, fields.iter().filter_map(|f| p[f].as_str()).map(|s| words(s).concat()).collect())
                })
                .collect()
        })
        .unwrap_or_default();
    let all = want.concat();
    // The part after @ ("gmail") is shared by strangers: it never finds a profile on its own.
    let name = words(who.split('@').next().unwrap_or_default());
    let exact = |f: &String| *f == all;
    let holds = |f: &String| f.contains(&all);
    let any_word = |f: &String| name.iter().any(|w| w.len() >= 4 && f.contains(w.as_str()));
    let tests: [&dyn Fn(&String) -> bool; 3] = [&exact, &holds, &any_word];
    for test in tests.iter().filter(|_| !all.is_empty()) {
        let hits: Vec<&String> = profiles.iter().filter(|(_, f)| f.iter().any(test)).map(|(dir, _)| *dir).collect();
        match hits[..] {
            [] => {}
            [dir] => return Ok(dir.clone()),
            _ => return Err(format!("{} Chrome profiles match {who:?}: ask the user for the full email", hits.len())),
        }
    }
    Err(format!("no Chrome profile matches {who:?}: ask the user for its name or email"))
}

/// The window already in front is the app's: "Untitled - Notepad", or
/// Spotify.exe showing a song title. A web page about the app is not.
#[cfg_attr(not(windows), allow(dead_code))]
fn is_window_of(name: &str, title: &str, exe: &str) -> bool {
    let name = name.to_lowercase();
    let title = title.replace('\u{200b}', "").to_lowercase(); // Edge's title has one
    let exe = exe.rsplit('\\').next().unwrap_or_default().to_lowercase();
    title == name || title.ends_with(&format!("- {name}")) || exe.strip_suffix(".exe") == Some(&name)
}

/// A live model drops its own request at any sound while the app is still starting,
/// never hears that it opened, and asks again: each repeat would be one more window or tab.
const AGAIN: std::time::Duration = std::time::Duration::from_secs(20);
const CHROME: &str = "\\chrome.exe";

struct Opened {
    target: String,
    result: Result<(), String>,
    program: String,
    at: std::time::Instant,
}

/// `open "..."` from the brain. The same thing again shows the window that is already there.
pub fn open(target: &str) -> Result<(), String> {
    static LAST: std::sync::Mutex<Option<Opened>> = std::sync::Mutex::new(None);
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    once(&mut last, target, open_target, front, switch_to)
}

fn once(
    last: &mut Option<Opened>,
    target: &str,
    open: impl Fn(&str) -> Result<(), String>,
    front: impl Fn() -> String,
    switch_to: impl Fn(&str) -> bool,
) -> Result<(), String> {
    let key = target.trim().trim_end_matches('/').to_lowercase();
    if let Some(l) = last
        && l.target == key
        && l.at.elapsed() < AGAIN
        && (l.result.is_err() || switch_to(&l.program))
    {
        return l.result.clone();
    }
    let result = open(target);
    *last = Some(Opened { target: key, result: result.clone(), program: front(), at: std::time::Instant::now() });
    result
}

/// The web link in "Chrome https://example.com" ("Google Chrome ..." too).
fn chrome_link(target: &str) -> Option<&str> {
    let lower = target.to_ascii_lowercase();
    let name = ["google chrome ", "chrome "].into_iter().find(|n| lower.starts_with(n))?;
    let link = target[name.len()..].trim();
    let web = ["https://", "http://"].iter().any(|s| link.to_ascii_lowercase().starts_with(s));
    (web && !link.contains(char::is_whitespace)).then_some(link)
}

/// A web link, a mail draft, "Chrome LINK", "Chrome profile NAME", or an app by name.
/// Any other scheme (file:, ms-settings:, javascript:) is refused.
fn open_target(target: &str) -> Result<(), String> {
    let target = target.trim();
    let lower = target.to_ascii_lowercase();
    if let Some(link) = chrome_link(target) {
        return open_in_chrome(link);
    }
    if ["https://", "http://", "mailto:"].iter().any(|s| lower.starts_with(s)) {
        if lower.starts_with("http") && !target.contains(char::is_whitespace) && front().ends_with(CHROME) {
            return open_in_chrome(target); // the user is in Chrome: not another browser
        }
        return open::that_detached(target).map_err(|e| format!("cannot open the link: {e}"));
    }
    if target.contains([':', '\\', '/']) {
        return Err("bad_command: open takes an app name, a web link or a mailto draft".into());
    }
    let name = lower.strip_prefix("google ").unwrap_or(&lower);
    match name.strip_prefix("chrome profile ") {
        Some(who) => open_chrome_profile(who),
        None if name == "chrome" && switch_to(CHROME) => Ok(()),
        None => open_app(target),
    }
}

#[cfg(test)]
mod tests {
    #[cfg(windows)]
    use std::time::{Duration, Instant};

    use super::*;

    #[test]
    fn app_names_match_the_way_people_say_them() {
        let apps: Vec<StartApp> = [
            "Notepad++", "Notepad", "Google Chrome", "Visual Studio Code", "Visual Studio Installer", "Word",
        ]
        .map(|n| StartApp { name: n.into(), id: n.into() })
        .into();
        let find = |n| best_match(&apps, n).map(|a| a.name.as_str());
        assert_eq!(find("notepad"), Some("Notepad"));
        assert_eq!(find("Notepad.exe"), Some("Notepad"));
        assert_eq!(find("chrome"), Some("Google Chrome"));
        assert_eq!(find("visual studio code"), Some("Visual Studio Code"));
        assert_eq!(find("wordpad"), None, "never a near miss");
        assert_eq!(find("  "), None);
    }

    #[test]
    fn a_chrome_profile_is_found_by_name_or_email_and_never_guessed() {
        let state = serde_json::json!({ "profile": { "info_cache": {
            "Default": { "name": "Home", "gaia_name": "Asha Verma", "user_name": "asha12@example.com" },
            "Profile 1": { "name": "College", "gaia_name": "Asha Verma", "user_name": "asha12@college.example" },
            "Profile 2": { "name": "Ravi", "gaia_name": "Ravi Kumar", "user_name": "ravi@example.com" },
            "Profile 3": { "name": "Guest" },
        } } });
        let find = |w| chrome_profile(&state, w);
        assert_eq!(find("asha12@example.com").unwrap(), "Default");
        assert_eq!(find("Asha 12 @ college.example").unwrap(), "Profile 1", "as speech writes it");
        assert_eq!(find("college").unwrap(), "Profile 1");
        assert_eq!(find("Ravi Kumaar").unwrap(), "Profile 2", "one word heard wrong");
        for two in ["Asha Verma", "Asha Varma", "asha12"] {
            assert!(find(two).unwrap_err().starts_with("2 Chrome profiles"), "{two}");
        }
        assert_eq!(find("ravi@exampel.com").unwrap(), "Profile 2", "the domain heard wrong");
        for none in ["", "@", "Priya", "priya@example.com", "priya@college.example"] {
            assert!(find(none).unwrap_err().starts_with("no Chrome profile"), "{none}");
        }
        assert!(chrome_profile(&serde_json::json!({}), "Ravi").is_err());
    }

    #[test]
    fn the_app_already_in_front_is_recognized() {
        assert!(is_window_of("Calculator", "Calculator", ""));
        assert!(is_window_of("Notepad", "*list.txt - Notepad", ""));
        assert!(is_window_of("Microsoft Edge", "News - Microsoft\u{200b} Edge", ""));
        assert!(is_window_of("Spotify", "Some song", "C:\\Apps\\Spotify.exe"));
        assert!(!is_window_of("Calculator", "Calculator - Google Search - Google Chrome", "C:\\chrome.exe"));
        assert!(!is_window_of("Calculator", "", ""));
    }

    /// Manual, on a real desktop: opens Calculator and types 5+4= at once, as a task does.
    #[cfg(windows)]
    #[test]
    #[ignore]
    fn open_then_type_reaches_the_app() {
        use freefall_client_core::{plan::PlannedEvent, protocol::Mode};
        init().unwrap();
        open("Calculator").unwrap();
        let front = freefall_windows::win::probe::front();
        assert_eq!(freefall_windows::win::probe::title(front), "Calculator");
        let mut b = backends(None, false).unwrap();
        b.input.post(&[PlannedEvent::Unicode { text: "5+4=".into() }], Mode::Drive, None).unwrap();
    }

    /// Manual, on a real desktop: opens Paint and draws there as a session does.
    /// SKETCH_CMDS: a JSON list of line batches. SKETCH_OUT: where its screenshots go.
    #[cfg(windows)]
    #[test]
    #[ignore]
    fn strokes_reach_a_drawing_app() {
        use freefall_client_core::media::{self, MediaKind};
        use freefall_client_core::protocol::Mode;
        use freefall_client_core::session::{Client, ClientConfig};
        use freefall_client_core::transport::{Incoming, Transport, mem_pair};
        use serde_json::{Value, json};
        let t = Duration::from_secs(5);
        let (mine, mut brain) = mem_pair();
        let say = |kind: &str, data: Value| json!({"type": kind, "id": "e", "session": "s", "ts": 1.0, "data": data}).to_string();
        use freefall_windows::win::probe;
        init().unwrap();
        // Only a Paint window this test opened is drawn on, never one that was there.
        let paint_in_front = || probe::title(probe::front()).ends_with("Paint");
        let old: Vec<isize> = probe::windows().into_iter().map(|(h, _)| h).collect();
        open_app("Paint").unwrap();
        let until = Instant::now() + Duration::from_secs(8);
        while old.contains(&probe::front()) || !paint_in_front() {
            assert!(Instant::now() < until, "no new Paint window came to the front");
            std::thread::sleep(Duration::from_millis(100));
        }
        let paint = probe::front();
        std::thread::sleep(Duration::from_millis(1500)); // its tools load
        let mut cfg = ClientConfig::new(CLIENT_NAME);
        (cfg.mode, cfg.drive_consent, cfg.platform) = (Mode::Drive, true, Some(PLATFORM.into()));
        let mut c = Client::new(cfg, mine, backends(None, false).unwrap());
        c.set_user_monitor(monitor().unwrap());
        brain.send_text(say("session.created", json!({"session": "s", "brain": "freefall/0.2"}))).unwrap();
        c.start(t).unwrap();
        assert!(c.capture_once().unwrap());
        let batches: Vec<Vec<String>> =
            serde_json::from_str(&std::fs::read_to_string(std::env::var("SKETCH_CMDS").unwrap()).unwrap()).unwrap();
        let start = Instant::now();
        for (b, lines) in batches.iter().enumerate() {
            assert_eq!(probe::front(), paint, "another window is in front");
            let cmds: Vec<Value> = lines
                .iter()
                .enumerate()
                .map(|(i, l)| json!({"cmd_id": format!("c_{b}_{i}"), "line": l, "seq": 1, "frame_seq": 1, "mode": "drive"}))
                .collect();
            brain.send_text(say("computer.commands", json!({ "cmds": cmds }))).unwrap();
            c.pump(t).unwrap();
            assert!(c.results.iter().all(|r| r.ok), "{:?}", c.results.iter().find(|r| !r.ok));
        }
        println!("drew {} lines in {} ms", c.results.len(), start.elapsed().as_millis());
        std::thread::sleep(Duration::from_millis(300)); // Paint shows the last stroke
        for _ in 0..3 {
            c.capture_once().unwrap();
            std::thread::sleep(Duration::from_millis(60));
        }
        let out = std::env::var("SKETCH_OUT").unwrap();
        let mut shot = 0;
        while let Ok(Some(m)) = brain.recv(Duration::from_millis(50)) {
            match m {
                Incoming::Binary(b) => {
                    let (kind, _, _, jpeg) = media::decode(&b).unwrap();
                    assert_eq!(kind, MediaKind::ScreenFrame);
                    std::fs::write(format!("{out}-{shot}.jpg"), jpeg).unwrap();
                    shot += 1;
                }
                Incoming::Text(t) if t.contains("\"ax.elements\"") && t.contains("\"elements\"") => {
                    std::fs::write(format!("{out}.json"), t).unwrap()
                }
                _ => {}
            }
        }
    }

    #[test]
    fn a_link_for_chrome_is_told_from_a_profile_and_other_schemes() {
        assert_eq!(chrome_link("Chrome https://example.com/A?b=c"), Some("https://example.com/A?b=c"));
        assert_eq!(chrome_link("google chrome http://example.com"), Some("http://example.com"));
        for no in ["Chrome", "Chrome profile Asha", "https://example.com", "Chrome file:///c:/x", "Chrome --x", "Chrome https://a --b"] {
            assert_eq!(chrome_link(no), None, "{no}");
        }
        assert!(open("Chrome file:///c:/x").unwrap_err().starts_with("bad_command"));
        assert!(open("Chrome https://a --b").unwrap_err().starts_with("bad_command"));
    }

    #[test]
    fn asking_again_does_not_open_again() {
        let (mut last, opened, there) = (None, std::cell::Cell::new(0), std::cell::Cell::new(true));
        let mut ask = |what: &str| {
            let open = |what: &str| {
                opened.set(opened.get() + 1);
                if what == "Nothing" { Err("no app".to_string()) } else { Ok(()) }
            };
            once(&mut last, what, open, || "c:\\claude.exe".into(), |_| there.get())
        };
        for _ in 0..10 {
            ask("Claude").unwrap();
        }
        ask(" claude ").unwrap();
        assert_eq!(opened.get(), 1);
        there.set(false);
        ask("Claude").unwrap();
        assert_eq!(opened.get(), 2, "the user closed it and wants it back");
        ask("Nothing").unwrap_err();
        ask("Nothing").unwrap_err();
        assert_eq!(opened.get(), 3, "a slow or missing app is not started twice");
        ask("Claude").unwrap();
        assert_eq!(opened.get(), 4);
    }

    /// Manual, on a real desktop: prints which program each link landed in and how many Chrome windows there are.
    #[cfg(windows)]
    #[test]
    #[ignore]
    fn links_and_repeats_stay_in_one_chrome() {
        use freefall_windows::win::probe;
        init().unwrap();
        let windows = || probe::windows().iter().filter(|(h, _)| probe::title(*h).ends_with("- Google Chrome")).count();
        println!("chrome windows before: {}", windows());
        for what in ["Chrome https://example.com", "Chrome https://example.com", "Google Chrome", "chrome", "https://example.org"] {
            let start = Instant::now();
            open(what).unwrap();
            println!("{what}: windows {}, {} ms", windows(), start.elapsed().as_millis());
            assert!(front().ends_with(CHROME), "{what}");
        }
    }

    #[test]
    fn open_refuses_paths_and_other_schemes() {
        for bad in ["file:///C:/x", "C:\\Windows\\cmd.exe", "ms-settings:privacy", "../x", "javascript:1"] {
            assert!(open(bad).unwrap_err().starts_with("bad_command"), "{bad}");
        }
    }
}
