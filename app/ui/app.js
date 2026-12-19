const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;
const $ = (id) => document.getElementById(id);
const root = document.querySelector(".app");

const LABELS = { starting: "Starting", consent: "Needs your OK", ready: "Ready", listening: "Listening", live: "Listening", working: "Working", waiting: "Waiting for you", error: "Needs attention" };
const MODELS = { demo: "demo", openai: "gpt-6-luna", anthropic: "claude-haiku-5-5", gemini: "gemini-3.1-flash-lite", openrouter: "anthropic/claude-haiku-5.5", ollama: "" };
const NAMES = { openai: "OpenAI", anthropic: "Anthropic", gemini: "Gemini", openrouter: "OpenRouter" };
const TRIES = ["What is on my screen?", "Open Notepad", "Scroll down"];

let view = { phase: "starting", feed: [] };
let info = null;

const make = (tag, text, cls) => {
  const e = document.createElement(tag);
  e.textContent = text;
  if (cls) e.className = cls;
  return e;
};

function draw(v) {
  view = v;
  // Measured before the cards above it change its height.
  const feed = $("feed");
  const atEnd = feed.scrollHeight - feed.scrollTop - feed.clientHeight < 40;
  const phase = v.phase || "starting";
  root.dataset.phase = phase;
  $("status").textContent = ["working", "live"].includes(phase) && v.detail ? v.detail : LABELS[phase];
  $("stop").hidden = !["listening", "live", "working", "waiting"].includes(phase);
  for (const b of document.querySelectorAll("[data-mode]")) b.setAttribute("aria-pressed", b.dataset.mode === v.mode);
  $("problem").hidden = phase !== "error";
  $("problem-text").textContent = v.detail;
  $("consent").hidden = phase !== "consent";
  $("recipients").replaceChildren(...v.recipients.map((r) => make("li", r)));
  $("live").textContent = v.live ? "End" : "Talk";
  $("live").setAttribute("aria-pressed", v.live);
  $("ask").hidden = !v.confirm;
  $("ask-text").textContent = v.confirm?.summary ?? "";

  feed.replaceChildren(...(v.feed.length ? v.feed.map((i) => make("p", i.text, i.kind)) : [welcome(v.mode)]));
  if (atEnd) feed.scrollTop = feed.scrollHeight;
}

function welcome(mode) {
  const box = make("div", "", "empty");
  box.append(make("h1", "Ask for something on this computer"));
  box.append(make("p", mode === "dry-run" || !mode
    ? "You are in Preview: you see each step, and nothing is clicked or typed."
    : "Deskpilot will act in the apps you allowed, and ask before risky steps."));
  const tries = make("div", "", "tries");
  for (const t of TRIES) {
    const b = make("button", t);
    b.onclick = () => invoke("send_text", { text: t });
    tries.append(b);
  }
  box.append(tries);
  return box;
}

async function load() {
  info = await invoke("get_settings");
  const keys = info.platform === "macos" ? info.talk_keys?.replace("Ctrl", "Control").replace("Alt", "Option") : info.talk_keys;
  $("talk").hidden = !keys;
  $("talk-keys").textContent = keys ?? "";
  $("live").hidden = info.settings.provider !== "gemini";
  $("wake-hint").hidden = !info.settings.wake || info.settings.provider !== "gemini";
  return info.settings;
}

async function save(changes) {
  await invoke("save_settings", { settings: { ...info.settings, ...changes } });
  await load();
}

// ---- composer
const text = $("text");
text.oninput = () => { text.style.height = "40px"; text.style.height = `${text.scrollHeight + 2}px`; };
text.onkeydown = (e) => {
  if (e.key === "Enter" && !e.shiftKey && !e.isComposing) { e.preventDefault(); $("composer").requestSubmit(); }
};
$("composer").onsubmit = (e) => {
  e.preventDefault();
  if (!text.value.trim()) return;
  invoke("send_text", { text: text.value });
  text.value = "";
  text.oninput();
};
$("live").onclick = () => invoke("live", { on: !view.live });
$("stop").onclick = () => invoke("stop");
$("retry").onclick = () => invoke("retry");
$("agree").onclick = () => invoke("accept", { yes: true });
$("refuse").onclick = () => invoke("accept", { yes: false });
$("allow").onclick = () => view.confirm && invoke("confirm", { id: view.confirm.id, approved: true });
$("deny").onclick = () => view.confirm && invoke("confirm", { id: view.confirm.id, approved: false });

// ---- modes
for (const b of document.querySelectorAll("[data-mode]")) {
  b.onclick = async () => {
    const s = await load();
    const mode = b.dataset.mode;
    if (mode === "drive" && !s.drive_ok) return $("drive").showModal();
    if (mode === "background" && !s.target) return openSettings("background");
    await save({ mode });
  };
}
$("drive-no").onclick = () => $("drive").close();
$("drive-yes").onclick = async () => { $("drive").close(); await save({ mode: "drive", drive_ok: true }); };

// ---- settings
let wantedMode = null;
let installed = null;

async function openSettings(mode = null) {
  const s = await load();
  wantedMode = mode;
  $("provider").value = s.provider;
  $("model").value = s.model;
  $("stt").value = s.stt;
  $("wake").checked = s.wake;
  const names = info.apps.map((a) => a.name);
  const options = [["", "Choose an app"], ...info.apps.map((a) => [a.name, `${a.name}: ${a.title}`])];
  if (s.target && !names.includes(s.target)) options.push([s.target, `${s.target} (not open)`]);
  $("target").replaceChildren(...options.map(([v, t]) => new Option(t.slice(0, 80), v)));
  $("target").value = s.target;
  problem("");
  sync();
  $("settings").showModal();
  if (mode === "background") $("target").focus();
}

const problem = (t) => { $("settings-error").textContent = t; $("settings-error").hidden = !t; };

/** Show the key fields and download button the current choices need. */
async function sync() {
  const provider = $("provider").value, stt = $("stt").value;
  $("model-row").hidden = provider === "demo";
  $("wake-row").hidden = provider !== "gemini" || info.platform !== "windows";
  const vendors = [...new Set([provider, stt.split(":")[0]])].filter((v) => NAMES[v]);
  $("keys").replaceChildren(...vendors.map(keyRow));
  const local = /^(whisper|parakeet):/.test(stt);
  $("speech-get").hidden = true;
  if (!local) return;
  installed ??= await invoke("speech_installed").catch(() => []);
  if ($("stt").value !== stt) return;
  $("speech-get").hidden = installed.includes(stt);
  $("speech-note").textContent = "Your voice stays on this computer. Download the speech model once.";
}

function keyRow(vendor) {
  const row = make("div", "", "keyrow");
  const label = make("label", `${NAMES[vendor]} API key`);
  const input = document.createElement("input");
  input.type = "password";
  input.autocomplete = "off";
  input.placeholder = info.keys[vendor] ? "Saved. Type to replace it" : "Paste your key";
  input.dataset.vendor = vendor;
  label.append(input);
  row.append(label);
  if (info.keys[vendor]) {
    const remove = make("button", "Remove");
    remove.type = "button";
    remove.onclick = async () => { await invoke("set_key", { vendor, value: "" }); await load(); sync(); };
    row.append(remove);
  }
  return row;
}

$("open-settings").onclick = () => openSettings();
$("problem-settings").onclick = () => openSettings();
$("settings-cancel").onclick = () => $("settings").close();
$("provider").onchange = () => { $("model").value = MODELS[$("provider").value]; sync(); };
$("stt").onchange = sync;
$("speech-install").onclick = async () => {
  const b = $("speech-install"), spec = $("stt").value;
  b.disabled = true;
  $("speech-note").textContent = "Downloading. This can take a few minutes.";
  try {
    await invoke("speech_install", { spec });
    installed = null;
    await sync();
  } catch (e) {
    problem(`The speech model did not download: ${e}`);
    $("speech-note").textContent = "Not downloaded.";
  }
  b.disabled = false;
};
$("settings-form").onsubmit = async (e) => {
  e.preventDefault();
  const provider = $("provider").value;
  const model = provider === "demo" ? "demo" : $("model").value.trim();
  if (!model) return problem("Enter the model's name.");
  if (wantedMode === "background" && !$("target").value) return problem("Choose the app to work in.");
  if (!$("speech-get").hidden) return problem("Download the speech model first, or turn voice off.");
  try {
    for (const i of $("keys").querySelectorAll("input")) {
      if (i.value.trim()) await invoke("set_key", { vendor: i.dataset.vendor, value: i.value });
    }
    await save({ provider, model, stt: $("stt").value, wake: $("wake").checked, target: $("target").value, ...(wantedMode && { mode: wantedMode }) });
    $("settings").close();
  } catch (err) {
    problem(String(err));
  }
};

listen("view", (e) => draw(e.payload));
invoke("get_view").then(draw);
load();
