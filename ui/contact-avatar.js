"use strict";

function initials(name) {
  return name.trim().split(/\s+/).slice(0, 2)
    .map((word) => Array.from(word)[0]?.toUpperCase() ?? "").join("");
}

function setContactAvatar(avatar, name, photo, fallbackIcon) {
  const fallback = () => {
    avatar.classList.remove("small-source-photo");
    avatar.replaceChildren(name ? initials(name) : icon(fallbackIcon));
  };
  if (!photo) {
    fallback();
    return;
  }

  const source = `data:image/jpeg;base64,${photo}`;
  if (avatar.firstElementChild?.getAttribute("src") === source) return;
  const image = document.createElement("img");
  image.className = "contact-photo";
  image.alt = "";
  image.draggable = false;
  avatar.classList.remove("small-source-photo");
  image.addEventListener("load", () => {
    if (image.parentElement === avatar) {
      avatar.classList.toggle("small-source-photo", Math.min(image.naturalWidth, image.naturalHeight) < 144);
    }
  });
  image.addEventListener("error", () => {
    if (image.parentElement === avatar) fallback();
  });
  avatar.replaceChildren(image);
  image.src = source;
}

function phoneDigitsParts(raw) {
  const clean = String(raw || "").replace(/[\s().-]/g, "");
  if (!/^\+?\d{1,20}$/.test(clean)) return null;
  let digits = clean.replace(/\D/g, "");
  if (clean.startsWith("00") && digits.length >= 9) digits = digits.slice(2);
  const core = digits.replace(/^0+/, "");
  const tail = core.length >= 10 ? core.slice(-10) : core;
  const prefix = core.length >= 10 ? core.slice(0, -10) : "";
  return { clean, digits, core, tail, prefix };
}

function findContactByNumber(list, address, expectedName = "") {
  const target = phoneDigitsParts(address);
  if (!target || !Array.isArray(list) || !list.length) return null;
  const wantName = expectedName.trim();
  const candidates = wantName
    ? list.filter((person) => person.name?.trim() === wantName)
    : list;

  const pickUnique = (matches) => {
    if (!matches.length) return null;
    const names = new Set(matches.map((p) => p.name?.trim()).filter(Boolean));
    if (names.size > 1) return null;
    return matches.find((p) => p.photo) || matches[0];
  };

  const exact = candidates.filter((person) =>
    person.numbers?.some((value) => phoneDigitsParts(value)?.clean === target.clean)
  );
  const exactHit = pickUnique(exact);
  if (exactHit || exact.length > 0) return exactHit;

  const compat = candidates.filter((person) =>
    person.numbers?.some((value) => {
      const item = phoneDigitsParts(value);
      if (!item) return false;
      if (item.core && item.core === target.core) return true;
      if (item.tail.length >= 10 && target.tail.length >= 10 && item.tail === target.tail) {
        return !item.prefix || !target.prefix || item.prefix === target.prefix;
      }
      return false;
    })
  );
  return pickUnique(compat);
}
