// The translation layer both windows share: a key in, the selected language out.
//
// A page calls `initI18n(language)` once at startup (the language comes from
// `settings.json`, through `settings.js`) and then asks for text with `t("key")` or,
// for anything countable, `tn("key", count)`. Static markup is translated in place:
// `data-i18n="key"` sets the element's text, `data-i18n-html` its markup (for the
// hints that contain <b>), and `data-i18n-title` / `data-i18n-placeholder` /
// `data-i18n-aria-label` their attributes.
//
// Adding a language is two steps and no code:
//   1. copy `src/locales/en.js` to `src/locales/<id>.js` and translate the values;
//   2. add its id to `LANGUAGES` here and to `LANGUAGES` in
//      `src-tauri/src/app_settings.rs` (that file is the source of truth for
//      `settings.json`, so the backend has to accept the value too).
// `npm run i18n:check` then verifies that every language has every key, the same
// `{placeholders}` and no leftovers - and that the markup and the scripts only use
// keys that exist.

/// Every language the application offers, in the order the picker lists them.
/// `label` is deliberately the language's own name: somebody looking for Russian
/// should recognize "Русский" in a window that is still English.
export const LANGUAGES = [
  { id: "en", label: "English" },
  { id: "ru", label: "Русский" },
];

/// What a fresh install gets, and what an unknown id falls back to.
export const DEFAULT_LANGUAGE = LANGUAGES[0].id;

/// The language every key is guaranteed to exist in; a missing translation falls
/// back to it instead of showing the key.
const FALLBACK_LANGUAGE = DEFAULT_LANGUAGE;

/// `id` -> the dictionary of a language, loaded once per window.
const dictionaries = new Map();
/// Plural forms per language, built on first use (`Intl.PluralRules` is not cheap).
const pluralRules = new Map();

/// The language on screen right now.
let current = DEFAULT_LANGUAGE;
/// Its dictionary, and English behind it.
let messages = {};
let fallbackMessages = null;
/// Guards against two switches in a row (the other window can write the file while
/// this one is still loading): only the newest answer is allowed to paint.
let initSeq = 0;

/// `"ru-RU"`, `"RU"` and `"ru"` are one language; anything unknown is the default.
export function normalizeLanguage(language) {
  const id = String(language ?? "")
    .trim()
    .toLowerCase()
    .split(/[-_]/)[0];
  return LANGUAGES.some((entry) => entry.id === id) ? id : DEFAULT_LANGUAGE;
}

/// The language in use now, e.g. for `toLocaleDateString`.
export function currentLanguage() {
  return current;
}

/// The BCP-47 tag to hand to `Intl` (`toLocaleDateString`, number formatting).
export function locale() {
  return current;
}

/// The name to show for a language id (its own name, never translated).
export function languageLabel(id) {
  return LANGUAGES.find((entry) => entry.id === id)?.label ?? id;
}

async function loadDictionary(id) {
  if (dictionaries.has(id)) return dictionaries.get(id);
  // A separate file per language, imported on demand: a window that never leaves
  // English never reads another dictionary, and a new language is a new file.
  const module = await import(`./locales/${id}.js`);
  const dictionary = module.default ?? {};
  dictionaries.set(id, dictionary);
  return dictionary;
}

/// Switches the window to `language` and repaints everything that is static markup.
///
/// Resolves to the language actually in use (an unknown id lands on the default).
/// A change dispatches `i18n:changed` on `window`, which is what the pages listen to
/// so the text they build in code (status lines, counts, hints) follows too.
export async function initI18n(language) {
  const id = normalizeLanguage(language);
  const mine = ++initSeq;
  const [dictionary, english] = await Promise.all([
    loadDictionary(id),
    id === FALLBACK_LANGUAGE ? null : loadDictionary(FALLBACK_LANGUAGE),
  ]);
  if (mine !== initSeq) return current;

  const changed =
    messages !== dictionary || document.documentElement.dataset.language !== id;

  messages = dictionary;
  fallbackMessages = english ?? dictionary;
  current = id;
  // `<html lang>` is what CSS, spellcheckers and screen readers read.
  document.documentElement.lang = id;
  document.documentElement.dataset.language = id;

  // Nothing to repaint when the language is the one already on screen. This call is
  // not hypothetical: it is what every other settings change does (a colour, the
  // startup switch), and repainting the markup there would reset text the page has
  // painted itself since - a count, a status line - to its markup default.
  if (!changed) return id;

  translateDom(document);
  window.dispatchEvent(new CustomEvent("i18n:changed", { detail: { language: id } }));
  return id;
}

/// Calls `callback(language)` whenever the language changes; returns the unsubscribe.
export function onLanguageChange(callback) {
  const listener = () => callback(current);
  window.addEventListener("i18n:changed", listener);
  return () => window.removeEventListener("i18n:changed", listener);
}

/// One key in the current language. A key that exists nowhere comes back as the key
/// itself - visible on purpose, and it is also how a message the backend wrote
/// (an error string, a device name) passes through unchanged.
export function t(key, params) {
  return formatText(raw(key), params) ?? String(key ?? "");
}

/// Like [`t`], but `null` for a key that does not exist - for the places that want
/// to fall back to a value from Rust (an effect's own label, say).
export function tOptional(key, params) {
  return formatText(raw(key), params);
}

/// A plural key: `{ one: "…", other: "…" }` read with `Intl.PluralRules`, with the
/// count passed to the template as `{n}`.
export function tn(key, count, params) {
  const value = raw(key);
  let form = value;
  if (value && typeof value === "object") {
    let rules = pluralRules.get(current);
    if (!rules) {
      rules = new Intl.PluralRules(current);
      pluralRules.set(current, rules);
    }
    form = value[rules.select(count)] ?? value.other ?? value.many ?? value.one;
  }
  return formatText(form, { ...params, n: count }) ?? String(key ?? "");
}

/// The entry for `key`, in the current language and then in English.
function raw(key) {
  if (!key) return null;
  if (Object.prototype.hasOwnProperty.call(messages, key)) return messages[key];
  if (fallbackMessages && Object.prototype.hasOwnProperty.call(fallbackMessages, key)) {
    return fallbackMessages[key];
  }
  return null;
}

/// A string template with `{name}` placeholders filled in, or `null` when the entry
/// is not a string (a missing key) or is a plural object without a plain form.
function formatText(value, params) {
  const template =
    typeof value === "string"
      ? value
      : value && typeof value === "object"
        ? (value.other ?? value.many ?? value.one)
        : null;
  if (typeof template !== "string") return null;
  if (!params) return template;
  return template.replace(/\{(\w+)\}/g, (match, name) =>
    Object.prototype.hasOwnProperty.call(params, name) ? String(params[name]) : match,
  );
}

/// Attributes the markup can ask for, and where each one goes.
const ATTRIBUTES = [
  ["data-i18n-title", "title"],
  ["data-i18n-placeholder", "placeholder"],
  ["data-i18n-aria-label", "aria-label"],
];

/// Translates every marked element under `root` (the document by default).
///
/// Called by [`initI18n`]; the pages never need it directly. An element may carry
/// `data-i18n-params='{"max":10}'` when its key has `{placeholders}`: markup cannot
/// work the value out, so it is written next to the key.
export function translateDom(root = document) {
  for (const element of root.querySelectorAll("[data-i18n]")) {
    element.textContent = t(element.getAttribute("data-i18n"), markupParams(element));
  }
  // Only for hints that wrap a key binding in <b>: the text comes from the locale
  // file, never from the user.
  for (const element of root.querySelectorAll("[data-i18n-html]")) {
    element.innerHTML = t(
      element.getAttribute("data-i18n-html"),
      markupParams(element),
    );
  }
  for (const [attribute, property] of ATTRIBUTES) {
    for (const element of root.querySelectorAll(`[${attribute}]`)) {
      element.setAttribute(property, t(element.getAttribute(attribute), markupParams(element)));
    }
  }
}

/// The placeholders an element declares, or `undefined` for the usual case.
function markupParams(element) {
  const raw = element.getAttribute("data-i18n-params");
  if (!raw) return undefined;
  try {
    return JSON.parse(raw);
  } catch {
    // A typo in the markup must not blank the element out.
    console.error("i18n: data-i18n-params is not JSON:", raw);
    return undefined;
  }
}
