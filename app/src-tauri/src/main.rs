#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod agent;
mod mic;
mod os;
mod settings;
mod speaker;
mod wake;
mod windows;

use std::collections::BTreeMap;
use std::process::Command;
use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex};

use agent::{Cmd, Shared, View};
use serde_json::{Value, json};
use settings::Settings;
use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Manager, RunEvent, State, WindowEvent};
use tauri_plugin_global_shortcut::{Code, GlobalShortcutExt, Modifiers, Shortcut, ShortcutState};

const KEY_VENDORS: [&str; 4] = ["openai", "anthropic", "gemini", "openrouter"];
const SPEECH_MODELS: [&str; 4] = ["parakeet:v3", "canary:180m-flash", "whisper:small", "whisper:turbo"];

/// Talk keys in order of preference: the first one no other app holds.
const TALK_KEYS: [(Modifiers, &str); 3] = [
    (Modifiers::CONTROL.union(Modifiers::ALT), "Ctrl + Alt + Space"),
    (Modifiers::CONTROL.union(Modifiers::SHIFT), "Ctrl + Shift + Space"),
    (Modifiers::ALT.union(Modifiers::SHIFT), "Alt + Shift + Space"),
];

/// The talk keys that were free, or none.
struct TalkKeys(Option<&'static str>);

type S<'a> = State<'a, Arc<Shared>>;

#[tauri::command]
fn get_view(s: S) -> View {
    s.view.lock().unwrap().clone()
}

#[tauri::command(async)]
fn get_settings(s: S, talk: State<TalkKeys>) -> Value {
    let keys: BTreeMap<&str, bool> = KEY_VENDORS.iter().map(|v| (*v, settings::key(v).is_some())).collect();
    json!({
        "settings": *s.settings.lock().unwrap(),
        "keys": keys,
        "apps": os::apps(),
        "platform": os::PLATFORM,
        "talk_keys": talk.0,
        "permissions": os::missing_permissions(),
    })
}

#[tauri::command]
fn save_settings(s: S, settings: Settings) -> Result<(), String> {
    let mut current = s.settings.lock().unwrap();
    let new = Settings {
        // Only the consent step adds to this list.
        accepted: current.accepted.clone(),
        ..settings
    };
    if new.mode == "drive" && !new.drive_ok {
        return Err("Full control needs your OK first.".into());
    }
    if new == *current {
        return Ok(());
    }
    new.save(&s.settings_path)?;
    *current = new;
    drop(current);
    s.send(Cmd::Restart);
    Ok(())
}

#[tauri::command(async)]
fn set_key(s: S, vendor: String, value: String) -> Result<(), String> {
    settings::set_key(&vendor, &value)?;
    s.send(Cmd::Restart);
    Ok(())
}

#[tauri::command]
fn send_text(s: S, text: String) {
    let text = text.trim();
    if !text.is_empty() {
        s.send(Cmd::Text(text.into()));
    }
}

#[tauri::command]
fn confirm(s: S, id: String, approved: bool) {
    s.send(Cmd::Confirm { id, approved });
}

#[tauri::command]
fn accept(s: S, yes: bool) {
    s.send(Cmd::Accept(yes));
}

#[tauri::command]
fn stop(s: S) {
    s.send(Cmd::Stop);
}

#[tauri::command]
fn retry(s: S) {
    s.send(Cmd::Restart);
}

#[tauri::command]
fn talk(s: S, on: bool) {
    s.send(Cmd::Talk(on));
}

#[tauri::command]
fn live(s: S, on: bool) {
    s.send(Cmd::Live(on));
}

fn speech(app: &AppHandle, args: &[&str]) -> Result<String, String> {
    let mut cmd = Command::new(agent::python(app)?);
    cmd.args(["-I", "-B", "-m", "freefall.cli", "speech-model"]).args(args);
    let out = agent::hidden(&mut cmd).output().map_err(|e| e.to_string())?;
    let text = |b: &[u8]| String::from_utf8_lossy(b).trim().to_string();
    if !out.status.success() {
        let err = text(&out.stderr);
        return Err(err.lines().last().unwrap_or("The download failed.").to_string());
    }
    Ok(text(&out.stdout))
}

/// The on-device speech models already downloaded.
#[tauri::command(async)]
fn speech_installed(app: AppHandle) -> Result<Vec<String>, String> {
    Ok(speech(&app, &["status"])?
        .lines()
        .filter_map(|l| l.split_once(' '))
        .filter(|(_, state)| !state.contains("missing"))
        .map(|(spec, _)| spec.to_string())
        .collect())
}

#[tauri::command(async)]
fn speech_install(app: AppHandle, spec: String) -> Result<(), String> {
    if !SPEECH_MODELS.contains(&spec.as_str()) {
        return Err("Unknown speech model".into());
    }
    speech(&app, &["install", &spec]).map(|_| ())
}

fn tray(app: &AppHandle) -> tauri::Result<()> {
    let open = MenuItem::with_id(app, "open", "Open Deskpilot", true, None::<&str>)?;
    let stop = MenuItem::with_id(app, "stop", "Stop the agent", true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", "Quit", true, None::<&str>)?;
    TrayIconBuilder::new()
        .icon(tauri::include_image!("icons/tray.png"))
        .tooltip("Deskpilot")
        .menu(&Menu::with_items(app, &[&open, &stop, &quit])?)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, e| match e.id().as_ref() {
            "open" => windows::show_main(app),
            "stop" => app.state::<Arc<Shared>>().send(Cmd::Stop),
            "quit" => app.exit(0),
            _ => {}
        })
        .on_tray_icon_event(|tray, e| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = e
            {
                windows::show_main(tray.app_handle());
            }
        })
        .build(app)?;
    Ok(())
}

fn main() {
    let worker = Arc::new(Mutex::new(None));
    let started = worker.clone();
    let app = tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _, _| windows::show_main(app)))
        .plugin(
            tauri_plugin_global_shortcut::Builder::new()
                .with_handler(|app, _, e| {
                    let on = e.state() == ShortcutState::Pressed;
                    app.state::<Arc<Shared>>().send(Cmd::Talk(on));
                })
                .build(),
        )
        .invoke_handler(tauri::generate_handler![
            get_view,
            get_settings,
            save_settings,
            set_key,
            send_text,
            confirm,
            accept,
            stop,
            retry,
            talk,
            live,
            speech_installed,
            speech_install
        ])
        .setup(move |app| {
            let path = app.path().app_config_dir()?.join("settings.json");
            let (tx, rx) = channel();
            let shared = Arc::new(Shared {
                view: Mutex::new(View::default()),
                settings: Mutex::new(Settings::load(&path)),
                settings_path: path,
                tx: Mutex::new(tx),
            });
            app.manage(shared.clone());
            let handle = app.handle();
            let free = TALK_KEYS.iter().find(|(mods, _)| {
                let keys = Shortcut::new(Some(*mods), Code::Space);
                handle.global_shortcut().register(keys).is_ok()
            });
            app.manage(TalkKeys(free.map(|(_, name)| *name)));
            windows::create(handle)?;
            tray(handle)?;
            *started.lock().unwrap() = Some(agent::spawn(handle.clone(), shared, rx));
            Ok(())
        })
        .on_window_event(|w, e| {
            // Closing the main window keeps Deskpilot in the tray.
            if let WindowEvent::CloseRequested { api, .. } = e
                && w.label() == "main"
            {
                api.prevent_close();
                let _ = w.hide();
            }
        })
        .build(tauri::generate_context!())
        .expect("cannot start Deskpilot");
    app.run(move |app, e| {
        if let RunEvent::Exit = e {
            // The worker lets go of held keys and stops the brain.
            app.state::<Arc<Shared>>().send(Cmd::Quit);
            let worker = worker.lock().unwrap().take();
            let end = std::time::Instant::now() + std::time::Duration::from_secs(3);
            while worker.as_ref().is_some_and(|w| !w.is_finished()) && std::time::Instant::now() < end {
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        }
    });
}
