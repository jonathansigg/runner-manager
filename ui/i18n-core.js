"use strict";

// The UI's languages and t(). The texts live in i18n.js: one row per key with all five
// languages, `"key": ["de", "en", "es", "fr", "pt-BR"],` (a Rust test checks every row and
// every t("key") in app.js). `{name}` is a placeholder filled by t(key, { name: ... }).

// code, native name, locale for dates
const LANGS = [
  ["de", "Deutsch", "de-CH"],
  ["en", "English", "en-GB"],
  ["es", "Español", "es-ES"],
  ["fr", "Français", "fr-FR"],
  ["pt-BR", "Português (Brasil)", "pt-BR"],
];

let currentLang = "en";

function langIndex(code) {
  const i = LANGS.findIndex(([c]) => c === code);
  return i < 0 ? 1 : i;
}

function t(key, params) {
  const row = I18N[key];
  let s = row ? row[langIndex(currentLang)] ?? row[1] : key;
  if (params) for (const [k, v] of Object.entries(params)) s = s.split(`{${k}}`).join(String(v));
  return s;
}

const isLang = (code) => LANGS.some(([c]) => c === code);

/** A browser language tag (de-CH, pt-BR, fr) to one of ours; English otherwise. */
function pickLang(tag) {
  const l = String(tag || "").toLowerCase();
  if (l.startsWith("pt")) return "pt-BR";
  const base = l.split("-")[0];
  return isLang(base) ? base : "en";
}

function locale() {
  return LANGS[langIndex(currentLang)][2];
}

/** Static texts in index.html: data-i18n="key" (text) and data-i18n-title / -aria-label. */
function applyI18n(root = document) {
  root.querySelectorAll("[data-i18n]").forEach((el) => (el.textContent = t(el.dataset.i18n)));
  root.querySelectorAll("[data-i18n-title]").forEach((el) => (el.title = t(el.dataset.i18nTitle)));
  root.querySelectorAll("[data-i18n-aria-label]").forEach((el) => el.setAttribute("aria-label", t(el.dataset.i18nAriaLabel)));
  document.documentElement.lang = currentLang;
}
