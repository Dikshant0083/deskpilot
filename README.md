# Deskpilot

**Talk to your computer and it does the work.** Deskpilot is a desktop agent for Windows (and, still
untested, macOS). Say "Hey Jarvis, open YouTube in Chrome" or type it, and it looks at the screen, moves the
mouse and types for you. It asks before anything risky, and pressing Esc twice stops it.

> **Early version.** It works on the author's Windows 11 PC. Start in **Preview**, which never clicks or types.

## What it can do

- **Spoken conversation.** Say "Hey Jarvis" or press **Talk**, then ask for one thing after another. It answers aloud.
- **Work in your apps.** Open apps, click, type, scroll and fill in forms, step by step.
- **Open sites in the browser you name,** or open Chrome with a chosen profile.
- **Explain and draw.** It opens Paint and draws boxes, arrows and labels while it explains a topic.
- **Choose the AI.** OpenAI, Anthropic, Google Gemini, OpenRouter, or a local Ollama model, with your own key.

Spoken conversations need a Google Gemini key. "Hey Jarvis" and Chrome profiles are Windows only.

## How it works

```mermaid
flowchart LR
    You["You: voice or text"] --> App["App<br/>window, tray, microphone"]
    App <--> Brain["Brain (Python)<br/>plans the steps"]
    Brain <--> AI["AI model you chose"]
    Brain --> Gate{"Safety gate"}
    Gate -- safe --> Engine["Engine (Rust)<br/>screen, mouse, keyboard"]
    Gate -- risky --> Ask["Are you sure?"]
    Ask -- Allow --> Engine
    Engine -- new screenshot --> Brain
```

The brain runs on your computer and talks to the app over a local connection only. Your screen and voice
go to the AI service you chose, after the app has named it and you have agreed. With Ollama the model runs
on your computer too.

## Get started (Windows)

You need [Git](https://git-scm.com), [Rust](https://rustup.rs) 1.88 or newer with the Visual Studio C++ build
tools, and [Python](https://www.python.org) 3.11 or newer.

```powershell
git clone https://github.com/Dikshant0083/deskpilot.git
cd deskpilot
python -m venv .venv
.venv\Scripts\pip install -e engine/brain
cargo build --release -p deskpilot
.\target\release\deskpilot.exe
```

Then, in the app:

1. Open **Settings**, pick a provider and paste your API key. For Gemini, create one in
   [Google AI Studio](https://aistudio.google.com/apikey).
2. Choose a mode (see below). Begin with **Preview**.
3. Type a request, press **Talk**, or hold the talk keys (Ctrl+Alt+Space) and speak. If another app uses those
   keys, Settings shows which ones Deskpilot took instead.
4. For hands-free use, turn on **Listen for "Hey Jarvis"** in Settings.

### Things to try

- "Open Notepad and write a shopping list"
- "Open YouTube in Chrome"
- "Open Chrome with my college profile"
- "Open Paint, explain how a load balancer works and draw it"

## Modes

| Mode | What it may do |
|---|---|
| **Preview** (default) | Plans the steps and shows them. Nothing is clicked or typed. |
| **One app** | Sees and acts in one app you pick. Other windows are never captured. |
| **Full control** | Sees the whole screen and uses the real mouse and keyboard. Needs its own consent. |

## Safety and privacy

- **Are you sure?** Deleting, sending, buying, and anything else the safety gate flags waits for you to press
  Allow. No answer within 60 seconds means no. No check catches everything, so watch it in Full control.
- **Stop any time.** Esc twice, the Stop button, or the tray menu. Moving the mouse or typing also interrupts it.
- **Its own windows are off limits.** The agent cannot click Deskpilot's windows, so it cannot approve its own
  prompts, and they are left out of the screen it sees.
- **Keys stay in the system keychain.** API keys live in Windows Credential Manager or the macOS Keychain, never
  in a settings file.
- **The microphone.** With "Hey Jarvis" on it stays open, but only Windows' own offline recognizer hears it until
  you say the words. During a conversation Google receives your voice and screen. It ends when you say
  "goodbye", press End, or say nothing for 90 seconds.

## If something goes wrong

| Problem | Try |
|---|---|
| It stopped in the middle of a task | It stops when you move the mouse or type. Leave both alone while it works. |
| "Hey Jarvis" is not heard | Check that the switch is on in Settings and that the right microphone is the Windows default. The **Talk** button does the same. |
| A link opens in the wrong browser | Links use your default browser. Say "in Chrome" to use Chrome. |
| The drawing app's page is dark | It finds white pages by itself. Use a light page. |
| A new version does not show up | The old one may still be running in the tray. Quit it there first. |

## Known limits

- The macOS app has not been run on a Mac yet. Its engine compiles for Apple Silicon.
- It cannot hear you while it is speaking. Esc twice still stops it.
- "Hey Jarvis" does not recognize every voice equally well.
- Text in drawings is in English capital letters.
- There is no installer yet: you build it from source.

## For developers

```
app/src-tauri/   the app: windows, tray, talk keys, microphone, settings, agent worker
app/ui/          main window, status pill (prompts, countdown) and cursor overlay
engine/brain/    the Python brain: planner, live conversation, safety gate, speech to text
engine/clients/  the Rust engine: core (session, privacy, safety), protocol, windows and macos
engine/protocol/ the brain-client wire protocol (JSON schema)
```

Run the tests:

```powershell
.venv\Scripts\pip install pytest pytest-asyncio
$env:FREEFALL_PYTHON = "$PWD\.venv\Scripts\python.exe"
cargo test --workspace
.venv\Scripts\python -m pytest engine/brain/tests
```

The app finds the brain's Python in `DESKPILOT_PYTHON`, in its bundled `brain/python`, or in a `.venv` in a
folder above it.

**macOS:** build on a Mac; `.github/workflows/macos.yml` does that on GitHub. Allow Deskpilot under System
Settings > Privacy & Security > **Accessibility** and **Screen Recording**. On Windows, `cargo check -p
freefall-macos --target aarch64-apple-darwin` still type-checks the Mac engine.

<details>
<summary><b>What was changed in Freefall</b></summary>


- **Engine core:**
  - Answers "Are you sure?" from the app (`ConfirmPolicy::Ask`), and a stop always turns a pending
    yes into a no.
  - Live conversations: start and stop, and the agent's voice is handed to the app to play.
  - New hooks for the app: Stop, push-to-talk audio, opening apps, drawing the cursor,
    and an input guard.
  - In Full control, reads the front app's element list and its focused element.
- **Windows client:** fixes a crash when one session thread ends before the next one captures
  (COM stays loaded).
  The first screenshot after a pause is now the current screen, not an older one.
- **macOS client:** new, in Rust (`engine/clients/macos`). Freefall's own Mac client is Swift.
- **Protocol:** new client capability `open`. Clients that can open apps say so.
- **Brain:**
  - Windows clients with `open` get the `open "App"` line in the prompt.
  - Element lists are accepted from an owner client in consented Full control.
  - Live mode is told about the app's own commands, and its `check` tool says when no
    real checker is set up (the offline one answered "yes" to everything).
  - Live mode has a `sketch` tool that finds the canvas of the app in front and draws shapes and
    labels on it. The same request again adds only what is missing.
  - Select-all (Ctrl+A / Cmd+A) no longer counts as moving focus.

</details>

## Credits and license

Deskpilot is built on [Freefall](https://github.com/walidboulanouar/freefall) by the Freefall
contributors: its Python brain and its Rust engine are in `engine/`. Both projects use the MIT license; see
[LICENSE](LICENSE) and [engine/LICENSE](engine/LICENSE).

Deskpilot is an independent project, not affiliated with OpenAI, Google or Anthropic.
