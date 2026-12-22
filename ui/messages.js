"use strict";

let smsPhone = null;
let smsThreads = new Map();
let smsThread = null; // null is the new-message composer
let smsLoading = false;
let smsSending = false;
let openingRcs = false;
let smsLoaded = false;
const smsDrafts = new Map();
let newRecipient = "";
let followSentNumber = "";

function smsNumber(address) {
  const number = address.replace(/[\s().-]/g, "");
  return /^\+?\d{1,20}$/.test(number) ? number : "";
}

function messageButton(number) {
  const button = action(`Message ${number}`, "i-message", () => {
    showList("messages");
    newMessage(number);
  });
  button.disabled = !smsNumber(number);
  return button;
}

function newMessage(address) {
  // Keep a draft when returning to its recipient. A contact shortcut must
  // never attach a different recipient to an existing draft.
  if (address && smsNumber(address) !== smsNumber(newRecipient)) smsDrafts.delete(null);
  if (address) newRecipient = address;
  selectConversation(null);
  $(address || newRecipient ? "sms-body" : "sms-recipient").focus();
}

function renderRecipientChoices() {
  const query = $("sms-picker-search").value;
  const matches = searchMatcher(query);
  const choices = new Map();
  function add(address, name = "") {
    const number = smsNumber(address || "");
    if (number && !choices.has(number) && matches(name, [address])) choices.set(number, name);
  }
  for (const person of contacts) {
    for (const number of person.numbers) add(number, person.name);
  }
  for (const messages of smsThreads.values()) add(messages[0].address);
  for (const record of history) add(record.number, record.name || "");
  const typed = smsNumber(query);
  if (typed && !choices.has(typed)) choices.set(typed, "");
  const rows = [];
  for (const [number, name] of choices) {
    const item = el("li");
    const button = el("button", "favorite-choice");
    button.type = "button";
    const who = el("span", "who");
    who.append(el("span", "label", name || number), el("span", "meta", name ? number : ""));
    button.append(who);
    button.addEventListener("click", () => {
      $("sms-picker").close();
      if (smsThread !== null) {
        newMessage(number);
      } else {
        followSentNumber = "";
        newRecipient = number;
        $("sms-recipient").value = number;
        updateSendButton();
        $("sms-body").focus();
      }
    });
    item.append(button);
    rows.push(item);
  }
  $("sms-picker-results").replaceChildren(...rows);
  $("sms-picker-empty").classList.toggle("hidden", rows.length > 0);
}

function openRecipientPicker() {
  $("sms-picker-search").value = "";
  renderRecipientChoices();
  $("sms-picker").showModal();
  $("sms-picker-search").focus();
}

function selectConversation(thread) {
  followSentNumber = "";
  smsThread = thread;
  showPane("conversation");
  renderMessageThreads();
  renderConversation(true);
  if (thread !== null && !$("sms-body").disabled) $("sms-body").focus();
}

async function openMessageThread(thread) {
  showList("messages");
  await refreshMessages({ quiet: true });
  if (thread != null && smsThreads.has(thread)) {
    selectConversation(thread);
  }
}

function smsContact(address) {
  return findContactByNumber(contacts, address);
}

function renderMessageThreads() {
  const matches = searchMatcher();
  const query = $("contact-search").value.trim().toLocaleLowerCase();
  const rows = [];
  for (const [thread, messages] of smsThreads) {
    const latest = messages[0];
    const contact = smsContact(latest.address);
    const name = contact?.name || latest.address;
    if (!matches(name, [latest.address]) && !messages.some(msg => msg.body.toLocaleLowerCase().includes(query))) continue;
    const item = el("li", "person-row");
    item.classList.toggle("selected", thread === smsThread && activeTab === "conversation");
    const open = el("button", "person");
    const who = el("span", "who");
    who.append(el("span", "label", name), el("span", "meta", latest.body));
    open.append(avatar(contact?.name, contact?.photo), who, el("time", "when", formatWhen(latest.date)));
    open.addEventListener("click", () => selectConversation(thread));
    item.append(open);
    rows.push(item);
  }
  $("sms-threads").replaceChildren(...rows);
  const empty = $("messages-empty");
  empty.classList.toggle("hidden", rows.length > 0 || !smsLoaded);
  empty.textContent = query ? "No matching messages." : "No recent messages.";
}

function renderConversation(resetScroll = false) {
  const messages = smsThreads.get(smsThread) || [];
  const address = messages[0]?.address || "";
  const composing = smsThread === null;
  const contact = smsContact(address);
  $("sms-title").textContent = composing ? "New Message" : contact?.name || address;
  $("sms-address").textContent = contact?.name ? address : "";
  $("sms-to").classList.toggle("hidden", !composing);
  if ($("sms-recipient").value !== newRecipient) $("sms-recipient").value = newRecipient;
  const history = $("sms-history");
  const atEnd = history.scrollHeight - history.clientHeight - history.scrollTop < 12;
  const bubbles = messages.slice().reverse().map(message => {
    const outgoing = message.kind !== 1;
    const bubble = el("div", outgoing ? "sms-bubble outgoing" : "sms-bubble");
    const time = new Date(message.date).toLocaleString([], { dateStyle: "short", timeStyle: "short" });
    const status = message.kind === 5 ? "Failed · " : [4, 6].includes(message.kind) ? "Pending · " : "";
    bubble.append(el("div", "", message.body), el("time", "", status + time));
    return bubble;
  });
  history.replaceChildren(...bubbles);
  if (resetScroll || atEnd) history.scrollTop = history.scrollHeight;
  const draft = smsDrafts.get(smsThread) || "";
  if ($("sms-body").value !== draft) $("sms-body").value = draft;
  const replyAllowed = composing || Boolean(smsNumber(address));
  $("sms-no-reply").classList.toggle("hidden", replyAllowed);
  $("sms-form").classList.toggle("hidden", !replyAllowed);
  $("choose-recipient").disabled = smsSending;
  $("sms-other-recipient").disabled = smsSending;
  $("sms-body").disabled = !replyAllowed || smsSending;
  $("sms-recipient").disabled = smsSending;
  updateSendButton();
}

function updateSendButton() {
  const address = smsThread === null ? newRecipient : smsThreads.get(smsThread)?.[0].address || "";
  $("open-rcs").disabled = openingRcs || smsSending || (smsThread === null && Boolean(newRecipient.trim()) && !smsNumber(newRecipient));
  $("open-rcs").textContent = openingRcs ? "Opening…" : smsNumber(address) ? "Open RCS chat" : "Choose RCS chat";
  $("sms-send").textContent = smsSending ? "Sending…" : "Send SMS";
  $("sms-send").disabled = smsSending || !smsNumber(address) || !$("sms-body").value.trim();
}

async function refreshMessages({ quiet = false } = {}) {
  if (smsLoading || smsSending) return;
  smsLoading = true;
  $("refresh-messages").disabled = true;
  if (!quiet || !smsLoaded) $("messages-status").textContent = "Reading messages from your phone…";
  try {
    const { phone, messages, mmsAvailable } = await invoke("read_messages");
    if (smsPhone && smsPhone !== phone) {
      smsThread = null;
      smsDrafts.clear();
      followSentNumber = "";
      newRecipient = "";
    }
    smsPhone = phone;
    smsLoaded = true;
    smsThreads = new Map();
    for (const message of messages) {
      if (!smsThreads.has(message.thread)) smsThreads.set(message.thread, []);
      smsThreads.get(message.thread).push(message);
    }
    if (!smsThreads.has(smsThread)) smsThread = null;
    let openedSentThread = false;
    if (followSentNumber && smsThread === null && !smsDrafts.get(null) && activeTab === "conversation") {
      for (const [thread, rows] of smsThreads) {
        if (smsNumber(rows[0].address) === followSentNumber) {
          smsThread = thread;
          newRecipient = "";
          followSentNumber = "";
          openedSentThread = true;
          break;
        }
      }
    }
    renderMessageThreads();
    if (activeTab === "conversation") renderConversation(openedSentThread);
    if ($("sms-picker").open) renderRecipientChoices();
    $("messages-status").textContent = mmsAvailable === false
      ? "Only SMS is available. The phone could not share its multimedia message history."
      : messages.length === 500 ? "Showing the latest 500 messages." : "";
  } catch (error) {
    $("messages-status").textContent = String(error);
  } finally {
    smsLoading = false;
    $("refresh-messages").disabled = false;
  }
}

async function submitSms(event) {
  event.preventDefault();
  if ($("sms-send").disabled) return;
  const thread = smsThread;
  const number = smsNumber(thread === null ? newRecipient : smsThreads.get(thread)[0].address);
  const body = $("sms-body").value;
  smsSending = true;
  renderConversation();
  try {
    await invoke("send_sms", { phone: smsPhone, number, body });
    smsDrafts.delete(thread);
    if (thread === null && smsThread === null && smsNumber(newRecipient) === number) {
      followSentNumber = number;
      newRecipient = "";
    }
    toast("SMS submitted to your phone");
  } catch (error) {
    toast(String(error));
    return;
  } finally {
    smsSending = false;
    renderConversation();
  }
  await refreshMessages();
}

async function openRcsChat() {
  if ($("open-rcs").disabled) return;
  openingRcs = true;
  updateSendButton();
  try {
    const address = smsThread === null ? newRecipient : smsThreads.get(smsThread)?.[0].address || "";
    await invoke("open_rcs_chat", { phone: smsPhone, number: smsNumber(address) || null });
  } catch (error) {
    toast(String(error));
  } finally {
    openingRcs = false;
    updateSendButton();
  }
}

function wireMessages() {
  $("open-rcs").addEventListener("click", openRcsChat);
  $("choose-recipient").addEventListener("click", openRecipientPicker);
  $("sms-other-recipient").addEventListener("click", openRecipientPicker);
  $("sms-picker-close").addEventListener("click", () => $("sms-picker").close());
  $("sms-picker-search").addEventListener("input", renderRecipientChoices);
  $("sms-picker-search").addEventListener("keydown", event => {
    const first = $("sms-picker-results").querySelector("button");
    if (!event.isComposing && first && event.key === "ArrowDown") {
      event.preventDefault();
      first.focus();
    }
  });
  $("refresh-messages").addEventListener("click", refreshMessages);
  $("new-message").addEventListener("click", () => newMessage(""));
  $("sms-recipient").addEventListener("input", event => {
    followSentNumber = "";
    newRecipient = event.target.value;
    updateSendButton();
  });
  $("sms-body").addEventListener("input", event => {
    followSentNumber = "";
    smsDrafts.set(smsThread, event.target.value);
    updateSendButton();
  });
  $("sms-form").addEventListener("submit", submitSms);
  const refreshVisible = () => {
    if (!document.hidden && activeList === "messages") void refreshMessages({ quiet: true });
  };
  document.addEventListener("visibilitychange", refreshVisible);
  window.addEventListener("focus", refreshVisible);
  setInterval(refreshVisible, 10000);
}
