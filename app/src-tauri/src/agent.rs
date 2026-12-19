//! The worker thread: starts the brain, keeps one session open, and turns what
//! happens into a `View` the windows draw. Screen, microphone and input are
//! only ever touched from here.

use std::net::{SocketAddr, TcpListener};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc::{Receiver, Sender, TryRecvError, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use freefall_client_core::brain::{self, StartedBrain};
use freefall_client_core::plan::PlannedEvent;
use freefall_client_core::privacy::{CaptureScope, private_display};
use freefall_client_core::protocol::brain::Speaker as Who;
use freefall_client_core::protocol::{BrainEvent, Mode};
use freefall_client_core::safety::{ConfirmPolicy, UserEventKind};
use freefall_client_core::session::{Client, ClientConfig};
use freefall_client_core::transport::WsTransport;
use freefall_client_core::{disclosure, owner};
use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager};

use crate::settings::{self, Settings};
use crate::speaker::Speaker;
use crate::wake::Wake;
use crate::{mic, os, windows};

const FRAME_EVERY: Duration = Duration::from_secs(1);
/// Right after an action: the brain waits for a frame that shows its effect.
const FRAME_AFTER_ACTION: Duration = Duration::from_millis(250);
const SETTLED: Duration = Duration::from_millis(100);
const ACTION_WINDOW: Duration = Duration::from_secs(2);
/// How long the on-screen cursor takes to reach a point (see ui/overlay.html).
const GLIDE: Duration = Duration::from_millis(260);
/// Points closer together than this are one quick series.
const HURRY: Duration = Duration::from_millis(500);
const FEED_MAX: usize = 100;
const DRAWING: &str = "drawing";
/// Longer than any request; a stuck key must not record for ever.
const MAX_TALK: Duration = Duration::from_secs(60);
/// A conversation nobody speaks in ends: it costs money and sends the screen.
const QUIET: Duration = Duration::from_secs(90);
/// After "goodbye": time for the agent to say it back.
const FAREWELL: Duration = Duration::from_secs(3);

pub enum Cmd {
    Text(String),
    Talk(bool),
    /// Start or end a spoken conversation.
    Live(bool),
    Confirm { id: String, approved: bool },
    /// The answer to "these services will receive your screen".
    Accept(bool),
    Stop,
    /// Settings changed, or "Try again".
    Restart,
    Quit,
}

#[derive(Clone, Serialize)]
pub struct Item {
    /// you, say, action, done, error or info.
    kind: &'static str,
    text: String,
    /// Still being spoken: its next transcript replaces it.
    #[serde(skip)]
    open: bool,
}

#[derive(Clone, Serialize)]
pub struct Confirm {
    id: String,
    summary: String,
    seconds: f64,
}

/// Everything the windows show.
#[derive(Clone, Serialize, Default)]
pub struct View {
    /// starting, consent, ready, listening, live, working, waiting or error.
    phase: &'static str,
    detail: String,
    mode: String,
    recipients: Vec<String>,
    /// A spoken conversation is on.
    live: bool,
    confirm: Option<Confirm>,
    feed: Vec<Item>,
}

pub struct Shared {
    pub view: Mutex<View>,
    pub settings: Mutex<Settings>,
    pub settings_path: PathBuf,
    pub tx: Mutex<Sender<Cmd>>,
}

impl Shared {
    pub fn send(&self, c: Cmd) {
        let _ = self.tx.lock().unwrap().send(c);
    }
}

enum End {
    Stopped,
    Restart,
    Quit,
}

struct Brain {
    process: StartedBrain,
    url: String,
    token: String,
}

/// A spoken conversation: the microphone streams to the live model, which
/// answers aloud and acts, until it is ended.
struct Live {
    /// Said before the model was connected; sent once it is.
    held: Option<Vec<u8>>,
    /// None: no speakers, so the answers are only written.
    speaker: Option<Speaker>,
    /// When someone last spoke or the agent last acted.
    active: Instant,
    /// What the user said last.
    heard: String,
}

/// The whole utterance is a goodbye. "Type bye in the chat" is not.
fn is_goodbye(said: &str) -> bool {
    let said = said.to_lowercase().replace(['\'', '\u{2019}'], "");
    let words: Vec<&str> = said
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !matches!(*w, "" | "ok" | "okay" | "thanks" | "thank" | "you" | "jarvis" | "now" | "for" | "please"))
        .collect();
    matches!(words.join(" ").as_str(), "bye" | "bye bye" | "goodbye" | "good bye" | "thats all" | "stop listening" | "go to sleep")
}

struct Worker {
    app: AppHandle,
    shared: Arc<Shared>,
    rx: Receiver<Cmd>,
    /// A request typed while there was no session, sent once there is one.
    pending: Option<String>,
    /// Speech was sent: the next task's title is what the user said.
    spoken: bool,
}

pub fn spawn(app: AppHandle, shared: Arc<Shared>, rx: Receiver<Cmd>) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        Worker {
            app,
            shared,
            rx,
            pending: None,
            spoken: false,
        }
        .run()
    })
}

/// The Python that runs the brain: DESKPILOT_PYTHON, the one in the installed
/// app, or the `.venv` of the checkout this build runs from.
pub fn python(app: &AppHandle) -> Result<PathBuf, String> {
    if let Some(p) = std::env::var_os("DESKPILOT_PYTHON") {
        return Ok(p.into());
    }
    let exe = |root: &Path, venv: bool| match (cfg!(windows), venv) {
        (true, true) => root.join("Scripts/python.exe"),
        (true, false) => root.join("python.exe"),
        (false, _) => root.join("bin/python3"),
    };
    let mut places = Vec::new();
    if let Ok(dir) = app.path().resource_dir() {
        places.push(exe(&dir.join("brain/python"), false));
    }
    if let Ok(me) = std::env::current_exe() {
        for dir in me.ancestors().filter(|d| d.join("engine/brain/pyproject.toml").is_file()) {
            places.push(exe(&dir.join(".venv"), true));
        }
    }
    places
        .into_iter()
        .find(|p| p.is_file())
        .ok_or_else(|| "The agent's Python is missing. Reinstall Deskpilot, or set DESKPILOT_PYTHON.".into())
}

/// No console window flashes up for the brain.
pub fn hidden(cmd: &mut Command) -> &mut Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    cmd
}

fn mode_of(s: &str) -> Mode {
    match s {
        "background" => Mode::Background,
        "drive" => Mode::Drive,
        _ => Mode::DryRun,
    }
}

/// What a batch of input touches.
#[derive(Debug, PartialEq, Default)]
struct Touches {
    points: Vec<(f64, f64)>,
    /// A button or the wheel acts where the pointer already is.
    at_pointer: bool,
    keys: bool,
}

/// Space while two of Ctrl, Shift and Alt are down: every talk-key choice
/// (main.rs TALK_KEYS). The agent never starts or stops the user's recording.
fn presses_talk_keys(events: &[PlannedEvent]) -> bool {
    let modifier = |k: &str| match k {
        "control" | "ctrl" | "rightcontrol" => Some(0),
        "shift" | "rightshift" => Some(1),
        "alt" | "option" | "rightoption" => Some(2),
        _ => None,
    };
    let mut down = [false; 3];
    for e in events {
        match e {
            PlannedEvent::KeyDown { key } if key == "space" && down.iter().filter(|d| **d).count() >= 2 => return true,
            PlannedEvent::KeyDown { key } => {
                if let Some(i) = modifier(key) {
                    down[i] = true;
                }
            }
            PlannedEvent::KeyUp { key } => {
                if let Some(i) = modifier(key) {
                    down[i] = false;
                }
            }
            _ => {}
        }
    }
    false
}

fn touches(events: &[PlannedEvent]) -> Touches {
    let mut t = Touches::default();
    for e in events {
        match e {
            PlannedEvent::MouseMove { x, y } => t.points.push((*x, *y)),
            PlannedEvent::MouseDown { .. } | PlannedEvent::Scroll { .. } => t.at_pointer |= t.points.is_empty(),
            PlannedEvent::KeyDown { .. } | PlannedEvent::Unicode { .. } => t.keys = true,
            PlannedEvent::MouseUp { .. } | PlannedEvent::KeyUp { .. } | PlannedEvent::Sleep { .. } => {}
        }
    }
    t
}

/// `press #7 (button "Send")` reads `Press button "Send"`. Anything else is
/// shown exactly as the brain wrote it.
fn plain(summary: &str) -> String {
    if let Some((verb @ "press", rest)) = summary.split_once(" #")
        && let Some((n, what)) = rest.split_once(" (")
        && n.bytes().all(|b| b.is_ascii_digit())
        && let Some(what) = what.strip_suffix(')')
    {
        return format!("{}{} {what}", verb[..1].to_uppercase(), &verb[1..]);
    }
    summary.into()
}

impl Worker {
    fn run(mut self) {
        std::thread::spawn(os::list_apps);
        if let Err(e) = os::init() {
            self.fail(&e);
        }
        let mut brain = None;
        loop {
            match self.session(&mut brain) {
                Ok(End::Stopped) => {}
                Ok(End::Restart) => brain = None,
                Ok(End::Quit) => return,
                Err(e) => {
                    brain = None;
                    self.fail(&e);
                    if !self.wait_after_error() {
                        return;
                    }
                }
            }
        }
    }

    /// Change the view and show it.
    fn show(&self, change: impl FnOnce(&mut View)) {
        let view = {
            let mut v = self.shared.view.lock().unwrap();
            change(&mut v);
            let extra = v.feed.len().saturating_sub(FEED_MAX);
            v.feed.drain(..extra);
            v.clone()
        };
        windows::follow(&self.app, view.phase, &view.mode);
        let _ = self.app.emit("view", view);
    }

    fn phase(&self, phase: &'static str, detail: &str) {
        self.show(|v| {
            v.phase = phase;
            v.detail = detail.into();
        });
    }

    fn note(&self, kind: &'static str, text: impl Into<String>) {
        let text = text.into();
        self.show(|v| v.feed.push(Item { kind, text, open: false }));
    }

    fn fail(&self, e: &str) {
        self.show(|v| {
            v.phase = "error";
            v.detail = e.into();
            v.confirm = None;
            v.live = false;
        });
    }

    /// Wait for "Try again", new settings or a new request. False: quit.
    fn wait_after_error(&mut self) -> bool {
        loop {
            match self.rx.recv() {
                Err(_) | Ok(Cmd::Quit) => return false,
                Ok(Cmd::Restart) => return true,
                Ok(Cmd::Text(t)) => {
                    self.pending = Some(t);
                    return true;
                }
                Ok(_) => {}
            }
        }
    }

    fn start_brain(&self, s: &Settings) -> Result<Brain, String> {
        // A fresh free port each time; the owner token proves the brain is ours.
        let addr: SocketAddr = TcpListener::bind("127.0.0.1:0")
            .and_then(|l| l.local_addr())
            .map_err(|e| format!("No local port is free: {e}"))?;
        let token = owner::random_hex()?;
        let mut cmd = brain::command(&python(&self.app)?, addr, &token);
        cmd.args(["--provider", &s.planner(), "--decider", s.decider(), "--stt", &s.stt]);
        for vendor in s.key_vendors() {
            let key = settings::key(vendor)
                .ok_or_else(|| format!("Add your {} API key in Settings to start.", settings::label(vendor)))?;
            cmd.env(settings::key_env(vendor).unwrap_or_default(), key);
        }
        hidden(&mut cmd);
        Ok(Brain {
            process: StartedBrain::start(cmd, addr, brain::START_WAIT)?,
            url: owner::url(addr),
            token,
        })
    }

    fn session(&mut self, brain: &mut Option<Brain>) -> Result<End, String> {
        let s = self.shared.settings.lock().unwrap().clone();
        let mode = mode_of(&s.mode);
        self.show(|v| {
            v.phase = "starting";
            v.detail = "Starting the agent".into();
            v.mode = s.mode.clone();
            v.confirm = None;
            v.live = false;
            v.recipients.clear();
        });
        if mode == Mode::Drive && !s.drive_ok {
            return Err("Full control needs your OK first. Turn it on in Settings.".into());
        }
        if mode != Mode::DryRun {
            if s.provider == "demo" {
                return Err("The demo only previews. Choose an AI model in Settings to let it act.".into());
            }
            let missing = os::missing_permissions();
            if !missing.is_empty() {
                return Err(format!(
                    "Allow Deskpilot under System Settings > Privacy & Security: {}. Then try again.",
                    missing.join(", ")
                ));
            }
        }
        let target = match mode {
            Mode::Background if s.target.is_empty() => return Err("Choose the app to work in, in Settings.".into()),
            Mode::Background => Some(
                os::find_target(&s.target)
                    .map_err(|_| format!("{} is not open. Open it, then try again.", s.target))?,
            ),
            _ => None,
        };
        let backends = os::backends(target, mode == Mode::Background)?;
        let mut cfg = ClientConfig::new(os::CLIENT_NAME);
        cfg.platform = Some(os::PLATFORM.into());
        cfg.mode = mode;
        cfg.confirm = ConfirmPolicy::Ask;
        cfg.drive_consent = s.drive_ok;
        if let Some(binding) = target {
            let display = private_display(binding, &backends.capture.displays(), &backends.capture.windows())
                .ok_or_else(|| format!("{} has no window on screen. Restore it, then try again.", s.target))?;
            cfg.scope = CaptureScope::Private {
                display,
                binding,
                name: s.target.clone(),
            };
        }
        if brain.is_none() {
            *brain = Some(self.start_brain(&s)?);
        }
        let brain = brain.as_mut().unwrap();
        cfg.owner_token = Some(brain.token.clone());
        let transport = WsTransport::connect(&brain.url, Duration::from_secs(5))?;
        let mut c = Client::new(cfg, transport, backends);
        let mut watch = os::monitor()?;
        c.set_user_monitor(if mode == Mode::DryRun {
            // A preview moves nothing, so only Esc twice stops it.
            Box::new(move || {
                let mut events = watch();
                events.retain(|e| matches!(e.kind, UserEventKind::KeyDown { escape: true }));
                events
            })
        } else {
            watch
        });
        let app = self.app.clone();
        let mut shown: Option<Instant> = None;
        c.set_pointer_hook(Box::new(move |x, y| {
            // The many strokes of a drawing do not each wait for the cursor.
            let rushed = shown.is_some_and(|t| t.elapsed() < HURRY);
            if !rushed && windows::point_at(&app, x, y) {
                std::thread::sleep(GLIDE);
            }
            shown = Some(Instant::now());
        }));
        let app = self.app.clone();
        c.set_input_guard(Box::new(move |events| {
            if presses_talk_keys(events) {
                return Err("bad_command: the talk keys belong to the user".into());
            }
            let t = touches(events);
            if windows::is_ours(&app, &t.points, t.at_pointer, t.keys) {
                return Err("bad_command: Deskpilot's own windows are off limits".into());
            }
            Ok(())
        }));
        c.set_opener(Box::new(os::open));
        let created = c.start(Duration::from_secs(15))?;

        let new: Vec<String> = disclosure::recipients(&created, &disclosure::env_base_url)
            .into_iter()
            .filter(|r| !s.accepted.contains(r))
            .collect();
        if !new.is_empty()
            && let Some(end) = self.ask_consent(new)?
        {
            return Ok(end);
        }
        self.phase("ready", "");
        let result = self.serve(&mut c, &s);
        c.release_input();
        windows::hide_pointer(&self.app);
        self.show(|v| v.confirm = None);
        // The brain's own last words beat "connection closed".
        result.map_err(|e| brain.process.exited().unwrap_or(e))
    }

    /// Name who receives the screen and wait for a yes. None: go on.
    fn ask_consent(&mut self, recipients: Vec<String>) -> Result<Option<End>, String> {
        self.show(|v| {
            v.phase = "consent";
            v.recipients = recipients.clone();
        });
        loop {
            match self.rx.recv() {
                Err(_) | Ok(Cmd::Quit) => return Ok(Some(End::Quit)),
                Ok(Cmd::Restart) => return Ok(Some(End::Restart)),
                Ok(Cmd::Text(t)) => self.pending = Some(t),
                Ok(Cmd::Accept(false)) => {
                    self.pending = None;
                    return Err("Nothing was sent. Choose another model in Settings, or try again.".into());
                }
                Ok(Cmd::Accept(true)) => {
                    let mut s = self.shared.settings.lock().unwrap();
                    s.accepted.extend(recipients);
                    return s.save(&self.shared.settings_path).map(|()| None);
                }
                Ok(_) => {}
            }
        }
    }

    fn serve(&mut self, c: &mut Client<WsTransport>, s: &Settings) -> Result<End, String> {
        let mut busy = false;
        let mut last_frame = Instant::now();
        let mut last_action = Instant::now() - ACTION_WINDOW;
        let mut talk: Option<(mic::Mic, Receiver<Vec<u8>>, Instant)> = None;
        let mut live: Option<Live> = None;
        let mut wake = if s.wake && s.can_talk() {
            Wake::start().inspect_err(|e| self.note("error", e.as_str())).ok()
        } else {
            None
        };
        // Open while "Hey Jarvis" or a conversation listens.
        let mut ears: Option<(mic::Mic, Receiver<Vec<u8>>)> = None;
        let (mut results, mut logged) = (0, 0);
        loop {
            let cmd = match self.pending.take() {
                Some(t) => Ok(Cmd::Text(t)),
                None => self.rx.try_recv(),
            };
            match cmd {
                Err(TryRecvError::Disconnected) | Ok(Cmd::Quit) => return Ok(End::Quit),
                Err(TryRecvError::Empty) | Ok(Cmd::Accept(_)) => {}
                Ok(Cmd::Restart) => return Ok(End::Restart),
                Ok(Cmd::Stop) => c.stop()?,
                Ok(Cmd::Confirm { id, approved }) => {
                    // Only the question on screen can be answered, once.
                    let current = self.shared.view.lock().unwrap().confirm.as_ref().is_some_and(|q| q.id == id);
                    if current {
                        c.reply_confirm(&id, approved)?;
                        self.show(|v| {
                            v.confirm = None;
                            v.phase = "working";
                        });
                        self.note("info", if approved { "You allowed it" } else { "You said no" });
                    }
                }
                Ok(Cmd::Text(t)) => {
                    self.note("you", t.clone());
                    self.phase("working", "Looking at the screen");
                    if !c.capture_once()? {
                        self.note("error", c.log.last().cloned().unwrap_or("The screen could not be read".into()));
                    }
                    last_frame = Instant::now();
                    c.send_text(&t)?;
                    busy = true;
                }
                Ok(Cmd::Live(true)) if live.is_none() => live = self.start_live(c, s, Vec::new())?,
                Ok(Cmd::Live(true)) => {}
                Ok(Cmd::Live(false)) => c.live_stop()?,
                // Already listening.
                Ok(Cmd::Talk(true)) if live.is_some() => {}
                Ok(Cmd::Talk(true)) if s.stt == "off" => {
                    self.note("info", "Voice is off. Choose a speech option in Settings.");
                    windows::show_main(&self.app);
                }
                Ok(Cmd::Talk(true)) if talk.is_none() => {
                    let (tx, rx) = channel();
                    match mic::open(tx) {
                        Ok(m) => {
                            talk = Some((m, rx, Instant::now()));
                            self.phase("listening", "");
                        }
                        Err(e) => self.note("error", e),
                    }
                }
                Ok(Cmd::Talk(true)) => {}
                Ok(Cmd::Talk(false)) => {
                    if let Some((m, rx, since)) = talk.take() {
                        drop(m);
                        busy |= self.finish_talk(c, &rx, since)?;
                    }
                }
            }
            if let Some((_, rx, since)) = &talk {
                for pcm in rx.try_iter() {
                    let _ = self.app.emit("level", mic::level(&pcm));
                    c.send_audio(&pcm)?;
                }
                if since.elapsed() > MAX_TALK {
                    let _ = self.shared.tx.lock().unwrap().send(Cmd::Talk(false));
                }
            }
            if wake.is_none() && live.is_none() {
                ears = None;
            } else if ears.is_none() {
                let (tx, rx) = channel();
                match mic::open(tx) {
                    Ok(m) => ears = Some((m, rx)),
                    Err(e) => {
                        self.note("error", e);
                        wake = None;
                        if live.take().is_some() {
                            c.live_stop()?;
                            self.end_live(busy);
                        }
                    }
                }
            }
            if let Some((_, rx)) = &ears {
                for mut pcm in rx.try_iter() {
                    if let Some(l) = &mut live {
                        let _ = self.app.emit("level", mic::level(&pcm));
                        // shortcut: deaf while it speaks, so it never answers its own voice from the
                        // speakers; echo cancelling would let the user talk over it.
                        if l.speaker.as_ref().is_some_and(Speaker::playing) {
                            pcm.fill(0);
                        }
                        match &mut l.held {
                            Some(held) => held.extend(pcm),
                            None => c.send_audio(&pcm)?,
                        }
                    } else if talk.is_none()
                        && let Some(w) = &mut wake
                    {
                        match w.hear(pcm) {
                            Ok(Some(said)) => live = self.start_live(c, s, said)?,
                            Ok(None) => {}
                            Err(e) => {
                                self.note("error", e);
                                wake = None;
                            }
                        }
                    }
                }
            }

            c.poll_user()?;
            let event = if c.stopped() {
                None
            } else {
                c.pump(Duration::from_millis(if talk.is_some() || live.is_some() { 20 } else { 80 }))?
            };
            if let Some(e) = event {
                self.on_live(&e, c, &mut live, busy)?;
                self.on_event(e, &mut busy, talk.is_some());
            }
            let said = std::mem::take(&mut c.voice);
            if let Some(l) = &mut live {
                if !said.is_empty() || busy || c.results.len() > results {
                    l.active = Instant::now();
                }
                let speaking = l.speaker.as_ref().is_some_and(|s| {
                    s.play(&said);
                    s.playing()
                });
                let over = if is_goodbye(&l.heard) { FAREWELL } else { QUIET };
                if l.held.is_none() && !speaking && l.active.elapsed() > over {
                    if over == QUIET {
                        self.note("info", "Nobody spoke for a while, so the conversation ended");
                    }
                    l.active = Instant::now();
                    c.live_stop()?;
                }
            }
            if c.results.len() > results {
                last_action = Instant::now();
            }
            // A stopped drawing fails all its lines for one reason: say it once.
            let mut errors: Vec<&String> = c.results[results..].iter().filter_map(|r| r.error.as_ref()).collect();
            errors.dedup();
            for e in errors {
                let e = e.trim_start_matches("bad_command: ");
                self.note("error", match e {
                    "interrupted by the user" => "You used the mouse or keyboard, so I stopped",
                    _ => e,
                });
            }
            results = c.results.len();
            for l in &c.log[logged.min(c.log.len())..] {
                eprintln!("session: {l}");
            }
            logged = c.log.len();
            if c.stopped() {
                self.note("info", "Stopped");
                return Ok(End::Stopped);
            }
            // Nothing changes on screen while "Are you sure?" waits for the user.
            let waiting = self.shared.view.lock().unwrap().confirm.is_some();
            // Not between the strokes of a drawing: a screenshot would stall each one.
            let settled = last_action.elapsed() > SETTLED && last_action.elapsed() < ACTION_WINDOW;
            let every = if settled { FRAME_AFTER_ACTION } else { FRAME_EVERY };
            if (busy || live.is_some()) && !waiting && last_frame.elapsed() >= every {
                let t = Instant::now();
                c.capture_once()?;
                if t.elapsed() > Duration::from_millis(200) {
                    eprintln!("slow frame: {} ms", t.elapsed().as_millis());
                }
                last_frame = Instant::now();
            }
        }
    }

    /// Ask for a conversation. `said`: the words that started it, for the model to answer.
    fn start_live(&mut self, c: &mut Client<WsTransport>, s: &Settings, said: Vec<u8>) -> Result<Option<Live>, String> {
        if !s.can_talk() {
            self.note("info", "Talking needs Google Gemini as the AI model. Choose it in Settings.");
            windows::show_main(&self.app);
            return Ok(None);
        }
        let speaker = Speaker::open().inspect_err(|e| self.note("error", e.as_str())).ok();
        self.show(|v| {
            v.live = true;
            v.phase = "live";
            v.detail = "Connecting".into();
        });
        c.capture_once()?;
        c.live_start()?;
        Ok(Some(Live {
            held: Some(said),
            speaker,
            active: Instant::now(),
            heard: String::new(),
        }))
    }

    fn end_live(&self, busy: bool) {
        self.show(|v| {
            v.live = false;
            v.feed.iter_mut().for_each(|i| i.open = false);
        });
        if !busy {
            self.idle();
        }
    }

    /// What a conversation's own messages change.
    fn on_live(
        &mut self,
        e: &BrainEvent,
        c: &mut Client<WsTransport>,
        live: &mut Option<Live>,
        busy: bool,
    ) -> Result<(), String> {
        let Some(l) = live else {
            // It connected after the user had already ended it.
            if matches!(e, BrainEvent::LiveState(s) if s.on) {
                c.live_stop()?;
            }
            return Ok(());
        };
        match e {
            BrainEvent::LiveState(s) if s.on => {
                if let Some(held) = l.held.take() {
                    for pcm in held.chunks(4800) {
                        c.send_audio(pcm)?;
                    }
                }
                l.active = Instant::now();
                if !busy {
                    self.phase("live", "");
                }
            }
            BrainEvent::LiveState(s) => {
                if let Some(e) = &s.error {
                    self.note("error", format!("The conversation ended: {e}"));
                }
                *live = None;
                self.end_live(busy);
            }
            BrainEvent::LiveTranscript(t) => {
                l.active = Instant::now();
                let kind = if t.role == Who::User {
                    l.heard = t.text.clone();
                    "you"
                } else {
                    "say"
                };
                let open = t.is_final != Some(true);
                self.show(|v| match v.feed.iter_mut().rev().find(|i| i.open && i.kind == kind) {
                    Some(i) => (i.text, i.open) = (t.text.clone(), open),
                    None => v.feed.push(Item { kind, text: t.text.clone(), open }),
                });
            }
            BrainEvent::LiveActivity(a) => {
                l.active = Instant::now();
                if a.interrupted == Some(true)
                    && let Some(s) = &l.speaker
                {
                    s.hush();
                }
                // A new turn starts a new line.
                if a.active || a.interrupted == Some(true) {
                    let kind = if a.who == Who::User { "you" } else { "say" };
                    self.show(|v| v.feed.iter_mut().filter(|i| i.kind == kind).for_each(|i| i.open = false));
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// The talk keys were released. True: the brain now has a request.
    fn finish_talk(
        &mut self,
        c: &mut Client<WsTransport>,
        rx: &Receiver<Vec<u8>>,
        since: Instant,
    ) -> Result<bool, String> {
        for pcm in rx.try_iter() {
            c.send_audio(&pcm)?;
        }
        if since.elapsed() < Duration::from_millis(300) {
            self.note("info", "Hold the keys while you speak");
        }
        self.phase("working", "Understanding");
        c.capture_once()?;
        c.end_audio()?;
        self.spoken = true;
        Ok(true)
    }

    fn on_event(&mut self, e: BrainEvent, busy: &mut bool, talking: bool) {
        match e {
            BrainEvent::Label(l) => {
                *busy = matches!(l.label.as_str(), "Thinking" | "Working" | "Waiting for you");
                if !talking && self.shared.view.lock().unwrap().confirm.is_none() {
                    if *busy {
                        self.phase("working", l.detail.as_deref().unwrap_or(&l.label));
                    } else {
                        self.idle();
                    }
                }
            }
            BrainEvent::Commands(c) => {
                if c.cmds.len() > 1 {
                    return self.note_drawing();
                }
                for line in c.cmds.into_iter().map(|c| c.line) {
                    match line.split_once(' ') {
                        Some(("say", _)) => {} // arrives as its own event
                        // The model's own bookkeeping (its task list and notes), not actions.
                        Some(("task" | "note", _)) => {}
                        Some(("done", summary)) if !self.previewing() => {
                            let summary = serde_json::from_str(summary).unwrap_or(summary.to_string());
                            // `task done ID` may have ended the task first: one "done" line, with the summary.
                            self.show(|v| match v.feed.last_mut() {
                                Some(last) if last.kind == "done" => last.text = summary,
                                _ => v.feed.push(Item { kind: "done", text: summary, open: false }),
                            });
                        }
                        Some(("done", _)) => {}
                        _ => self.note("action", line),
                    }
                }
            }
            BrainEvent::ConfirmRequest(r) => self.show(|v| {
                v.phase = "waiting";
                v.confirm = Some(Confirm {
                    id: r.confirm_id,
                    summary: plain(&r.summary),
                    seconds: r.countdown_s,
                });
            }),
            BrainEvent::Say(s) => self.note("say", s.text),
            // One rejected message, not the end of the task.
            BrainEvent::Error(e) if e.code == "bad_event" => eprintln!("brain: {}", e.message),
            BrainEvent::Error(e) => {
                self.spoken = false;
                self.note("error", e.message);
                if !talking {
                    *busy = false;
                    self.idle();
                }
            }
            BrainEvent::TaskUpdated(t) if std::mem::take(&mut self.spoken) && t.state == "active" => {
                self.note("you", t.title);
            }
            BrainEvent::TaskUpdated(t) if t.state == "done" || t.state == "stopped" => {
                *busy = false;
                match (t.state.as_str(), self.previewing()) {
                    ("stopped", _) => self.note("info", format!("Stopped: {}", t.title)),
                    (_, true) => self.note("info", "Preview finished. Nothing was clicked or typed."),
                    // The model's own summary is already shown.
                    _ if self.shared.view.lock().unwrap().feed.last().is_some_and(|i| i.kind == "done") => {}
                    _ => self.note("done", t.title),
                }
                if !talking {
                    self.idle();
                }
            }
            _ => {}
        }
    }

    /// One line for a whole drawing, not hundreds of mouse moves.
    fn note_drawing(&self) {
        let last = self.shared.view.lock().unwrap().feed.last().map(|i| i.text.clone());
        if last.as_deref() != Some(DRAWING) {
            self.note("action", DRAWING);
        }
    }

    fn previewing(&self) -> bool {
        self.shared.view.lock().unwrap().mode == "dry-run"
    }

    fn idle(&self) {
        self.show(|v| {
            v.confirm = None;
            v.phase = if v.live { "live" } else { "ready" };
            v.detail.clear();
        });
        windows::hide_pointer(&self.app);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_agent_cannot_press_the_talk_keys() {
        let down = |k: &str| PlannedEvent::KeyDown { key: k.into() };
        let up = |k: &str| PlannedEvent::KeyUp { key: k.into() };
        for mods in [["control", "shift"], ["control", "alt"], ["alt", "shift"]] {
            assert!(presses_talk_keys(&[down(mods[0]), down(mods[1]), down("space"), up("space")]));
        }
        assert!(!presses_talk_keys(&[down("control"), down("space")]), "one modifier is not a talk key");
        assert!(!presses_talk_keys(&[down("control"), down("shift"), up("shift"), down("space")]));
        assert!(!presses_talk_keys(&[PlannedEvent::Unicode { text: "ctrl shift space".into() }]));
    }
    use freefall_client_core::lines::Button;

    #[test]
    fn only_a_whole_goodbye_ends_the_conversation() {
        for s in ["Goodbye.", "Okay, bye Jarvis", "That\u{2019}s all, thank you", "stop listening please", "Bye-bye!"] {
            assert!(is_goodbye(s), "{s}");
        }
        for s in ["", "Type bye in the chat", "stop", "open Goodbye Earl", "that's all the files, delete them", "thanks"] {
            assert!(!is_goodbye(s), "{s}");
        }
    }

    #[test]
    fn unknown_modes_never_act() {
        assert_eq!(mode_of("drive"), Mode::Drive);
        for s in ["", "dry-run", "Drive", "anything"] {
            assert_eq!(mode_of(s), Mode::DryRun, "{s}");
        }
    }

    #[test]
    fn a_question_is_plain_but_never_loses_detail() {
        assert_eq!(plain(r#"press #7 (button "Delete report")"#), r#"Press button "Delete report""#);
        for s in ["press ctrl+w", r#"type #5 "a (b)""#, "click 10 20 (button \"X\")", "press #7"] {
            assert_eq!(plain(s), s);
        }
    }

    #[test]
    fn the_guard_sees_every_point_of_a_drag_and_all_typing() {
        let drag = [
            PlannedEvent::MouseMove { x: 1.0, y: 2.0 },
            PlannedEvent::MouseDown { button: Button::Left },
            PlannedEvent::MouseMove { x: 30.0, y: 40.0 },
        ];
        let t = touches(&drag);
        assert_eq!((t.points, t.at_pointer, t.keys), (vec![(1.0, 2.0), (30.0, 40.0)], false, false));
        assert!(touches(&[PlannedEvent::MouseDown { button: Button::Left }]).at_pointer, "hold mouse");
        assert!(touches(&[PlannedEvent::KeyDown { key: "return".into() }]).keys);
        assert!(touches(&[PlannedEvent::Unicode { text: "hi".into() }]).keys);
    }
}
