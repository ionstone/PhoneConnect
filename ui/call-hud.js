"use strict";

const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;

const $ = (id) => document.getElementById(id);
let state = null;

function pad(n) {
  return String(n).padStart(2, "0");
}

function formatDuration(ms) {
  const total = Math.max(0, Math.floor(ms / 1000));
  const hours = Math.floor(total / 3600);
  const minutes = Math.floor((total % 3600) / 60);
  const seconds = total % 60;
  return hours ? `${hours}:${pad(minutes)}:${pad(seconds)}` : `${minutes}:${pad(seconds)}`;
}

function formatNumber(raw) {
  if (!raw) return "";
  const compact = raw.replace(/[\s().-]/g, "");
  const indian = compact.match(/^(?:\+91|91)(\d{5})(\d{5})$/);
  if (indian) return `+91 ${indian[1]} ${indian[2]}`;
  const local = compact.match(/^(\d{5})(\d{5})$/);
  if (local) return `${local[1]} ${local[2]}`;
  return compact;
}

function icon(id) {
  const ns = "http://www.w3.org/2000/svg";
  const svg = document.createElementNS(ns, "svg");
  const use = document.createElementNS(ns, "use");
  use.setAttribute("href", `#${id}`);
  svg.append(use);
  return svg;
}

function run(command, args) {
  return invoke(command, args).catch((error) => {
    invoke("report_ui_error", { message: `hud ${command}: ${error}` }).catch(() => {});
  });
}

function audioRunning() {
  return ["connecting", "ready", "live"].includes(state?.callAudio?.state?.kind);
}

function statusLine(call) {
  const audioKind = state?.callAudio?.state?.kind;
  const via = state?.callAudio?.state?.via;
  const suffix = state?.callAudio?.macMicMuted
    ? " · Mic muted"
    : audioKind === "live"
      ? ` · ${via}`
      : "";
  if (call.onHold) return `On Hold${suffix}`;
  switch (call.phase) {
    case "ringing":
      return "Incoming Cellular Call";
    case "dialing":
      return "Calling…";
    case "alerting":
      return "Ringing…";
    default: {
      const timer = call.answeredAtMs ? formatDuration(Date.now() - call.answeredAtMs) : "Connected";
      return `${timer}${suffix}`;
    }
  }
}

function render() {
  const call = state?.call;
  if (!call) return;

  const formatted = call.number ? formatNumber(call.number) : "";
  $("hud-name").textContent = call.name || formatted || "Unknown number";
  setContactAvatar($("hud-avatar"), call.name, call.photo, "i-call");

  const ringing = call.phase === "ringing";
  const active = call.phase === "active";
  $("hud-ringing-actions").classList.toggle("hidden", !ringing);
  $("hud-active-actions").classList.toggle("hidden", ringing);

  const micMuted = Boolean(state?.callAudio?.macMicMuted);
  $("hud-mute").disabled = !state?.callAudio?.enabled;
  $("hud-mute").classList.toggle("on", micMuted);
  $("hud-mute").title = micMuted ? "Unmute Mac Microphone" : "Mute Mac Microphone";
  $("hud-mute-icon").setAttribute("href", micMuted ? "#i-mic-off" : "#i-mic");

  $("hud-hold").disabled = !active;
  $("hud-hold").classList.toggle("on", Boolean(call.onHold));
  const running = audioRunning();
  $("hud-audio").disabled = !state?.callAudio?.enabled;
  $("hud-audio").classList.toggle("on", running);

  $("hud-status").textContent = statusLine(call);
  const dot = $("hud-dot");
  const audioKind = state?.callAudio?.state?.kind;
  dot.className = "hud-dot";
  if (ringing) dot.classList.add("ringing");
  else if (state?.callAudio?.warning || audioKind === "failed") dot.classList.add("problem");
  else if (audioKind === "live") dot.classList.add("live");

  const waiting = state?.waiting;
  $("hud-waiting").classList.toggle("hidden", !waiting);
  if (waiting) {
    $("hud-waiting-number").textContent = waiting.name || formatNumber(waiting.number) || "Unknown number";
  }
}

async function init() {
  document.querySelectorAll("button").forEach((button) => {
    button.addEventListener("mousedown", (event) => event.stopPropagation());
  });
  $("hud-info").addEventListener("click", () => run("open_main_window"));
  $("hud-expand").addEventListener("click", () => run("open_main_window"));
  $("hud-decline").addEventListener("click", () => run("decline"));
  $("hud-answer").addEventListener("click", () => run("answer"));
  $("hud-hold").addEventListener("click", () => run("swap_calls"));
  $("hud-mute").addEventListener("click", () => run("set_mac_mic_muted", { muted: !state?.callAudio?.macMicMuted }));
  $("hud-audio").addEventListener("click", () => run(audioRunning() ? "stop_call_audio" : "start_call_audio"));
  $("hud-end").addEventListener("click", () => run("hang_up"));
  $("hud-wait-decline").addEventListener("click", () => run("decline_waiting"));
  $("hud-wait-swap").addEventListener("click", () => run("swap_calls"));
  $("hud-wait-end").addEventListener("click", () => run("end_and_accept_waiting"));

  const safeRender = () => {
    try {
      render();
    } catch (error) {
      invoke("report_ui_error", { message: `hud render: ${error}` }).catch(() => {});
    }
  };

  await listen("phone-state", (event) => {
    state = event.payload;
    safeRender();
  });
  document.addEventListener("visibilitychange", () => {
    if (!document.hidden) {
      invoke("get_state").then((next) => {
        state = next;
        safeRender();
      }).catch(() => {});
    }
  });
  state = await invoke("get_state");
  safeRender();
  setInterval(() => {
    if (state?.call?.phase === "active" && !state.call.onHold) {
      $("hud-status").textContent = statusLine(state.call);
    }
  }, 1000);
}

init().catch((error) => {
  invoke("report_ui_error", { message: `hud init failed: ${error}` }).catch(() => {});
});
