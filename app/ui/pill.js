const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;
const $ = (id) => document.getElementById(id);
let ask = null, timer = 0;

function draw(v) {
  const listening = ["listening", "live"].includes(v.phase);
  document.querySelector("[data-phase]").dataset.phase = v.phase;
  $("status").textContent = v.detail || (listening ? "Listening" : "Working");
  $("level").hidden = !listening;
  $("stop").hidden = !!v.confirm;
  for (const id of ["question", "deny", "allow"]) $(id).hidden = !v.confirm;
  if (v.confirm?.id !== ask?.id) {
    clearInterval(timer);
    ask = v.confirm;
    if (ask) {
      $("ask-text").textContent = ask.summary;
      const end = Date.now() + ask.seconds * 1000;
      timer = setInterval(() => tick(end), 500);
      tick(end);
    }
  } else if (ask) tick.last && ($("status").textContent = tick.last);
}

function tick(end) {
  const s = Math.max(0, Math.round((end - Date.now()) / 1000));
  tick.last = s ? `No answer in ${s} s means no` : "Timed out: not done";
  $("status").textContent = tick.last;
}

const answer = (approved) => ask && invoke("confirm", { id: ask.id, approved });
$("allow").onclick = () => answer(true);
$("deny").onclick = () => answer(false);
$("stop").onclick = () => invoke("stop");
listen("view", (e) => draw(e.payload));
listen("level", (e) => { $("level").firstChild.style.transform = `scaleX(${e.payload})`; });
invoke("get_view").then(draw);
