// The arrow's tip is at (4, 3) in its box.
window.__TAURI__.event.listen("pointer", (e) => {
  document.getElementById("cursor").style.transform = `translate(${e.payload.x - 4}px, ${e.payload.y - 3}px)`;
});
