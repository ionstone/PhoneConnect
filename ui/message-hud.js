"use strict";

const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;

const $ = (id) => document.getElementById(id);

let current = null;
let dismissTimer = null;
let leaveTimer = null;
let remainingMs = 0;
let startedAt = 0;

function colorIndex(name) {
  let hash = 0;
  for (const letter of name) hash = (hash * 31 + letter.codePointAt(0)) >>> 0;
  return String(hash % 6);
}

function run(command, args) {
  return invoke(command, args).catch((error) => {
    invoke("report_ui_error", { message: `message-hud ${command}: ${error}` }).catch(() => {});
  });
}

function clearDismissTimer() {
  if (dismissTimer) {
    clearTimeout(dismissTimer);
    dismissTimer = null;
  }
  if (leaveTimer) {
    clearTimeout(leaveTimer);
    leaveTimer = null;
  }
}

function dismissWithFade(immediate = false) {
  clearDismissTimer();
  const card = $("msg-card");
  current = null;
  if (immediate) {
    card.classList.remove("entering", "leaving");
    void run("dismiss_message_hud");
    return;
  }
  card.classList.remove("entering");
  card.classList.add("leaving");
  leaveTimer = setTimeout(() => {
    leaveTimer = null;
    card.classList.remove("leaving");
    void run("dismiss_message_hud");
  }, 150);
}

function scheduleDismiss(delayMs) {
  clearDismissTimer();
  remainingMs = delayMs;
  startedAt = Date.now();
  dismissTimer = setTimeout(() => {
    dismissTimer = null;
    dismissWithFade(false);
  }, delayMs);
}

function pauseDismiss() {
  if (!dismissTimer) return;
  const elapsed = Date.now() - startedAt;
  remainingMs = Math.max(1500, remainingMs - elapsed);
  clearDismissTimer();
}

function resumeDismiss() {
  if (current && !dismissTimer && remainingMs > 0) {
    scheduleDismiss(remainingMs);
  }
}

function renderBanner(banner) {
  if (!banner) return;
  if (current && banner.id && current.id === banner.id) return;
  clearDismissTimer();
  current = banner;

  const sender = banner.sender || "New Message";
  $("msg-sender").textContent = sender;
  $("msg-body").textContent = banner.body || "";

  const avatar = $("msg-avatar");
  if (banner.sender) avatar.dataset.color = colorIndex(banner.sender);
  else delete avatar.dataset.color;
  setContactAvatar(avatar, banner.sender || "", banner.photo || null, "i-person");

  const copyBtn = $("msg-copy");
  copyBtn.classList.remove("copied");
  copyBtn.disabled = false;
  $("msg-copy-icon").setAttribute("href", "#i-copy");
  $("msg-copy-label").textContent = "Copy to clipboard";

  const hasOtp = Boolean(banner.otp);
  $("msg-otp-row").classList.toggle("hidden", !hasOtp);
  $("msg-otp-pill").textContent = hasOtp ? banner.otp : "";

  const card = $("msg-card");
  card.classList.remove("entering", "leaving");
  void card.offsetWidth;
  card.classList.add("entering");

  scheduleDismiss(hasOtp ? 10000 : 6500);
}

async function init() {
  const card = $("msg-card");
  const closeBtn = $("msg-close");
  const copyBtn = $("msg-copy");

  card.addEventListener("mouseenter", pauseDismiss);
  card.addEventListener("mouseleave", resumeDismiss);

  for (const button of [closeBtn, copyBtn]) {
    button.addEventListener("mousedown", (event) => event.stopPropagation());
    button.addEventListener("click", (event) => event.stopPropagation());
  }

  closeBtn.addEventListener("click", () => {
    dismissWithFade(false);
  });

  copyBtn.addEventListener("click", async () => {
    const otp = current?.otp;
    if (!otp || copyBtn.disabled) return;
    copyBtn.disabled = true;
    await run("copy_otp", { otp });
    copyBtn.classList.add("copied");
    $("msg-copy-icon").setAttribute("href", "#i-check");
    $("msg-copy-label").textContent = "Copied";
    scheduleDismiss(1100);
  });

  card.addEventListener("click", () => {
    if (!current) return;
    const thread = current.thread ?? null;
    clearDismissTimer();
    current = null;
    void run("open_message_notification", { thread });
  });

  card.addEventListener("keydown", (event) => {
    if (event.key === "Enter" || event.key === " ") {
      event.preventDefault();
      card.click();
    } else if (event.key === "Escape") {
      closeBtn.click();
    }
  });

  await listen("message-banner", (event) => renderBanner(event.payload));
  document.addEventListener("visibilitychange", () => {
    if (!document.hidden) {
      invoke("get_message_banner")
        .then((latest) => {
          if (latest) renderBanner(latest);
        })
        .catch(() => {});
    }
  });
  const initial = await invoke("get_message_banner").catch(() => null);
  if (initial) renderBanner(initial);
}

init().catch((error) => {
  invoke("report_ui_error", { message: `message-hud init: ${error}` }).catch(() => {});
});
