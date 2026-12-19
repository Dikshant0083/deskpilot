//! What the desktop app adds to a session: asking the user, the talk key,
//! opening apps, the drawn cursor, the guard on the app's own windows, and
//! the front app's elements in drive mode.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use freefall_client_core::fakes::{self, FakeHandles};
use freefall_client_core::media;
use freefall_client_core::plan::PlannedEvent;
use freefall_client_core::privacy::{AxNode, TargetBinding};
use freefall_client_core::protocol::*;
use freefall_client_core::safety::ConfirmPolicy;
use freefall_client_core::transport::{Incoming, MemTransport, Transport, mem_pair};
use freefall_client_core::{Client, ClientConfig};
use serde_json::{Value, json};

const NOTES: TargetBinding = TargetBinding { pid: 7, start_time: 1 };
const MAIL: TargetBinding = TargetBinding { pid: 8, start_time: 1 };

struct Brain(MemTransport);

impl Brain {
    fn say(&mut self, kind: &str, data: Value) {
        let e = json!({"type": kind, "id": "e", "session": "s_1", "ts": 1.0, "data": data});
        self.0.send_text(e.to_string()).unwrap();
    }
    /// Everything the client sent: text events, and binary ones as "kind N".
    fn all(&mut self) -> Vec<(String, Value)> {
        let mut out = Vec::new();
        while let Some(m) = self.0.recv(Duration::from_millis(20)).unwrap() {
            match m {
                Incoming::Text(t) => {
                    let v: Value = serde_json::from_str(&t).unwrap();
                    out.push((v["type"].as_str().unwrap().into(), v["data"].clone()));
                }
                Incoming::Binary(b) => {
                    let (kind, _, seq, data) = media::decode(&b).unwrap();
                    out.push((format!("media {}", kind as u8), json!([seq, data.len()])));
                }
                Incoming::Closed => break,
            }
        }
        out
    }
    fn one(&mut self, kind: &str) -> Value {
        let all = self.all();
        let mut found = all.iter().filter(|(k, _)| k == kind);
        let d = found.next().unwrap_or_else(|| panic!("no {kind} in {all:?}")).1.clone();
        assert!(found.next().is_none(), "more than one {kind}");
        d
    }
}

fn session(mode: Mode) -> (Client<MemTransport>, Brain, FakeHandles) {
    let (client, brain) = mem_pair();
    let (backends, h) = fakes::backends(None);
    let mut cfg = ClientConfig::new("test");
    cfg.mode = mode;
    cfg.drive_consent = mode == Mode::Drive;
    cfg.confirm = ConfirmPolicy::Ask;
    let mut brain = Brain(brain);
    brain.say("session.created", json!({"session": "s_1", "brain": "b"}));
    let mut c = Client::new(cfg, client, backends);
    c.start(Duration::from_secs(1)).unwrap();
    brain.all();
    (c, brain, h)
}

fn run(c: &mut Client<MemTransport>, brain: &mut Brain, cmd: Value) -> Value {
    brain.say("computer.commands", json!({ "cmds": [cmd] }));
    c.pump(Duration::from_millis(50)).unwrap();
    brain.one("computer.command.results")["results"][0].clone()
}

fn button(owner: TargetBinding) -> AxNode {
    AxNode {
        role: "button".into(),
        title: Some("Save".into()),
        enabled: true,
        owner: Some(owner),
        rect: [10, 10, 40, 20],
        ..Default::default()
    }
}

#[test]
fn a_question_waits_for_the_user_and_a_stop_turns_yes_into_no() {
    let ask = json!({"confirm_id": "k", "summary": "send it", "countdown_s": 60.0});
    let (mut c, mut brain, _h) = session(Mode::DryRun);
    brain.say("confirm.request", ask.clone());
    c.pump(Duration::from_millis(50)).unwrap();
    assert!(brain.all().is_empty(), "nothing is answered for the user");
    c.reply_confirm("k", true).unwrap();
    assert_eq!(brain.one("confirm.reply"), json!({"confirm_id": "k", "approved": true}));

    c.stop().unwrap();
    assert!(c.stopped());
    brain.all();
    c.reply_confirm("k", true).unwrap();
    assert_eq!(brain.one("confirm.reply")["approved"], json!(false));
    brain.say("confirm.request", ask);
    c.pump(Duration::from_millis(50)).unwrap();
    assert_eq!(brain.one("confirm.reply")["approved"], json!(false), "no one is asked after a stop");
}

#[test]
fn the_talk_key_sends_audio_then_its_end() {
    let (mut c, mut brain, _h) = session(Mode::DryRun);
    c.send_audio(&[0; 960]).unwrap();
    c.send_audio(&[0; 480]).unwrap();
    c.end_audio().unwrap();
    let kinds: Vec<_> = brain.all();
    assert_eq!(kinds[0], ("media 2".into(), json!([1, 960])));
    assert_eq!(kinds[1], ("media 2".into(), json!([2, 480])));
    assert_eq!(kinds[2].0, "input.audio.end");
}

#[test]
fn open_goes_to_the_apps_launcher_but_not_in_a_preview() {
    let cmd = json!({"cmd_id": "c", "line": "open \"Notepad\"", "seq": 1});
    for (mode, opened) in [(Mode::Drive, 1), (Mode::DryRun, 0)] {
        let (mut c, mut brain, _h) = session(mode);
        let names = Rc::new(RefCell::new(Vec::new()));
        let log = names.clone();
        c.set_opener(Box::new(move |n| {
            log.borrow_mut().push(n.to_string());
            Ok(())
        }));
        assert_eq!(run(&mut c, &mut brain, cmd.clone())["ok"], json!(true));
        assert_eq!(names.borrow().len(), opened, "{mode:?}");
    }
}

#[test]
fn the_guard_stops_real_input_and_the_cursor_is_shown_first() {
    let (mut c, mut brain, h) = session(Mode::Drive);
    let points = Rc::new(RefCell::new(Vec::new()));
    let log = points.clone();
    c.set_pointer_hook(Box::new(move |x, y| log.borrow_mut().push((x, y))));
    c.set_input_guard(Box::new(|events| {
        let ours = events.iter().any(|e| matches!(e, PlannedEvent::MouseMove { x, .. } if *x < 100.0));
        if ours { Err("bad_command: off limits".into()) } else { Ok(()) }
    }));
    assert!(c.capture_once().unwrap());
    brain.all();
    let click = |line: &str| json!({"cmd_id": "c", "line": line, "frame_seq": 1, "mode": "drive"});
    let r = run(&mut c, &mut brain, click("click 5 5"));
    assert_eq!(r["error"], json!("bad_command: off limits"));
    assert!(h.posted.borrow().is_empty(), "nothing went out");
    assert_eq!(points.borrow().len(), 1);
    assert_eq!(run(&mut c, &mut brain, click("click 640 400"))["ok"], json!(true));
    assert!(!h.posted.borrow().is_empty());
    // A drag that ends on an off-limits window is refused too.
    h.posted.borrow_mut().clear();
    assert_eq!(run(&mut c, &mut brain, click("drag 640 400 5 5"))["ok"], json!(false));
    assert!(h.posted.borrow().is_empty());
}

#[test]
fn drive_lists_the_front_apps_elements_and_only_acts_while_it_is_in_front() {
    let (mut c, mut brain, h) = session(Mode::Drive);
    *h.front.borrow_mut() = Some(NOTES);
    *h.tree.borrow_mut() = vec![button(NOTES), button(MAIL)];
    assert!(c.capture_once().unwrap());
    let sent = brain.all();
    let get = |k: &str| sent.iter().find(|(kind, _)| kind == k).unwrap_or_else(|| panic!("no {k}")).1.clone();
    let table = get("ax.elements");
    assert_eq!(table["elements"].as_array().unwrap().len(), 1, "only the front app's");
    assert_eq!(get("client.state")["ax_focus"]["role"], json!("field"));

    let press = json!({"cmd_id": "c", "line": "press #1", "mode": "drive", "element": {"table": table["table"], "n": 1}});
    assert_eq!(run(&mut c, &mut brain, press.clone())["ok"], json!(true));
    *h.front.borrow_mut() = Some(MAIL);
    assert_eq!(run(&mut c, &mut brain, press)["error"], json!("stale_target"));
    assert_eq!(h.acted.borrow().len(), 1);
}

#[test]
fn a_preview_of_the_whole_screen_reads_no_app() {
    let (mut c, mut brain, h) = session(Mode::DryRun);
    *h.front.borrow_mut() = Some(NOTES);
    *h.tree.borrow_mut() = vec![button(NOTES)];
    assert!(c.capture_once().unwrap());
    assert!(h.ax_reads.borrow().is_empty());
    assert!(!brain.all().iter().any(|(k, _)| k == "ax.elements" || k == "client.state"));
}
