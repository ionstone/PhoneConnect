"use strict";

const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;

const KEYS = [
  ["1", ""], ["2", "ABC"], ["3", "DEF"],
  ["4", "GHI"], ["5", "JKL"], ["6", "MNO"],
  ["7", "PQRS"], ["8", "TUV"], ["9", "WXYZ"],
  ["*", ""], ["0", "+"], ["#", ""],
];
const DIAL_KEY = /^[0-9*#+]$/;
const DTMF_KEY = /^[0-9*#]$/;
const DIAL_NUMBER = /^[0-9+*#\s().-]*$/;
const MAX_DIAL_INPUT_LENGTH = 40;
const LONG_PRESS_MS = 450;
const MAX_LOG_LINES = 400;
const CONNECTION_LABELS = {
  usb: "over the USB cable",
  wifi: "over Wi-Fi",
  hotspot: "over the phone's hotspot",
  tailscale: "over Tailscale",
  address: "at the address you typed",
};
const CONNECTION_HELP = {
  automatic:
    "Uses the USB cable when it's plugged in, otherwise the phone's hotspot, your Wi-Fi (after set-up) or Tailscale.",
  usb: "Plug the phone in and allow USB debugging. Most reliable, and it keeps the phone charged.",
  wifi:
    "Phone and Mac on the same network. Plug in the cable once and press Set up wireless (again after the phone restarts). Some routers keep devices apart; use the hotspot or Tailscale then.",
  hotspot:
    "Turn on the phone's hotspot and join it from the Mac's Wi-Fi menu. After the phone restarts, press Set up wireless once with the cable.",
  tailscale:
    "Install Tailscale on the phone and the Mac, signed in to the same account. After the phone restarts, press Set up wireless once with the cable.",
  address: "Any address that reaches the phone's adb port (5555 unless you changed it).",
};
const LINK_TEXT = {
  connected: "Connected",
  connecting: "Connecting…",
  disconnected: "Connect",
  noPhone: "No phone",
};

const $ = (id) => document.getElementById(id);

function reportUiError(message) {
  invoke("report_ui_error", { message: String(message) }).catch((error) => {
    console.error("couldn't report a UI error", error);
  });
}

window.addEventListener("error", (event) => {
  reportUiError(`${event.message} (${event.filename}:${event.lineno})`);
});
window.addEventListener("unhandledrejection", (event) => {
  reportUiError(`Unhandled rejection: ${event.reason}`);
});

let state = null;
let history = [];
let contacts = [];
let dialMatches = [];
let dialingFromKeypad = false;
let buttonsConnected = false;
let activeTab = "keypad";
let activeList = "recents";
// A call record, a synced contact, or a favorite number in the detail pane.
let selection = null;
let favorites = loadFavorites();
let historyFilter = "all";
let dtmfOpen = false;
let dtmfSent = "";
let toastTimer = null;
let clearArmed = null;
let audioOptions = null;

// ---------- talking to Rust ----------

/** Runs a command; failures are shown to the user and resolve to undefined. */
async function run(command, args) {
  try {
    return await invoke(command, args);
  } catch (error) {
    console.error(`${command} failed`, error);
    toast(String(error));
    return undefined;
  }
}

async function dial(number) {
  const dialled = await run("dial", { number });
  if (dialled !== undefined) {
    $("number").value = "";
    renderDialer();
  }
}

function sendDtmf(key) {
  dtmfSent = (dtmfSent + key).slice(-24);
  $("dtmf-display").textContent = dtmfSent;
  run("send_dtmf", { key });
}

async function loadHistory() {
  history = (await run("get_history")) ?? [];
  if (selection?.startedAtMs != null) {
    const updated = history.find((item) => item.startedAtMs === selection.startedAtMs);
    if (!updated) showPane("keypad");
    else {
      selection = updated;
      showProfile(historyPerson(updated), updated);
    }
  }
  renderHistory();
  renderFavorites();
}

// ---------- small helpers ----------

function el(tag, className = "", text) {
  const node = document.createElement(tag);
  if (className) node.className = className;
  if (text !== undefined) node.textContent = text;
  return node;
}

function icon(id) {
  const ns = "http://www.w3.org/2000/svg";
  const svg = document.createElementNS(ns, "svg");
  const use = document.createElementNS(ns, "use");
  use.setAttribute("href", `#${id}`);
  svg.append(use);
  return svg;
}

function toast(message) {
  const box = $("toast");
  box.textContent = message;
  box.classList.remove("hidden");
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => box.classList.add("hidden"), 4500);
}

function clamp(value, low, high) {
  return Math.min(high, Math.max(low, value));
}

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

/** Groups Indian mobile numbers as +91 98765 43210; leaves anything else alone. */
function formatNumber(raw) {
  if (!raw) return "";
  const compact = raw.replace(/[\s().-]/g, "");
  const indian = compact.match(/^(?:\+91|91)(\d{5})(\d{5})$/);
  if (indian) return `+91 ${indian[1]} ${indian[2]}`;
  const local = compact.match(/^(\d{5})(\d{5})$/);
  if (local) return `${local[1]} ${local[2]}`;
  return compact;
}

function formatWhen(ms) {
  const date = new Date(ms);
  const now = new Date();
  if (date.toDateString() === now.toDateString()) {
    return date.toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
  }
  const yesterday = new Date(now);
  yesterday.setDate(now.getDate() - 1);
  if (date.toDateString() === yesterday.toDateString()) return "Yesterday";
  return date.toLocaleDateString([], { day: "numeric", month: "short" });
}

// ---------- keypad ----------

function buildKeypad(container, onKey, { longPressPlus = false } = {}) {
  for (const [digit, letters] of KEYS) {
    const key = el("button", "key");
    key.append(el("span", "digit", digit), el("span", "letters", letters));
    if (longPressPlus && digit === "0") {
      let timer = null;
      let pressedLong = false;
      key.addEventListener("pointerdown", () => {
        pressedLong = false;
        timer = setTimeout(() => {
          pressedLong = true;
          onKey("+");
        }, LONG_PRESS_MS);
      });
      const cancel = () => clearTimeout(timer);
      key.addEventListener("pointerup", cancel);
      key.addEventListener("pointerleave", cancel);
      key.addEventListener("click", () => {
        if (!pressedLong) onKey("0");
      });
    } else {
      key.addEventListener("click", () => onKey(digit));
    }
    container.append(key);
  }
}

function appendDigit(key) {
  const input = $("number");
  input.value = (input.value + key).slice(0, MAX_DIAL_INPUT_LENGTH);
  renderDialer();
}

function backspace() {
  const input = $("number");
  input.value = Array.from(input.value).slice(0, -1).join("");
  renderDialer();
}

function updateDialActions() {
  const canCall = state?.link === "connected" && !state.call && !dialingFromKeypad;
  const value = $("number").value;
  $("call-button").disabled = !canCall || (!DIAL_NUMBER.test(value) && dialMatches.length !== 1);
  $("backspace").disabled = value.length === 0;
  $("dial-matches").querySelectorAll("button").forEach((button) => {
    button.disabled = !canCall;
  });
}

function dialFromInput() {
  const number = $("number").value.trim();
  if (!DIAL_NUMBER.test(number)) {
    if (dialMatches.length === 1) placeKeypadCall(dialMatches[0].number);
    else focusDialMatch(1);
    return;
  }
  if (number) {
    placeKeypadCall(number);
    return;
  }
  // Like a phone: pressing call on an empty field brings back the last number.
  const last = history.find((record) => record.direction === "outgoing" && record.number);
  if (last) {
    $("number").value = last.number;
    renderDialer();
  }
}

async function placeKeypadCall(number) {
  if (state?.link !== "connected" || state.call || dialingFromKeypad) return;
  dialingFromKeypad = true;
  updateDialActions();
  try {
    await dial(number);
  } finally {
    dialingFromKeypad = false;
    updateDialActions();
  }
}

function renderDialer() {
  const value = $("number").value;
  const searching = !DIAL_NUMBER.test(value);
  const query = searching ? contactSearchText(value) : "";
  dialMatches = [];
  if (query) {
    for (const contact of contacts) {
      if (!contact.name.trim() || !contactSearchText(contact.name).includes(query)) continue;
      for (const number of contact.numbers) {
        dialMatches.push({ name: contactName(contact), number, photo: contact.photo });
      }
    }
  }

  const matches = document.createDocumentFragment();
  for (const { name, number, photo } of dialMatches) {
    const item = el("li");
    const button = el("button", "dial-match");
    button.setAttribute("aria-label", `Call ${name} at ${number}`);
    const label = el("span", "dial-match-label");
    label.append(el("span", "contact-name", name), el("span", "dial-match-number", number));
    button.append(avatar(name, photo), label, icon("i-call"));
    button.addEventListener("click", () => placeKeypadCall(number));
    item.append(button);
    matches.append(item);
  }
  $("dial-matches").replaceChildren(matches);
  $("dial-search").classList.toggle("hidden", !searching);
  $("dial-search").scrollTop = 0;
  $("keypad").classList.toggle("hidden", searching);
  const empty = $("dial-search-empty");
  empty.classList.toggle("hidden", !searching || dialMatches.length > 0);
  empty.textContent = contacts.length
    ? "No matching contacts with phone numbers."
    : "Sync your phone contacts in Contacts to search by name.";
  updateDialActions();
}

function focusDialMatch(direction) {
  const buttons = Array.from($("dial-matches").querySelectorAll("button:enabled"));
  if (!buttons.length) return;
  const current = buttons.indexOf(document.activeElement);
  if (direction < 0 && current === 0) $("number").focus();
  else buttons[Math.min(Math.max(current + direction, 0), buttons.length - 1)].focus();
}

// ---------- rendering ----------

function render() {
  if (!state) return;
  const importantOnly = Boolean(state.importantMessageNotifications);
  $("messages-important-only").checked = importantOnly;
  $("important-message-notifications").checked = importantOnly;
  renderPhone();
  renderAudioLine();
  renderCall();
  renderNotice();
}

function phoneDetail(s) {
  switch (s.link) {
    case "connected":
      return s.ownNumber ? formatNumber(s.ownNumber) : "Ready for calls";
    case "connecting":
      return "Connecting over Bluetooth…";
    case "noPhone":
      return "Pair it in System Settings › Bluetooth";
    default: {
      if (!s.retryAtMs) return "Not connected";
      const seconds = Math.max(0, Math.ceil((s.retryAtMs - Date.now()) / 1000));
      return `Not connected · retrying in ${seconds}s`;
    }
  }
}

function renderPhone() {
  const s = state;
  $("phone-name").textContent =
    s.phoneName ?? (s.link === "noPhone" ? "No phone paired" : "Looking for your phone…");
  $("phone-detail").textContent = phoneDetail(s);
  $("phone-name").title = [$("phone-name").textContent, phoneDetail(s)].join(" · ");
  $("phone-detail").classList.toggle("hidden", s.link === "connected" && Boolean(s.indicators));

  const pill = $("connect-button");
  pill.dataset.status = s.link;
  pill.disabled = s.link === "noPhone";
  pill.title = s.link === "connected" || s.link === "connecting" ? "Disconnect" : "Connect";
  $("link-text").textContent = LINK_TEXT[s.link] ?? s.link;

  const indicators = s.indicators;
  $("phone-status").classList.toggle("hidden", !indicators);
  if (indicators) {
    [...$("signal").children].forEach((bar, i) => {
      bar.classList.toggle("on", indicators.service && i < indicators.signal);
    });
    $("service").textContent = indicators.service ? s.operator ?? "" : "No service";
    $("roaming").classList.toggle("hidden", !indicators.roaming);
    const level = $("battery-level");
    const batteryBars = clamp(indicators.battery, 0, 5);
    level.className = `battery-level w${batteryBars}`;
    level.classList.toggle("low", indicators.battery <= 1);
    $("battery-pct").textContent = `${batteryBars * 20}%`;
    $("phone-status").title = `Signal ${indicators.signal}/5 · battery about ${indicators.battery * 20}%`;
  }

  const connected = s.link === "connected";
  updateDialActions();
  $("redial").disabled = !connected;
  $("test-audio").disabled = !connected;
  if (connected !== buttonsConnected) {
    buttonsConnected = connected;
    document.querySelectorAll(".call-back").forEach((button) => {
      button.disabled = !connected;
    });
  }
}

function renderNotice() {
  $("audio-notice").classList.toggle("hidden", state.callAudio.enabled);
}

/** One line about call audio, for the phone card and the call screen. */
function audioSummary() {
  const audio = state.callAudio;
  if (!audio.enabled) return { text: "Audio stays on your phone. Turn on Mac call audio in Settings.", active: false };
  const status = audio.state;
  switch (status.kind) {
    case "connecting":
      return { text: status.step, active: true };
    case "ready":
      return { text: `Mac audio is ready over ${status.via}; it starts when the call connects.`, active: true };
    case "live":
      return { text: `Talking through this Mac, over ${status.via}.`, active: true };
    case "failed":
      return { text: status.message, active: false, problem: true };
    default: {
      const how = CONNECTION_LABELS[audioOptions?.settings.connectionMode];
      return {
        text: how
          ? `Mac audio turns on when you call or answer from this Mac (${how}).`
          : "Mac audio turns on when you call or answer from this Mac.",
        active: false,
      };
    }
  }
}

function renderAudioLine() {
  const line = $("audio-line");
  line.classList.toggle("hidden", !state.callAudio.enabled);
  if (!state.callAudio.enabled) return;
  const summary = audioSummary();
  const warning = state.callAudio.warning;
  const detail = warning ? `${summary.text} ${warning}` : summary.text;
  line.title = detail;
  $("audio-line-text").textContent = summary.problem || warning || summary.active
    ? detail : "Mac audio for calls made or answered here";
  line.classList.toggle("problem", Boolean(summary.problem || warning));
  line.classList.toggle("live", state.callAudio.state.kind === "live");
  const toggle = $("audio-line-toggle");
  const running = audioRunning();
  toggle.classList.toggle("hidden", !state.call && !running);
  toggle.textContent = running ? "Stop" : "Use Mac Audio";
}

function callStatusText(call) {
  if (call.onHold) return "On hold";
  switch (call.phase) {
    case "ringing":
      return "Incoming call";
    case "dialing":
      return "Calling…";
    case "alerting":
      return "Ringing…";
    default:
      return call.answeredAtMs ? formatDuration(Date.now() - call.answeredAtMs) : "Connected";
  }
}

function renderCall() {
  const call = state.call;
  $("call-screen").classList.toggle("hidden", !call);
  document.querySelector(".app-shell").inert = Boolean(call);
  if (call) document.querySelector("dialog[open]")?.close();
  if (!call) {
    dtmfOpen = false;
    dtmfSent = "";
    return;
  }

  const number = call.number ? formatNumber(call.number) : "";
  $("caller-name").textContent = call.name || number || "Unknown number";
  $("caller-number").textContent = call.name ? number : "";
  $("call-screen").dataset.color = call.name ? colorIndex(call.name) : "";
  setContactAvatar($("caller-avatar"), call.name, call.photo, "i-call");
  $("call-status").textContent = callStatusText(call);

  const ringing = call.phase === "ringing";
  const active = call.phase === "active";
  $("incoming-buttons").classList.toggle("hidden", !ringing);
  $("active-buttons").classList.toggle("hidden", ringing);
  $("call-tools").classList.toggle("hidden", ringing);
  $("tool-keypad").disabled = !active;
  $("tool-keypad").classList.toggle("on", dtmfOpen);
  $("tool-hold").disabled = !active;
  $("tool-hold").classList.toggle("on", Boolean(call.onHold));
  $("tool-hold-label").textContent = call.onHold ? "Resume" : "Hold";
  const showDtmf = dtmfOpen && active;
  $("dtmf").classList.toggle("hidden", !showDtmf);
  $("call-screen").classList.toggle("dtmf-open", showDtmf);
  $("dtmf-display").textContent = dtmfSent;

  const waiting = state.waiting;
  $("waiting").classList.toggle("hidden", !waiting);
  if (waiting) {
    $("waiting-number").textContent = waiting.name || formatNumber(waiting.number) || "Unknown number";
  }

  const macMicMuted = Boolean(state.callAudio.macMicMuted);
  const muteBtn = $("tool-mute");
  muteBtn.disabled = !state.callAudio.enabled;
  muteBtn.classList.toggle("on", macMicMuted);
  $("tool-mute-icon").setAttribute("href", macMicMuted ? "#i-mic-off" : "#i-mic");
  $("tool-mute-label").textContent = macMicMuted ? "Muted" : "Mute";

  const macAudio = $("tool-mac-audio");
  const running = audioRunning();
  macAudio.disabled = !state.callAudio.enabled;
  macAudio.classList.toggle("on", running);
  $("tool-mac-audio-label").textContent = running ? "Mac Audio" : "Phone Audio";
  const summary = audioSummary();
  const warning = state.callAudio.warning;
  $("call-hint").textContent = macMicMuted
    ? "Mac microphone is muted."
    : (warning ? `${summary.text} ${warning}` : summary.text);

  const pill = $("call-top-pill");
  const audioKind = state.callAudio.state.kind;
  pill.classList.toggle("live", audioKind === "live");
  pill.classList.toggle("problem", Boolean(warning || audioKind === "failed"));
  $("call-badge-text").textContent = audioKind === "live"
    ? `Mac Audio · ${state.callAudio.state.via}`
    : audioKind === "ready"
      ? `Mac Audio Ready · ${state.callAudio.state.via}`
      : state.callAudio.enabled
        ? "Cellular Call"
        : "On Phone";
}

function audioRunning() {
  return ["connecting", "ready", "live"].includes(state?.callAudio.state.kind);
}

function outcomeText(record) {
  switch (record.outcome) {
    case "answered": {
      const way = record.direction === "outgoing" ? "Outgoing" : "Incoming";
      return `${way} · ${formatDuration(record.durationSecs * 1000)}`;
    }
    case "missed":
      return "Missed";
    case "declined":
      return "Declined";
    default:
      return "No answer";
  }
}

// The list and the detail pane navigate independently, like a Mac split view.
function showPane(name) {
  activeTab = name;
  document.querySelectorAll(".tab-panel").forEach((panel) => {
    panel.classList.toggle("active", panel.id === `tab-${name}`);
  });
  for (const button of document.querySelectorAll("button[data-tab=keypad], button[data-tab=log]")) {
    button.setAttribute("aria-pressed", String(button.dataset.tab === name));
  }
  if (name !== "details") {
    selection = null;
    document.querySelector(".person-row.selected")?.classList.remove("selected");
  }
  document.querySelectorAll(".favorite").forEach((button) => {
    button.setAttribute("aria-pressed", String(selection === button.dataset.number));
  });
  if (name === "log") $("log").scrollTop = $("log").scrollHeight;
  if (name === "keypad") $("number").focus();
}

function showList(name) {
  activeList = name;
  document.querySelectorAll(".tabs button").forEach((button) => {
    button.setAttribute("aria-pressed", String(button.dataset.tab === name));
  });
  $("contact-search").value = "";
  $("contact-search").setAttribute("aria-label", name === "messages" ? "Search messages" : "Search calls and contacts");
  if (name === "messages") {
    showPane("conversation");
    renderConversation(true);
    void refreshMessages();
  } else if (activeTab === "conversation") showPane("keypad");
  renderLists();
}

function renderLists() {
  const search = $("contact-search").value.trim();
  const messaging = activeList === "messages";
  $("tab-messages").classList.toggle("hidden", !messaging);
  if (messaging) renderMessageThreads();
  const callsVisible = !messaging && (activeList === "recents" || Boolean(search));
  const contactsVisible = !messaging && (activeList === "contacts" || Boolean(search));
  $("tab-recents").classList.toggle("hidden", !callsVisible);
  $("tab-contacts").classList.toggle("hidden", !contactsVisible);
  $("favorite-section").classList.toggle("hidden", Boolean(search));
  if (callsVisible) renderHistory();
  if (contactsVisible) renderContacts();
  document.querySelector(".lists").scrollTop = 0;
}

function searchMatcher(text = $("contact-search").value) {
  const query = text.trim().toLocaleLowerCase();
  if (!query) return () => true;
  const nameQuery = contactSearchText(query);
  const digits = /^[+\d\s().-]+$/.test(query) ? query.replace(/\D/g, "") : "";
  return (name, numbers, emails = []) => contactSearchText(name).includes(nameQuery)
    || emails.some((email) => email.toLocaleLowerCase().includes(query))
    || numbers.some((number) => number.includes(query) || (digits && number.replace(/\D/g, "").includes(digits)));
}

function colorIndex(name) {
  let hash = 0;
  for (const letter of name) hash = (hash * 31 + letter.codePointAt(0)) >>> 0;
  return String(hash % 6);
}

function avatar(name, photo) {
  const tile = el("span", "avatar");
  tile.setAttribute("aria-hidden", "true");
  if (name) tile.dataset.color = colorIndex(name);
  setContactAvatar(tile, name, photo, "i-person");
  return tile;
}

function action(label, glyph, handler) {
  const button = el("button", "circle");
  button.setAttribute("aria-label", label);
  button.title = label;
  button.append(icon(glyph));
  button.addEventListener("click", handler);
  return button;
}

function callButton(number, name) {
  const button = action(name ? `Call ${name} at ${number}` : `Call ${number}`, "i-call", () => dial(number));
  button.classList.add("call-back");
  button.disabled = state?.link !== "connected";
  return button;
}

function personRow(person, record) {
  const { name, numbers, emails } = person;
  const number = numbers[0];
  const label = name || formatNumber(number) || (record ? "Unknown number" : "Unnamed contact");
  const item = el("li", "person-row");
  item.classList.toggle("missed", record?.outcome === "missed");
  item.classList.toggle("selected", selection === (record ?? person));
  const open = el("button", "person");
  open.title = label;
  const who = el("span", "who");
  const meta = el("span", "meta");
  if (record) {
    meta.append(icon(record.direction === "outgoing" ? "i-outgoing" : record.outcome === "missed" ? "i-missed" : "i-incoming"), outcomeText(record));
  } else {
    meta.textContent = numbers.length > 1 ? `${numbers.length} phone numbers` : number || emails[0] || "";
  }
  who.append(el("span", "label", label), meta);
  open.append(avatar(name, person.photo), who);
  if (record) open.append(el("span", "when", formatWhen(record.startedAtMs)));
  open.addEventListener("click", () => {
    document.querySelector(".person-row.selected")?.classList.remove("selected");
    item.classList.add("selected");
    selection = record ?? person;
    showProfile(person, record);
  });
  item.append(open);
  if (numbers.length === 1) item.append(callButton(number, name));
  return item;
}

function historyPerson(record) {
  return { name: record.name, photo: record.photo, numbers: record.number ? [record.number] : [], emails: [] };
}

function renderHistory() {
  const missed = historyFilter === "missed";
  const matchesSearch = searchMatcher();
  const visible = history.filter((record) => (!missed || record.outcome === "missed")
    && matchesSearch(record.name || "Unknown number", record.number ? [record.number] : []));
  $("history").replaceChildren(...visible.map((record) => personRow(historyPerson(record), record)));
  const searching = Boolean($("contact-search").value.trim());
  $("history-title").textContent = missed ? "Missed" : "Recents";
  $("history-empty").classList.toggle("hidden", visible.length > 0);
  $("history-empty").classList.toggle("compact", searching || favorites.length > 0);
  $("history-empty-title").textContent = searching ? "No matching calls" : missed ? "No Missed Calls" : "No Recent Calls";
  $("history-empty-hint").classList.toggle("hidden", searching || missed);
  $("clear-history").classList.toggle("hidden", !history.length || searching || missed);
  $("filter").setAttribute("aria-pressed", String(missed));
  $("filter").title = missed ? "Show all calls" : "Show missed calls";
}

// Keep just the explicitly starred numbers on this Mac. Resolve names from current data.
function loadFavorites() {
  try {
    const saved = JSON.parse(localStorage.getItem("favoriteNumbers"));
    if (Array.isArray(saved)) return saved.filter((entry) => typeof entry === "string" && entry);
  } catch (error) {
    console.warn("Couldn't read favorites", error);
  }
  return [];
}

// Resolve the saved number against the latest phonebook without storing photos twice.
function favoriteContact(number) {
  const contact = findContactByNumber(contacts, number);
  const record = history.find((entry) => entry.number === number && entry.name);
  const name = contact?.name.trim() || record?.name?.trim();
  return { name, photo: contact ? contact.photo : record?.photo, number };
}

function favoriteCaption(person, people) {
  const { name, number } = person;
  if (!name || people.some((other) => other !== person && other.name === name)) {
    const digits = number.replace(/\D/g, "");
    return digits.length > 6 ? `…${digits.slice(-4)}` : formatNumber(number);
  }
  const [first, last] = name.split(/\s+/);
  const shared = people.some((other) => other !== person && other.name?.split(/\s+/)[0] === first);
  return shared && last ? `${first} ${Array.from(last)[0]}.` : first;
}

function updateFavoriteArrows() {
  const list = $("favorites");
  const limit = list.scrollWidth - list.clientWidth;
  $("favorite-pages").classList.toggle("hidden", limit <= 1);
  $("favorites-prev").disabled = list.scrollLeft <= 1;
  $("favorites-next").disabled = list.scrollLeft >= limit - 1;
}

function pageFavorites(direction) {
  const list = $("favorites");
  list.scrollBy({ left: direction * list.clientWidth });
}

function renderFavorites() {
  const people = favorites.map(favoriteContact);
  const list = $("favorites");
  list.classList.toggle("compact", people.length > 4);
  $("edit-favorites").textContent = people.length ? "Edit" : "Add Favorites";
  $("edit-favorites").setAttribute("aria-label", people.length ? "Edit Favorites" : "Add Favorites");
  $("favorites-title").classList.toggle("hidden", !people.length);
  $("history-empty").classList.toggle("compact", Boolean($("contact-search").value.trim() || people.length));
  list.replaceChildren(...people.map((person) => {
    const { name, photo, number } = person;
    const item = el("li");
    const button = el("button", "favorite");
    button.dataset.number = number;
    button.title = name ? `${name} · ${number}` : formatNumber(number);
    button.setAttribute("aria-label", `Show ${button.title}`);
    button.setAttribute("aria-pressed", String(selection === number));
    const tile = el("span", "poster");
    if (name) tile.dataset.color = colorIndex(name);
    setContactAvatar(tile, name, photo, "i-person");
    button.append(tile, el("span", "caption", favoriteCaption(person, people)));
    button.addEventListener("click", () => {
      document.querySelector(".person-row.selected")?.classList.remove("selected");
      selection = number;
      showProfile({ name, photo, numbers: [number], emails: [] });
    });
    item.append(button, callButton(number, name));
    return item;
  }));
  updateFavoriteArrows();
}

function toggleFavorite(number) {
  const adding = !favorites.includes(number);
  const next = adding ? [...favorites, number] : favorites.filter((value) => value !== number);
  try {
    localStorage.setItem("favoriteNumbers", JSON.stringify(next));
  } catch {
    const message = "Couldn’t save favorites on this Mac.";
    if ($("favorite-editor").open) $("favorite-message").textContent = message;
    else toast(message);
    return;
  }
  favorites = next;
  renderFavorites();
  if (adding) $("favorites").scrollLeft = $("favorites").scrollWidth;
  for (const star of document.querySelectorAll("#tab-details .star")) {
    if (star.dataset.number === number) updateStar(star, number);
  }
}

function updateStar(button, number) {
  const starred = favorites.includes(number);
  button.setAttribute("aria-pressed", String(starred));
  button.title = starred ? "Remove from Favorites" : "Add to Favorites";
  button.setAttribute("aria-label", button.title);
}

function favoriteButton(number) {
  const button = action("Favorite", "i-star", () => toggleFavorite(number));
  button.dataset.number = number;
  button.classList.add("star");
  updateStar(button, number);
  return button;
}

// Keep the order stable while editing so successive clicks target the intended numbers.
function openFavoriteEditor() {
  const choices = new Map();
  for (const number of favorites) choices.set(number, favoriteContact(number));
  for (const contact of contacts) {
    for (const number of contact.numbers) {
      if (number && !choices.has(number)) choices.set(number, contact);
    }
  }
  for (const record of history) {
    if (record.number && !choices.has(record.number)) choices.set(record.number, record);
  }

  const input = $("favorite-search");
  const results = $("favorite-results");
  const message = $("favorite-message");
  // Decode photos in small batches, even for phonebooks with thousands of entries.
  let matches = [];
  let offset = 0;
  function appendPage() {
    const page = matches.slice(offset, offset + 40);
    offset += page.length;
    const fragment = document.createDocumentFragment();
    for (const [number, { name, photo }] of page) {
      const item = el("li");
      const button = el("button", "favorite-choice");
      button.type = "button";
      const who = el("span", "who");
      who.append(el("span", "label", name || formatNumber(number)));
      if (name) who.append(el("span", "meta", number));
      button.append(avatar(name, photo), who, icon("i-star"));
      button.setAttribute("aria-pressed", String(favorites.includes(number)));
      button.addEventListener("click", () => {
        toggleFavorite(number);
        button.setAttribute("aria-pressed", String(favorites.includes(number)));
      });
      item.append(button);
      fragment.append(item);
    }
    results.append(fragment);
  }
  function search() {
    const accepts = searchMatcher(input.value);
    matches = [...choices].filter(([number, person]) => accepts(person.name || "", [number], person.emails));
    offset = 0;
    results.replaceChildren();
    results.scrollTop = 0;
    appendPage();
    message.textContent = matches.length ? "" : choices.size
      ? "No matching names or numbers."
      : "Sync contacts or make a call to add your first favorite.";
  }
  input.value = "";
  input.oninput = search;
  results.onscroll = () => {
    if (offset < matches.length && results.scrollTop + results.clientHeight >= results.scrollHeight - 200) {
      appendPage();
    }
  };
  search();
  $("favorite-editor").showModal();
  $("favorite-editor").addEventListener("close", () => {
    input.oninput = null;
    results.onscroll = null;
    results.replaceChildren();
  }, { once: true });
}

function infoRow(title, value) {
  const row = el("div", "info-row");
  const label = el("div");
  label.append(el("span", "", title), el("strong", "", value));
  row.append(label);
  return row;
}

function showProfile(person, record) {
  showPane("details");
  const number = person.numbers[0];
  const contact = selection === person ? person : findContactByNumber(contacts, number, person.name || "");
  const name = person.name || contact?.name;
  const panel = $("tab-details");
  panel.dataset.color = name ? colorIndex(name) : "";
  const title = name || formatNumber(number) || (record ? "Unknown number" : "Unnamed contact");
  const actions = el("div", "profile-actions");
  if (number) {
    actions.append(callButton(number, name), messageButton(number), action("Open in Keypad", "i-dialpad", () => {
      $("number").value = number;
      renderDialer();
      showPane("keypad");
    }), action("Copy number", "i-copy", async () => {
      try {
        await navigator.clipboard.writeText(number);
        toast("Number copied");
      } catch {
        toast("Select the number and press ⌘C to copy.");
      }
    }), favoriteButton(number));
  }
  $("profile").replaceChildren(avatar(name, person.photo), el("h1", "", title), actions);
  const info = $("profile-info");
  info.replaceChildren();
  if (record) {
    const date = new Date(record.startedAtMs).toLocaleString([], { dateStyle: "medium", timeStyle: "short" });
    info.append(infoRow(date, outcomeText(record)));
  }
  for (const value of new Set([...person.numbers, ...(contact?.numbers ?? [])])) {
    const row = infoRow("phone", value);
    if (value !== number) row.append(callButton(value, name), messageButton(value), favoriteButton(value));
    info.append(row);
  }
  for (const email of contact?.emails ?? person.emails) info.append(infoRow("email", email));
  panel.scrollTop = 0;
}

const contactOrder = new Intl.Collator(undefined, { sensitivity: "base", numeric: true });

function contactName(contact) {
  return contact.name.trim() || "Unnamed contact";
}

function contactSearchText(text) {
  return text.trim().toLocaleLowerCase().normalize("NFD")
    .replace(/(\p{Script=Latin})\p{Mark}+/gu, "$1")
    .replace(/[‘’]/g, "'")
    .replace(/\s+/g, " ");
}

function displayContacts(imported, status) {
  contacts = imported.sort((left, right) => contactOrder.compare(contactName(left), contactName(right)));
  $("contacts-status").textContent = status;
  if (selection?.numbers) {
    const updated = contacts.find((contact) => contact.name === selection.name
      && contact.numbers.some((number) => selection.numbers.includes(number)));
    if (updated) {
      selection = updated;
      showProfile(updated);
    } else showPane("keypad");
  } else if (selection?.startedAtMs != null && activeTab === "details") {
    showProfile(historyPerson(selection), selection);
  }
  if (activeList === "contacts" || $("contact-search").value.trim()) renderContacts();
  if (activeList === "messages") {
    renderMessageThreads();
    renderConversation();
    if ($("sms-picker").open) renderRecipientChoices();
  }
  renderFavorites();
  renderDialer();
}

async function loadContacts() {
  const status = $("contacts-status");
  try {
    const saved = await invoke("get_contacts");
    displayContacts(saved, saved.length
      ? `${contactCount(saved.length)} saved on this Mac.`
      : "Connect your Android phone over USB or wireless debugging to sync.");
  } catch (error) {
    status.textContent = String(error);
    status.classList.add("problem");
    renderContacts();
  } finally {
    $("sync-contacts").disabled = false;
  }
}

function contactCount(count) {
  return `${count.toLocaleString()} ${count === 1 ? "contact" : "contacts"}`;
}

async function syncContacts() {
  const button = $("sync-contacts");
  const status = $("contacts-status");
  button.disabled = true;
  status.classList.remove("problem");
  status.textContent = "Syncing contacts from your phone…";
  try {
    const imported = await invoke("sync_contacts");
    displayContacts(imported, `${contactCount(imported.length)} synced.`);
  } catch (error) {
    status.textContent = String(error);
    status.classList.add("problem");
  } finally {
    button.disabled = false;
  }
}

function renderContacts() {
  const matchesSearch = searchMatcher();
  const visible = contacts.filter((contact) =>
    matchesSearch(contactName(contact), contact.numbers, contact.emails));
  $("contacts").replaceChildren(...visible.map((contact) => personRow(contact)));
  const empty = $("contacts-empty");
  empty.classList.toggle("hidden", visible.length > 0);
  empty.textContent = contacts.length ? "No matching contacts." : "No contacts to show.";
}

function appendLog(line) {
  const list = $("log");
  const atBottom = list.scrollTop + list.clientHeight >= list.scrollHeight - 24;
  const item = el("li", line.level);
  const time = new Date(line.atMs).toLocaleTimeString([], { hour12: false });
  item.append(el("time", "", time), el("span", "", line.message));
  list.append(item);
  while (list.children.length > MAX_LOG_LINES) list.firstElementChild.remove();
  if (atBottom) list.scrollTop = list.scrollHeight;
}

function renderPhoneSelect() {
  const select = $("phone-select");
  const phones = state?.phones ?? [];
  const options = phones.map((phone) => {
    const option = el("option", "", phone.handsFreeGateway ? phone.name : `${phone.name} (calls not offered)`);
    option.value = phone.address;
    option.selected = phone.address === state.phoneAddress;
    return option;
  });
  if (!options.length) {
    const none = el("option", "", "No paired phones");
    none.disabled = true;
    options.push(none);
  }
  select.replaceChildren(...options);
  select.disabled = !phones.length;
}

// ---------- settings ----------

async function openSettings() {
  renderPhoneSelect();
  $("auto-connect").checked = state?.autoConnect ?? true;
  $("important-message-notifications").checked = state?.importantMessageNotifications ?? false;
  $("audio-result").classList.add("hidden");
  $("settings").showModal();
  await loadAudioOptions();
}

async function loadAudioOptions() {
  const options = await run("get_audio_options");
  if (!options) return;
  audioOptions = options;
  renderAudioSettings();
  if (state) render();
}

/** "System default" first; a saved device that's unplugged stays listed so it isn't silently lost. */
function deviceOptions(devices, selected) {
  const choices = [el("option", "", "System default")];
  choices[0].value = "";
  for (const device of devices) {
    const option = el("option", "", device.name);
    option.value = device.id;
    choices.push(option);
  }
  if (selected && !devices.some((device) => device.id === selected)) {
    const missing = el("option", "", "Saved device (not connected)");
    missing.value = selected;
    choices.push(missing);
  }
  for (const option of choices) option.selected = option.value === (selected ?? "");
  return choices;
}

function renderAudioSettings() {
  if (!audioOptions) return;
  const { settings, adbPath, microphones, speakers } = audioOptions;
  $("call-audio").checked = settings.enabled;
  $("call-audio-fields").classList.toggle("disabled", !settings.enabled);
  $("connection-mode").value = settings.connectionMode;
  $("address-field").classList.toggle("hidden", settings.connectionMode !== "address");
  if (document.activeElement !== $("custom-address")) {
    $("custom-address").value = settings.customAddress ?? "";
  }
  let help = CONNECTION_HELP[settings.connectionMode] ?? "";
  if (settings.wifiAddress && ["wifi", "automatic"].includes(settings.connectionMode)) {
    help += ` Saved phone address: ${settings.wifiAddress}.`;
  }
  $("connection-help").textContent = help;
  $("microphone").replaceChildren(...deviceOptions(microphones, settings.microphone));
  $("speaker").replaceChildren(...deviceOptions(speakers, settings.speaker));
  $("mute-phone-mic").checked = settings.mutePhoneMic;
  $("adb-status").textContent = adbPath
    ? `Works with Android 13 or later, with USB debugging on. adb: ${adbPath}`
    : "adb isn't installed on this Mac. Install it with: brew install android-platform-tools";
  for (const id of ["set-up-wireless", "check-phone", "restart-adb"]) $(id).disabled = !adbPath;
}

function chosenAudioSettings() {
  return {
    enabled: $("call-audio").checked,
    connectionMode: $("connection-mode").value,
    customAddress: $("custom-address").value.trim() || null,
    wifiAddress: audioOptions?.settings.wifiAddress ?? null,
    microphone: $("microphone").value || null,
    speaker: $("speaker").value || null,
    mutePhoneMic: $("mute-phone-mic").checked,
  };
}

async function saveAudioSettings() {
  try {
    await invoke("save_audio_settings", { settings: chosenAudioSettings() });
  } catch (error) {
    console.error("save_audio_settings failed", error);
    toast(String(error));
  }
  // Reload either way: shows the saved (normalised) values, or puts back the old ones.
  await loadAudioOptions();
}

/** Runs a call-audio action and shows its answer under the buttons. */
async function runAudioAction(command, button) {
  const result = $("audio-result");
  button.disabled = true;
  result.classList.remove("hidden", "problem");
  result.textContent = "Working…";
  try {
    result.textContent = await invoke(command);
  } catch (error) {
    console.error(`${command} failed`, error);
    result.textContent = String(error);
    result.classList.add("problem");
  } finally {
    button.disabled = false;
  }
  if (command === "set_up_wireless") await loadAudioOptions();
}

async function copyLog() {
  const text = [...$("log").children]
    .map((line) => line.textContent.replace(/^(\S+)/, "$1 "))
    .join("\n");
  try {
    await navigator.clipboard.writeText(text);
    toast("Log copied");
  } catch (error) {
    console.error("clipboard write failed", error);
    toast("Couldn't copy the log; select it and press ⌘C instead.");
  }
}

// ---------- wiring ----------

function wireEvents() {
  wireMessages();
  document.querySelectorAll(".tabs button").forEach((button) => {
    button.addEventListener("click", () => showList(button.dataset.tab));
  });
  $("edit-favorites").addEventListener("click", openFavoriteEditor);
  $("favorites-prev").addEventListener("click", () => pageFavorites(-1));
  $("favorites-next").addEventListener("click", () => pageFavorites(1));
  $("favorites").addEventListener("scroll", updateFavoriteArrows);
  new ResizeObserver(updateFavoriteArrows).observe($("favorites"));
  $("show-keypad").addEventListener("click", () => showPane("keypad"));
  document.querySelector("[data-tab=log]").addEventListener("click", () =>
    showPane(activeTab === "log" ? "keypad" : "log"));
  $("filter").addEventListener("click", () => {
    historyFilter = historyFilter === "missed" ? "all" : "missed";
    renderHistory();
  });

  $("number").addEventListener("input", (event) => {
    const input = event.target;
    if (DIAL_NUMBER.test(input.value) && input.value.length > MAX_DIAL_INPUT_LENGTH) {
      input.value = input.value.slice(0, MAX_DIAL_INPUT_LENGTH);
    }
    renderDialer();
  });
  $("backspace").addEventListener("click", backspace);
  $("call-button").addEventListener("click", dialFromInput);
  $("redial").addEventListener("click", () => run("redial"));

  $("connect-button").addEventListener("click", () => {
    const linked = state?.link === "connected" || state?.link === "connecting";
    run(linked ? "disconnect" : "connect");
  });

  $("answer-button").addEventListener("click", () => run("answer"));
  $("decline-button").addEventListener("click", () => run("decline"));
  $("hangup-button").addEventListener("click", () => run("hang_up"));
  $("tool-hold").addEventListener("click", () => run("swap_calls"));
  $("tool-mute").addEventListener("click", () => run("set_mac_mic_muted", { muted: !state?.callAudio?.macMicMuted }));
  const toggleMacAudio = () => run(audioRunning() ? "stop_call_audio" : "start_call_audio");
  $("tool-mac-audio").addEventListener("click", toggleMacAudio);
  $("audio-line-toggle").addEventListener("click", toggleMacAudio);
  $("tool-keypad").addEventListener("click", () => {
    dtmfOpen = !dtmfOpen;
    renderCall();
  });
  $("waiting-decline").addEventListener("click", () => run("decline_waiting"));
  $("waiting-swap").addEventListener("click", () => run("swap_calls"));
  $("waiting-end").addEventListener("click", () => run("end_and_accept_waiting"));

  $("open-audio-settings").addEventListener("click", openSettings);
  $("sync-contacts").addEventListener("click", syncContacts);
  $("contact-search").addEventListener("input", renderLists);

  $("clear-history").addEventListener("click", async () => {
    const button = $("clear-history");
    if (!clearArmed) {
      button.textContent = "Clear All Calls?";
      clearArmed = setTimeout(() => {
        clearArmed = null;
        button.textContent = "Clear";
      }, 3000);
      return;
    }
    clearTimeout(clearArmed);
    clearArmed = null;
    button.textContent = "Clear";
    await run("clear_history");
  });

  $("test-audio").addEventListener("click", () => run("test_mac_audio"));
  $("copy-log").addEventListener("click", copyLog);

  $("settings-button").addEventListener("click", openSettings);
  for (const id of ["call-audio", "connection-mode", "custom-address", "microphone", "speaker", "mute-phone-mic"]) {
    $(id).addEventListener("change", saveAudioSettings);
  }
  $("set-up-wireless").addEventListener("click", (event) => runAudioAction("set_up_wireless", event.currentTarget));
  $("check-phone").addEventListener("click", (event) => runAudioAction("check_phone", event.currentTarget));
  $("restart-adb").addEventListener("click", (event) => runAudioAction("restart_adb", event.currentTarget));
  $("phone-select").addEventListener("change", (event) => {
    run("select_phone", { address: event.target.value });
  });
  $("auto-connect").addEventListener("change", (event) => {
    run("set_auto_connect", { enabled: event.target.checked });
  });
  for (const id of ["messages-important-only", "important-message-notifications"]) {
    $(id).addEventListener("change", (event) => {
      run("set_important_message_notifications", { enabled: event.target.checked });
    });
  }
  $("refresh-phones").addEventListener("click", async () => {
    const phones = await run("refresh_phones");
    if (phones && state) {
      state.phones = phones;
      renderPhoneSelect();
    }
  });

  document.addEventListener("keydown", onKeyDown);
}

function onKeyDown(event) {
  if (event.isComposing || event.ctrlKey || event.altKey || document.querySelector("dialog[open]")) return;
  if (event.metaKey) {
    if (state?.call) return;
    if (event.key === "f") {
      $("contact-search").focus();
      $("contact-search").select();
    } else if (event.key === "k") showPane("keypad");
    else if (event.key === ",") openSettings();
    else return;
    event.preventDefault();
    return;
  }
  const call = state?.call;
  if (call) {
    if (call.phase === "active" && DTMF_KEY.test(event.key)) {
      event.preventDefault();
      sendDtmf(event.key);
    }
    return;
  }
  const focus = document.activeElement;
  if (focus === $("contact-search")) return;
  if (event.key === "Escape" && activeTab !== "keypad") {
    showPane("keypad");
    return;
  }
  if (activeTab !== "keypad") return;
  if (focus instanceof HTMLButtonElement && event.key === "Enter") return;
  if (focus === $("number")) {
    if (event.key === "Enter") {
      event.preventDefault();
      dialFromInput();
    } else if (event.key === "ArrowDown" && dialMatches.length) {
      event.preventDefault();
      focusDialMatch(1);
    }
    return;
  }
  if ($("dial-matches").contains(focus)) {
    if (event.key === "ArrowDown" || event.key === "ArrowUp") {
      event.preventDefault();
      focusDialMatch(event.key === "ArrowDown" ? 1 : -1);
    }
    return;
  }
  if (DIAL_KEY.test(event.key)) {
    event.preventDefault();
    appendDigit(event.key);
  } else if (event.key === "Backspace") {
    event.preventDefault();
    backspace();
  } else if (event.key === "Enter") {
    event.preventDefault();
    dialFromInput();
  }
}

function tick() {
  if (!state) return;
  if (state.call?.phase === "active" && !state.call.onHold) {
    $("call-status").textContent = callStatusText(state.call);
  }
  if (state.link === "disconnected" && state.retryAtMs) {
    $("phone-detail").textContent = phoneDetail(state);
  }
}

function selectFirstRecent() {
  const first = history[0];
  if (!first) return;
  selection = first;
  showProfile(historyPerson(first), first);
  renderHistory();
  const lists = document.querySelector(".lists");
  if (lists) lists.scrollTop = 0;
  document.querySelector("#history .person-row.selected")?.scrollIntoView({ block: "nearest" });
}

async function init() {
  buildKeypad($("keypad"), appendDigit, { longPressPlus: true });
  buildKeypad($("dtmf-pad"), sendDtmf);
  wireEvents();
  renderDialer();
  void loadContacts();

  // Listen first so nothing is missed, then fill in what happened before the window loaded.
  const earlyLines = [];
  let logReady = false;
  await listen("phone-state", (event) => {
    state = event.payload;
    render();
  });
  await listen("phone-log", (event) => {
    if (logReady) appendLog(event.payload);
    else earlyLines.push(event.payload);
  });
  await listen("history-changed", loadHistory);
  await listen("contacts-changed", () => void loadContacts());
  await listen("messages-changed", () => {
    if (activeList === "messages" || smsLoaded) void refreshMessages({ quiet: true });
  });
  await listen("open-message", (event) => {
    void openMessageThread(event.payload);
  });
  await listen("otp-copied", () => toast("OTP copied to clipboard"));

  const [snapshot, lines] = await Promise.all([run("get_state"), run("get_log")]);
  if (snapshot && !state) {
    state = snapshot;
    render();
  }
  const seen = new Set();
  for (const line of lines ?? []) {
    seen.add(`${line.atMs}|${line.message}`);
    appendLog(line);
  }
  for (const line of earlyLines) {
    if (!seen.has(`${line.atMs}|${line.message}`)) appendLog(line);
  }
  logReady = true;

  await loadHistory();
  if (history.length > 0 && selection == null && activeTab === "keypad" && !$("number").value) {
    selectFirstRecent();
  }
  setInterval(tick, 1000);
  await run("window_ready");
  await loadAudioOptions();
}

init().catch((error) => {
  console.error("PhoneConnect window failed to start", error);
  reportUiError(`init failed: ${error}`);
  toast(`The window failed to start: ${error}`);
});
