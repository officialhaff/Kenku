// Checks the translation files against each other and against the pages.
//
//   npm run i18n:check
//
// It fails (exit code 1) when a language is missing a key English has, when two
// languages disagree about the `{placeholders}` of a key, when the markup or a script
// asks for a key that does not exist, or when `src/i18n.js` and the locale files
// disagree about which languages exist. Keys nobody uses are reported as a warning -
// they are not wrong, they are usually a rename someone forgot to finish.
//
// Kept deliberately dependency-free: it parses nothing, it imports the dictionaries
// and scans the sources with regular expressions, which is enough because the markup
// and the code only ever name a key as a plain string.

import { readdir, readFile } from "node:fs/promises";
import { fileURLToPath } from "node:url";
import path from "node:path";

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const src = path.join(root, "src");
const locales = path.join(src, "locales");

const { LANGUAGES, DEFAULT_LANGUAGE } = await import(
  new URL("../src/i18n.js", import.meta.url)
);

const problems = [];
const warnings = [];

// --- The dictionaries -------------------------------------------------------
const files = (await readdir(locales)).filter((name) => name.endsWith(".js"));
const dictionaries = new Map();
for (const file of files) {
  const id = file.replace(/\.js$/, "");
  const module = await import(new URL(`../src/locales/${file}`, import.meta.url));
  dictionaries.set(id, module.default ?? {});
}

const known = LANGUAGES.map((language) => language.id);
if (!known.includes(DEFAULT_LANGUAGE)) {
  problems.push(`i18n.js: DEFAULT_LANGUAGE "${DEFAULT_LANGUAGE}" is not in LANGUAGES`);
}
for (const id of known) {
  if (!dictionaries.has(id)) {
    problems.push(`locales/${id}.js is missing (listed in i18n.js LANGUAGES)`);
  }
}
for (const id of dictionaries.keys()) {
  if (!known.includes(id)) {
    problems.push(`locales/${id}.js exists but "${id}" is not in i18n.js LANGUAGES`);
  }
}

/// Every `{name}` a value uses, per plural form.
function placeholders(value) {
  const texts = typeof value === "string" ? [value] : Object.values(value ?? {});
  const names = new Set();
  for (const text of texts) {
    for (const match of String(text).matchAll(/\{(\w+)\}/g)) names.add(match[1]);
  }
  return [...names].sort();
}

const reference = dictionaries.get(DEFAULT_LANGUAGE) ?? {};
const referenceKeys = Object.keys(reference).sort();

for (const [id, dictionary] of dictionaries) {
  if (id === DEFAULT_LANGUAGE) continue;
  for (const key of referenceKeys) {
    if (!(key in dictionary)) problems.push(`${id}: missing key "${key}"`);
  }
  for (const key of Object.keys(dictionary)) {
    if (!(key in reference)) problems.push(`${id}: key "${key}" is not in ${DEFAULT_LANGUAGE}.js`);
  }
  for (const key of referenceKeys) {
    if (!(key in dictionary)) continue;
    const mine = placeholders(dictionary[key]).join(",");
    const theirs = placeholders(reference[key]).join(",");
    if (mine !== theirs) {
      problems.push(`${id}: "${key}" uses {${mine}} where ${DEFAULT_LANGUAGE} uses {${theirs}}`);
    }
    // A language may need more plural categories than English (`few` and `many` are
    // what Russian adds); what it may not do is miss one of English's.
    const forms = (value) =>
      typeof value === "object" ? Object.keys(value).sort() : [];
    const mineForms = forms(dictionary[key]);
    const missing = forms(reference[key]).filter((form) => !mineForms.includes(form));
    if (missing.length > 0) {
      problems.push(
        `${id}: "${key}" is missing the plural form(s) [${missing.join(", ")}] ` +
          `${DEFAULT_LANGUAGE} has`,
      );
    }
    if (typeof dictionary[key] === "object" && !mineForms.includes("other")) {
      problems.push(`${id}: "${key}" has no "other" plural form`);
    }
  }
}

// --- What the pages ask for -------------------------------------------------
/// A string literal that looks like a key: `area.name`, `area.name.part`.
const KEY_LIKE = /^[a-z][a-z0-9]*(\.[\w-]+)+$/;
/// Calls whose first argument is a key and therefore must exist.
const KEY_CALLS = [
  /\bt\(\s*"([^"]+)"/g,
  /\btn\(\s*"([^"]+)"/g,
  /\btOptional\(\s*"([^"]+)"/g,
  /\bsetStatus\(\s*"[^"]*",\s*"([^"]+)"/g,
];

const used = new Set();
const dynamicPrefixes = [];
const sources = (await readdir(src)).filter((name) => /\.(js|html)$/.test(name));

/// Comments talk about keys (`t("key")` in the docs of `i18n.js`); they are not
/// calls. Stripped before anything is matched.
function stripComments(text) {
  return text.replace(/\/\*[\s\S]*?\*\//g, " ").replace(/\/\/[^\n]*/g, " ");
}

for (const name of sources) {
  const text = stripComments(await readFile(path.join(src, name), "utf8"));

  // Keys built at run time: `dsp.effect.${entry.id}.label` -> "dsp.effect."
  for (const match of text.matchAll(/[`"]([a-z][\w.]*?)\.\$\{/g)) {
    dynamicPrefixes.push(match[1] + ".");
  }

  for (const call of KEY_CALLS) {
    for (const match of text.matchAll(call)) {
      used.add(match[1]);
      if (!(match[1] in reference)) {
        problems.push(`${name}: no key "${match[1]}" in ${DEFAULT_LANGUAGE}.js`);
      }
    }
  }

  // Every key-shaped literal counts as used: `data-i18n` attributes, the section
  // registry in `settings.js` and the lists of themes/colours all name keys that way.
  for (const match of text.matchAll(/["']([a-z][\w.-]*)["']/g)) {
    if (KEY_LIKE.test(match[1])) used.add(match[1]);
  }

  // A key with `{placeholders}` cannot be filled from markup unless the tag says
  // what to put there - otherwise the braces land on screen as they are.
  if (name.endsWith(".html")) {
    for (const tag of text.matchAll(/<[a-zA-Z][^>]*>/g)) {
      if (tag[0].includes("data-i18n-params")) continue;
      for (const attribute of tag[0].matchAll(/data-i18n(?:-html|-title|-placeholder|-aria-label)?="([^"]+)"/g)) {
        const key = attribute[1];
        const names = key in reference ? placeholders(reference[key]) : [];
        if (names.length > 0) {
          problems.push(
            `${name}: <${tag[0].slice(1, 24)}... asks for "${key}", which needs ` +
              `{${names.join("},{")}} - add data-i18n-params`,
          );
        }
      }
    }
  }
}

/// Keys the Rust side draws with (`tray.rs`) - the pages cannot use them, so they are
/// never "unused" even though no page mentions them.
const RUST_OWNED = ["tray."];

for (const key of referenceKeys) {
  if (used.has(key)) continue;
  if (dynamicPrefixes.some((prefix) => key.startsWith(prefix))) continue;
  if (RUST_OWNED.some((prefix) => key.startsWith(prefix))) continue;
  warnings.push(`unused key "${key}"`);
}

// --- Report -----------------------------------------------------------------
for (const warning of warnings) console.warn(`warning: ${warning}`);
for (const problem of problems) console.error(`error: ${problem}`);

if (problems.length > 0) {
  console.error(`\ni18n: ${problems.length} problem(s), ${warnings.length} warning(s)`);
  process.exit(1);
}
console.log(
  `i18n: ${dictionaries.size} language(s), ${referenceKeys.length} keys, ` +
    `${warnings.length} warning(s)`,
);
