// The gear popup: settings shared by both windows, and the ones that belong to
// one side.
//
// The DSP window and the sound panel are two processes, so the source of truth is a
// file both of them read - `%LOCALAPPDATA%\kenku\settings.json`
// (`src-tauri/src/app_settings.rs`). This module is the only UI on top of it, and
// both pages import it, so the popup cannot drift apart between the windows.
//
// Sections are data (`SECTIONS` below): a new setting means a field in the Rust
// struct and a row in one of these renderers. A section may be tied to one side -
// the extra bindings are the sound panel's, because that process is the one that
// registers them and therefore the only one that can report "already taken".
//
// Every string the popup draws goes through `t()` (`src/i18n.js`): the registry
// below stores keys, not sentences, so the whole dialog follows the language the
// moment it changes.

import { comboFromEvent, isModifierCode, modifierPreview, reservedReason } from "./hotkey-input.js";
import { LANGUAGES, currentLanguage, initI18n, t, tn } from "./i18n.js";
// Ranges (the wallpaper's blur and wash) paint their filled part like every other.
import { paintSliders } from "./sliders.js";

const { invoke } = window.__TAURI__.core;

/// The popup's sections, in the order they are listed.
const SECTIONS = [
  {
    id: "general",
    title: "settings.nav.general",
    subtitle: "settings.nav.generalSub",
    render: renderGeneral,
  },
  {
    id: "appearance",
    title: "settings.nav.appearance",
    subtitle: "settings.nav.appearanceSub",
    render: renderAppearance,
  },
  {
    id: "soundboard",
    title: "settings.nav.soundboard",
    subtitle: "settings.nav.soundboardSub",
    render: renderBindings,
  },
  {
    id: "about",
    title: "settings.nav.about",
    subtitle: "settings.nav.aboutSub",
    render: renderAbout,
  },
];

/// Hotkeys that are not tied to a sound. The ids are the ones
/// `src-tauri/src/soundboard/hotkeys.rs` registers; an unknown one is simply not
/// offered here, so the two lists cannot disagree about what exists.
const ACTIONS = [
  {
    id: "toggle_track",
    title: "hotkey.action.toggleTrack.title",
    hint: "hotkey.action.toggleTrack.hint",
  },
];

/// The CSS custom properties the colour pickers offer, with the label next to each.
///
/// Mirrors `COLOR_TOKENS` in `src-tauri/src/app_settings.rs`: the backend drops any
/// token that is not in *its* copy of this list, so the two cannot drift into a state
/// where the popup offers something the file refuses to keep. The label is a key
/// (`colour.--bg`), because a colour name is prose like everything else.
const COLORS = [
  { token: "--bg", label: "colour.--bg" },
  { token: "--surface", label: "colour.--surface" },
  { token: "--surface-2", label: "colour.--surface-2" },
  { token: "--topbar", label: "colour.--topbar" },
  { token: "--border", label: "colour.--border" },
  { token: "--text", label: "colour.--text" },
  { token: "--accent", label: "colour.--accent" },
  { token: "--brand", label: "colour.--brand" },
  { token: "--tile", label: "colour.--tile" },
  { token: "--slider", label: "colour.--slider" },
];

/// Last `app_settings_snapshot`; the popup and `applyAppearance` render from it.
let snapshot = null;
/// Built on the first click, so a window that never opens the settings pays nothing.
let ui = null;
/// Which section the popup is showing.
let activeSection = SECTIONS[0].id;

/// Entry point: both pages call this once at startup.
///
/// The language is read from the same snapshot as the colours: `settings.json` is
/// the source of truth for both windows, so neither can start in a language the
/// other one is not in.
export async function initAppSettings() {
  await refresh();
  installGear();
  listenForChanges();
  // The popup's own labels are built once, but the language can change later.
  window.addEventListener("i18n:changed", relocalize);
}

/// Repaints everything this module owns after a language change: the sections in
/// the nav, the open pane, and the gear's own tooltip.
function relocalize() {
  const gear = document.querySelector("#settings-btn");
  if (gear) {
    gear.title = t("settings.title");
    gear.setAttribute("aria-label", t("settings.title"));
  }
  // The warning may be open while the language changes under it.
  paintConfirm();
  if (!ui) return;
  ui.title.textContent = t("settings.title");
  ui.close.textContent = t("common.close");
  ui.nav.setAttribute("aria-label", t("settings.sectionsAria"));
  renderNav();
  renderPane();
}

/// Applies the colour scheme to `<html>`; the stylesheet does the rest
/// (`:root[data-theme=...]`, `:root[data-accent=...]`, `.is-compact`).
///
/// Per-token colours are applied as inline custom properties, which is why they win
/// over the theme and why removing one really resets it: they are cleared first.
function applyAppearance(appearance) {
  const root = document.documentElement;
  root.dataset.theme = appearance?.theme ?? "dark";
  root.dataset.accent = appearance?.accent ?? "indigo";
  root.classList.toggle("is-compact", Boolean(appearance?.compact));
  for (const { token } of COLORS) root.style.removeProperty(token);
  for (const [token, value] of Object.entries(appearance?.colors ?? {})) {
    root.style.setProperty(token, value);
  }
  applyWallpaper(appearance);
}

/// The name of the picture currently in `--wallpaper`, and the data URL itself:
/// the image is the whole file, so it is fetched once per change, not per repaint.
let wallpaperFor = null;
let wallpaperUrl = null;
/// Same idea as `refreshSeq`: fetching the image is async, and two looks in a row
/// must not end with the older picture on screen.
let wallpaperSeq = 0;

/// Applies the picture's fit and zoom: `--wallpaper-size` / `--wallpaper-repeat` /
/// `--wallpaper-zoom` are read by `styles.css`.
const WALLPAPER_FITS = {
  cover: { size: "cover", repeat: "no-repeat" },
  contain: { size: "contain", repeat: "no-repeat" },
  stretch: { size: "100% 100%", repeat: "no-repeat" },
  tile: { size: "auto", repeat: "repeat" },
};

async function applyWallpaper(appearance) {
  const mine = ++wallpaperSeq;
  const root = document.documentElement;
  root.style.setProperty("--wallpaper-blur", `${Number(appearance?.wallpaper_blur ?? 0)}px`);
  root.style.setProperty("--wallpaper-dim", String(Number(appearance?.wallpaper_dim ?? 45) / 100));
  const fit = WALLPAPER_FITS[appearance?.wallpaper_fit] ?? WALLPAPER_FITS.cover;
  root.style.setProperty("--wallpaper-size", fit.size);
  root.style.setProperty("--wallpaper-repeat", fit.repeat);
  root.style.setProperty("--wallpaper-zoom", String(Number(appearance?.wallpaper_zoom ?? 100) / 100));
  root.style.setProperty("--wallpaper-position", appearance?.wallpaper_position ?? "center");

  const name = appearance?.wallpaper ?? null;
  if (!name) {
    wallpaperFor = null;
    wallpaperUrl = null;
    root.classList.remove("has-wallpaper");
    root.style.removeProperty("--wallpaper");
    return;
  }
  if (wallpaperFor !== name) {
    const url = await invoke("app_wallpaper").catch(() => null);
    if (mine !== wallpaperSeq) return;
    if (!url) {
      wallpaperFor = null;
      wallpaperUrl = null;
      root.classList.remove("has-wallpaper");
      return;
    }
    wallpaperFor = name;
    wallpaperUrl = url;
    root.style.setProperty("--wallpaper", `url("${url}")`);
  }
  root.classList.add("has-wallpaper");
}

/// Which window this is (`dsp` / `soundboard`), as far as the Rust side is concerned.
function windowName() {
  return snapshot?.app?.window ?? "dsp";
}

/// Re-reads the settings and repaints whatever is on screen.
///
/// Two changes in quick succession (save a preset, then pick a colour) can overlap:
/// each read is numbered, and only the newest one is allowed to paint, so an older
/// answer can never land on top of a newer look.
let refreshSeq = 0;

async function refresh() {
  const mine = ++refreshSeq;
  let next;
  try {
    next = await invoke("app_settings_snapshot");
  } catch (err) {
    // A broken read must not stop the window: it keeps the look it has.
    console.error("settings:", err);
    return snapshot;
  }
  if (mine !== refreshSeq) return snapshot;
  // A window receives its own announcement back. If nothing actually changed, do not
  // repaint: that would tear the colour picker out from under the mouse (it closes)
  // and scroll the pane back to the top.
  const unchanged = JSON.stringify(next) === JSON.stringify(snapshot);
  snapshot = next;
  if (unchanged) return snapshot;
  // The language goes first: everything painted below asks `t()` for its text.
  await applyLanguage(snapshot.language);
  applyAppearance(snapshot.appearance);
  if (ui) renderPane();
  return snapshot;
}

/// Follows the language the file says both windows speak.
///
/// `initI18n` repaints the markup and announces the change (`i18n:changed`), so the
/// popup and the page re-render their own text without a restart.
async function applyLanguage(language) {
  try {
    await initI18n(language);
  } catch (err) {
    // A missing or broken language file must not stop the window: it stays in the
    // language it already has.
    console.error("i18n:", err);
  }
}

/// The gear sits in front of the name - the leftmost thing in the top bar.
function installGear() {
  const topbar = document.querySelector(".topbar");
  if (!topbar || topbar.querySelector("#settings-btn")) return;
  const button = document.createElement("button");
  button.type = "button";
  button.id = "settings-btn";
  button.className = "btn btn-ghost btn-icon";
  button.title = t("settings.title");
  button.setAttribute("aria-label", t("settings.title"));
  button.textContent = "⚙";
  button.addEventListener("click", openModal);
  topbar.insertBefore(button, topbar.firstChild);
}

/// The other window wrote the file: re-read it and repaint.
async function listenForChanges() {
  try {
    const { listen } = window.__TAURI__.event;
    await listen("settings-changed", () => {
      refresh();
    });
  } catch (err) {
    // No event API: the window still reads the file once, at startup.
  }
}

// --- The popup ---------------------------------------------------------------
//
// Built from the registries above rather than written in `index.html` and
// `soundboard.html`: two copies of one dialog would drift apart, and the sections
// are data anyway.

function buildModal() {
  const overlay = document.createElement("div");
  overlay.className = "modal-overlay hidden";

  const modal = document.createElement("div");
  modal.className = "modal is-wide";

  const header = document.createElement("div");
  header.className = "modal-header";
  const title = document.createElement("span");
  title.className = "modal-title";
  title.textContent = t("settings.title");
  const close = document.createElement("button");
  close.type = "button";
  close.className = "btn btn-ghost";
  close.textContent = t("common.close");
  close.addEventListener("click", closeModal);
  header.append(title, close);

  const body = document.createElement("div");
  body.className = "settings-body";
  const nav = document.createElement("nav");
  nav.className = "settings-nav";
  nav.setAttribute("aria-label", t("settings.sectionsAria"));
  const pane = document.createElement("div");
  pane.className = "settings-pane";
  body.append(nav, pane);

  modal.append(header, body);
  overlay.append(modal);
  overlay.addEventListener("click", (event) => {
    // The dim background closes it, like every other dialog in the project.
    if (event.target === overlay) closeModal();
  });
  document.body.append(overlay);

  // Escape closes the popup instead of reaching the transport keys underneath.
  document.addEventListener(
    "keydown",
    (event) => {
      if (event.key !== "Escape" || overlay.classList.contains("hidden")) return;
      // The reset warning is the front-most dialog: Escape cancels it, not the
      // whole popup (and not a hotkey capture on the pane below).
      if (resetConfirmOpen()) {
        event.stopPropagation();
        closeResetConfirm();
        return;
      }
      // A capture field handles its own Escape (cancel the capture, keep the popup).
      if (event.target.closest && event.target.closest(".hotkey-field")) return;
      event.stopPropagation();
      closeModal();
    },
    true,
  );

  return { overlay, nav, pane, title, close };
}

function openModal() {
  if (!ui) ui = buildModal();
  renderNav();
  renderPane();
  ui.overlay.classList.remove("hidden");
}

function closeModal() {
  // The warning sits on top of the popup: closing the popup closes it too.
  closeResetConfirm();
  if (ui) ui.overlay.classList.add("hidden");
}

function renderNav() {
  ui.nav.replaceChildren();
  for (const section of SECTIONS) {
    const item = document.createElement("button");
    item.type = "button";
    item.className = "settings-nav-item";
    item.classList.toggle("is-active", section.id === activeSection);
    const name = document.createElement("span");
    name.className = "settings-nav-title";
    name.textContent = t(section.title);
    const note = document.createElement("span");
    note.className = "settings-nav-sub";
    // A section that only lives in the other window says so instead of pretending.
    note.textContent =
      section.window && section.window !== windowName()
        ? t("settings.nav.otherWindow", { sub: t(section.subtitle) })
        : section.subtitle
          ? t(section.subtitle)
          : "";
    item.append(name, note);
    item.addEventListener("click", () => {
      activeSection = section.id;
      renderNav();
      renderPane();
    });
    ui.nav.append(item);
  }
}

function renderPane() {
  if (!ui) return;
  const section = SECTIONS.find((entry) => entry.id === activeSection) ?? SECTIONS[0];
  // Rebuilding the pane must not throw the user back to the top of it: a colour or a
  // slider further down would jump away under the cursor.
  const scroll = ui.pane.scrollTop;
  ui.pane.replaceChildren();
  const heading = document.createElement("h3");
  heading.className = "settings-heading";
  heading.textContent = t(section.title);
  ui.pane.append(heading);
  section.render(ui.pane);
  // Ranges inside a pane (the wallpaper's blur and wash) start painted, not grey.
  paintSliders(ui.pane);
  ui.pane.scrollTop = scroll;
}

// --- General -----------------------------------------------------------------

/// The application-wide switches that are not about how the window looks: the
/// language both windows speak, and whether Windows starts the app.
function renderGeneral(pane) {
  pane.append(
    languageRow(),
    switchRow(
      t("settings.autostart"),
      t("settings.autostartHint"),
      Boolean(snapshot?.autostart),
      setAutostart,
    ),
    hint(
      t("settings.autostartNote", {
        trayEntry: t("tray.autostart"),
      }),
    ),
  );

  // A startup entry that points into `Downloads` is a logon-time code execution
  // hook for every process that can write there (SECURITY-AUDIT.md, S-18). The
  // backend answers with a code, the sentence lives in the locale files.
  if (snapshot?.autostart && snapshot?.autostart_risk) {
    pane.append(hint(t("settings.autostartRisk")));
  }
}

/// The language picker: every language `src/i18n.js` knows, in its own name.
///
/// The stored value is the language id; the backend keeps it in `settings.json`, so
/// the sound panel and the tray menu follow the same choice.
function languageRow() {
  const row = settingRow(t("settings.language"), t("settings.languageHint"));
  const line = document.createElement("div");
  line.className = "setting-inline";
  const select = document.createElement("select");
  select.setAttribute("aria-label", t("settings.language"));
  for (const language of LANGUAGES) {
    const option = document.createElement("option");
    option.value = language.id;
    // Never translated: somebody looking for Russian should find "Русский" even
    // while the window is still in English.
    option.textContent = language.label;
    select.append(option);
  }
  select.value = currentLanguage();
  select.addEventListener("change", () => saveLanguage(select.value));
  line.append(select);
  row.body.append(line);
  return row.element;
}

/// Stores the language and repaints everything in it - this popup, the page around
/// it, and (through `settings-changed`) the other window with its tray menu.
async function saveLanguage(language) {
  try {
    snapshot = await invoke("set_app_language", { language });
    await applyLanguage(snapshot.language);
    renderNav();
    renderPane();
  } catch (err) {
    // Re-read what the file kept and say what went wrong.
    renderPane();
    showError(t("settings.languageFailed", { error: err }));
  }
}

/// Adds or removes the Windows startup entry. The answer carries the state Windows
/// actually ended up in, so the switch can never disagree with the tray.
async function setAutostart(enabled) {
  try {
    snapshot = await invoke("set_app_autostart", { enabled });
    renderPane();
  } catch (err) {
    // Re-read what Windows kept and show the error underneath it.
    renderPane();
    showError(t("settings.autostartFailed", { error: err }));
  }
}

// --- Appearance --------------------------------------------------------------

const THEMES = [
  { id: "true-dark", label: "theme.trueDark" },
  { id: "dark", label: "theme.dark" },
  { id: "midnight", label: "theme.midnight" },
  { id: "light", label: "theme.light" },
];

const ACCENTS = [
  { id: "indigo", label: "accent.indigo" },
  { id: "teal", label: "accent.teal" },
  { id: "rose", label: "accent.rose" },
  { id: "amber", label: "accent.amber" },
];

function renderAppearance(pane) {
  // Always the freshest snapshot: a colour saved without a repaint would otherwise be
  // dropped by the next click inside this pane.
  const save = (patch) => saveAppearance({ ...(snapshot?.appearance ?? {}), ...patch });
  const look = snapshot?.appearance ?? {};
  // True Dark is exactly two colours, so the accent chips have nothing to offer.
  const isMonochrome = look.theme === "true-dark";

  pane.append(
    presetRow(),
    choiceRow(
      t("settings.theme"),
      t("settings.themeHint"),
      THEMES,
      look.theme,
      (theme) => save({ theme }),
    ),
    choiceRow(
      t("settings.accent"),
      t("settings.accentHint"),
      ACCENTS,
      look.accent,
      (accent) => save({ accent }),
      true,
      isMonochrome,
    ),
    colourGrid(look, save),
    wallpaperRow(look, save),
    switchRow(
      t("settings.compact"),
      t("settings.compactHint"),
      Boolean(look.compact),
      (compact) => save({ compact }),
    ),
    hint(
      t("settings.appearanceNote", {
        path: snapshot?.app?.path ?? "settings.json",
      }),
    ),
    // The erase row closes the list: everything above it can be undone by picking
    // another theme, this one cannot.
    resetRow(),
  );
}

/// The last row of the Appearance pane: the only control in the popup that throws
/// work away. It is drawn as a danger button (`--danger`, which is white in True
/// Dark) and it asks before it acts.
function resetRow() {
  const row = settingRow(t("settings.appearanceReset"), t("settings.appearanceResetHint"));
  row.element.classList.add("is-danger");
  const button = document.createElement("button");
  button.type = "button";
  button.className = "btn btn-danger";
  button.textContent = t("settings.appearanceResetButton");
  button.addEventListener("click", openResetConfirm);
  row.body.append(button);
  return row.element;
}

// --- The reset warning -------------------------------------------------------
//
// A second overlay, laid over the settings popup: the action deletes everything on
// the pane, so a single click is not enough. Built on first use; its labels are
// repainted on every open, because the language may have changed since.

let confirmUi = null;

function buildConfirm() {
  const overlay = document.createElement("div");
  overlay.className = "modal-overlay confirm-overlay hidden";

  const modal = document.createElement("div");
  modal.className = "modal is-narrow";

  const header = document.createElement("div");
  header.className = "modal-header";
  const title = document.createElement("span");
  title.className = "modal-title";
  const close = document.createElement("button");
  close.type = "button";
  close.className = "btn btn-ghost";
  header.append(title, close);

  // What is asked, what exactly goes, and the part that makes it a warning.
  const ask = document.createElement("p");
  ask.className = "setting-hint";
  const scope = document.createElement("p");
  scope.className = "setting-hint";
  const irreversible = document.createElement("p");
  irreversible.className = "field-hint warn";

  const actions = document.createElement("div");
  actions.className = "modal-actions";
  const cancel = document.createElement("button");
  cancel.type = "button";
  cancel.className = "btn btn-ghost";
  const confirm = document.createElement("button");
  confirm.type = "button";
  confirm.className = "btn btn-danger";
  actions.append(cancel, confirm);

  modal.append(header, ask, scope, irreversible, actions);
  overlay.append(modal);
  overlay.addEventListener("click", (event) => {
    // The dim background cancels, like every other dialog in the project.
    if (event.target === overlay) closeResetConfirm();
  });
  close.addEventListener("click", closeResetConfirm);
  cancel.addEventListener("click", closeResetConfirm);
  confirm.addEventListener("click", resetAppearance);
  document.body.append(overlay);

  return { overlay, title, close, ask, scope, irreversible, cancel, confirm };
}

/// Repaints the dialog's text from the current language. Safe before it exists.
function paintConfirm() {
  if (!confirmUi) return;
  confirmUi.title.textContent = t("settings.appearanceReset");
  confirmUi.close.textContent = t("common.close");
  confirmUi.ask.textContent = t("settings.appearanceResetAsk");
  confirmUi.scope.textContent = t("settings.appearanceResetHint");
  confirmUi.irreversible.textContent = t("settings.appearanceResetIrreversible");
  confirmUi.cancel.textContent = t("common.cancel");
  confirmUi.confirm.textContent = t("settings.appearanceResetConfirm");
}

function openResetConfirm() {
  if (!confirmUi) confirmUi = buildConfirm();
  paintConfirm();
  confirmUi.overlay.classList.remove("hidden");
  confirmUi.cancel.focus();
}

function closeResetConfirm() {
  if (confirmUi) confirmUi.overlay.classList.add("hidden");
}

function resetConfirmOpen() {
  return Boolean(confirmUi) && !confirmUi.overlay.classList.contains("hidden");
}

/// Deletes the look: the backend resets the appearance part of `settings.json`,
/// removes the saved looks and the wallpaper file, and announces the change - which
/// is what repaints both windows in the default theme.
async function resetAppearance() {
  closeResetConfirm();
  try {
    snapshot = await invoke("reset_app_appearance");
    applyAppearance(snapshot.appearance);
    renderNav();
    renderPane();
  } catch (err) {
    showError(t("settings.appearanceResetFailed", { error: err }));
  }
}

/// Saved looks: pick one to switch to it, name one to keep the current one.
function presetRow() {
  const row = settingRow(t("settings.presets"), t("settings.presetsHint"));
  const line = document.createElement("div");
  line.className = "setting-inline";

  const names = Object.keys(snapshot?.presets ?? {}).sort();
  const select = document.createElement("select");
  select.setAttribute("aria-label", t("settings.presetsAria"));
  const placeholder = document.createElement("option");
  placeholder.value = "";
  placeholder.textContent = names.length ? t("settings.presetsSaved") : t("settings.presetsNone");
  select.append(placeholder);
  for (const name of names) {
    const option = document.createElement("option");
    option.value = name;
    option.textContent = name;
    select.append(option);
  }

  const nameInput = document.createElement("input");
  nameInput.type = "text";
  nameInput.className = "text-input";
  nameInput.placeholder = t("settings.presetName");
  nameInput.setAttribute("aria-label", t("settings.presetNameAria"));
  nameInput.style.width = "150px";
  nameInput.addEventListener("keydown", (event) => {
    if (event.key === "Enter") savePreset(nameInput.value);
  });

  const saveBtn = document.createElement("button");
  saveBtn.type = "button";
  saveBtn.className = "btn";
  saveBtn.textContent = t("common.save");
  saveBtn.addEventListener("click", () => savePreset(nameInput.value));

  const deleteBtn = document.createElement("button");
  deleteBtn.type = "button";
  deleteBtn.className = "btn btn-ghost";
  deleteBtn.textContent = t("common.delete");
  deleteBtn.disabled = !select.value;
  select.addEventListener("change", () => {
    deleteBtn.disabled = !select.value;
    if (select.value) applyPreset(select.value);
  });
  deleteBtn.addEventListener("click", () => {
    if (select.value) deletePreset(select.value);
  });

  line.append(select, nameInput, saveBtn, deleteBtn);
  row.body.append(line);
  return row.element;
}

/// One row per colour token, each with the picker and a reset back to the theme.
function colourGrid(look, save) {
  const row = settingRow(t("settings.colours"), t("settings.coloursHint"));
  const overrides = look.colors ?? {};
  const current = computedColors();

  // A theme cannot repaint a token that was set by hand, so say so instead of leaving
  // the user wondering why "True Dark" is still blue.
  const count = Object.keys(overrides).length;
  if (count > 0) {
    const line = document.createElement("div");
    line.className = "setting-inline";
    const note = document.createElement("span");
    note.className = "setting-hint";
    note.textContent = tn("settings.coloursOverride", count);
    const resetAll = document.createElement("button");
    resetAll.type = "button";
    resetAll.className = "btn btn-ghost";
    resetAll.textContent = t("settings.coloursResetAll");
    resetAll.addEventListener("click", () => save({ colors: {} }));
    line.append(note, resetAll);
    row.body.append(line);
  }

  const grid = document.createElement("div");
  grid.className = "colour-grid";

  for (const { token, label } of COLORS) {
    const element = document.createElement("div");
    element.className = "colour-row";

    const name = document.createElement("span");
    name.className = "colour-name";
    name.textContent = t(label);

    const input = document.createElement("input");
    input.type = "color";
    input.className = "colour-input";
    input.value = toHex(overrides[token] ?? current[token]);
    input.title = token;
    input.addEventListener("input", () => {
      // Painted at once so the window follows the picker, stored once the drag ends.
      // Nothing is rebuilt here: the native picker is anchored to this element and
      // would close mid-drag.
      document.documentElement.style.setProperty(token, input.value);
      reset.hidden = false;
      scheduleColourSave(token, input.value);
    });

    const reset = document.createElement("button");
    reset.type = "button";
    reset.className = "colour-reset";
    reset.textContent = "×";
    reset.title = t("settings.colourResetTitle", { label: t(label).toLowerCase() });
    reset.hidden = overrides[token] == null;
    reset.addEventListener("click", () => {
      const colors = { ...(snapshot?.appearance?.colors ?? {}) };
      delete colors[token];
      save({ colors });
    });

    element.append(name, input, reset);
    grid.append(element);
  }
  row.body.append(grid);
  return row.element;
}

/// The colour each token resolves to right now: what a picker starts from.
function computedColors() {
  const style = getComputedStyle(document.documentElement);
  const colors = {};
  for (const { token } of COLORS) colors[token] = style.getPropertyValue(token).trim();
  return colors;
}

/// `<input type="color">` only speaks `#rrggbb`, while a token may resolve to `#abc`,
/// `#rrggbbaa` or a translucent `rgba(...)` (the header defaults to glass, the borders
/// in True Dark are white at 32 %). The swatch shows the colour part of it.
function toHex(value) {
  const text = String(value ?? "").trim().toLowerCase();
  if (/^#[0-9a-f]{6}$/.test(text)) return text;
  if (/^#[0-9a-f]{3}$/.test(text)) {
    return `#${text[1]}${text[1]}${text[2]}${text[2]}${text[3]}${text[3]}`;
  }
  const rgb = text.match(/^rgba?\(\s*(\d+)[\s,]+(\d+)[\s,]+(\d+)/);
  if (rgb) {
    const hex = [1, 2, 3]
      .map((index) => Math.min(255, Number(rgb[index])).toString(16).padStart(2, "0"))
      .join("");
    return `#${hex}`;
  }
  return "#000000";
}

/// A colour drag fires many events; the file is written once the hand stops.
/// The look is read at save time, so two colours in a row do not overwrite each other.
let colourTimer = 0;

function scheduleColourSave(token, value) {
  clearTimeout(colourTimer);
  colourTimer = setTimeout(() => {
    const look = snapshot?.appearance ?? {};
    saveAppearance(
      { ...look, colors: { ...(look.colors ?? {}), [token]: value } },
      { rerender: false },
    );
  }, 200);
}

/// The picture behind the window, its blur and how much of a wash covers it.
function wallpaperRow(look, save) {
  const row = settingRow(t("settings.wallpaper"), t("settings.wallpaperHint"));
  const line = document.createElement("div");
  line.className = "wallpaper-row";

  const thumb = document.createElement("div");
  thumb.className = "wallpaper-thumb";
  thumb.title = look.wallpaper ?? t("settings.wallpaperNone");
  if (look.wallpaper && wallpaperUrl) thumb.style.backgroundImage = `url("${wallpaperUrl}")`;

  const pick = document.createElement("button");
  pick.type = "button";
  pick.className = "btn";
  pick.textContent = look.wallpaper ? t("settings.wallpaperChange") : t("settings.wallpaperChoose");
  pick.addEventListener("click", pickWallpaper);

  const remove = document.createElement("button");
  remove.type = "button";
  remove.className = "btn btn-ghost";
  remove.textContent = t("common.remove");
  remove.hidden = !look.wallpaper;
  remove.addEventListener("click", clearWallpaper);

  line.append(thumb, pick, remove);
  row.body.append(line);

  if (look.wallpaper) {
    row.body.append(
      fitRow(look, save),
      sliderRow(t("settings.blur"), "px", 0, 40, Number(look.wallpaper_blur ?? 0), (value) =>
        save({ wallpaper_blur: value }),
      ),
      sliderRow(t("settings.wash"), "%", 0, 85, Number(look.wallpaper_dim ?? 45), (value) =>
        save({ wallpaper_dim: value }),
      ),
    );
    // Zooming a repeated pattern only makes the pattern bigger; the fit is the knob
    // that matters there, so the slider is hidden for it.
    if (look.wallpaper_fit !== "tile") {
      row.body.append(
        sliderRow(t("settings.zoom"), "%", 100, 200, Number(look.wallpaper_zoom ?? 100), (value) =>
          save({ wallpaper_zoom: value }),
        ),
      );
    }
  }
  return row.element;
}

/// How the picture meets the window - the answer to "my photo does not fill it".
const FITS = [
  { id: "cover", label: "fit.cover" },
  { id: "contain", label: "fit.contain" },
  { id: "stretch", label: "fit.stretch" },
  { id: "tile", label: "fit.tile" },
];

/// The nine anchors `background-position` understands, with the names a user expects
/// ("choose which part of the picture stays in view").
const POSITIONS = [
  { id: "center", label: "position.center" },
  { id: "top", label: "position.top" },
  { id: "bottom", label: "position.bottom" },
  { id: "left", label: "position.left" },
  { id: "right", label: "position.right" },
  { id: "top left", label: "position.topLeft" },
  { id: "top right", label: "position.topRight" },
  { id: "bottom left", label: "position.bottomLeft" },
  { id: "bottom right", label: "position.bottomRight" },
];

function fitRow(look, save) {
  const wrap = document.createElement("div");
  wrap.className = "wallpaper-fit";
  wrap.append(
    wallSelect(t("settings.fit"), FITS, look.wallpaper_fit ?? "cover", (value) =>
      save({ wallpaper_fit: value }),
    ),
    wallSelect(t("settings.position"), POSITIONS, look.wallpaper_position ?? "center", (value) =>
      save({ wallpaper_position: value }),
    ),
  );
  return wrap;
}

/// One labelled `<select>` inside the wallpaper block. `options[].label` is a key.
function wallSelect(label, options, value, onChange) {
  const wrap = document.createElement("label");
  wrap.className = "wallpaper-select";
  const name = document.createElement("span");
  name.className = "field-label";
  name.textContent = label;
  const select = document.createElement("select");
  for (const option of options) {
    const item = document.createElement("option");
    item.value = option.id;
    item.textContent = t(option.label);
    select.append(item);
  }
  select.value = value;
  select.addEventListener("change", () => onChange(select.value));
  wrap.append(name, select);
  return wrap;
}

/// A labelled range: the same component the rest of the application uses, so it
/// paints its filled part (in the slider colour) without any extra work.
function sliderRow(label, unit, min, max, value, onChange) {
  const wrap = document.createElement("div");
  wrap.className = "wallpaper-sliders";
  const head = document.createElement("div");
  head.className = "wallpaper-slider-head";
  const name = document.createElement("span");
  name.textContent = label;
  const readout = document.createElement("span");
  readout.className = "value";
  readout.textContent = `${value}${unit}`;
  head.append(name, readout);

  const input = document.createElement("input");
  input.type = "range";
  input.min = String(min);
  input.max = String(max);
  input.step = "1";
  input.value = String(value);
  let timer = 0;
  input.addEventListener("input", () => {
    readout.textContent = `${input.value}${unit}`;
    clearTimeout(timer);
    timer = setTimeout(() => onChange(Number(input.value)), 180);
  });

  wrap.append(head, input);
  return wrap;
}

/// A row of chips; with `swatch` it also draws the accent colour. `disabled` greys
/// them out without removing them - a theme with a fixed accent says so.
/// `choices[].label` is a key, like everywhere else in this module.
function choiceRow(title, hintText, choices, current, onChange, swatch = false, disabled = false) {
  const row = settingRow(title, hintText);
  const list = document.createElement("div");
  list.className = "choice-row";
  for (const choice of choices) {
    const button = document.createElement("button");
    button.type = "button";
    button.className = "choice";
    button.classList.toggle("is-active", choice.id === current);
    button.disabled = disabled;
    if (swatch) {
      const dot = document.createElement("span");
      dot.className = "accent-dot";
      dot.dataset.accent = choice.id;
      button.append(dot);
    }
    button.append(t(choice.label));
    button.addEventListener("click", () => onChange(choice.id));
    list.append(button);
  }
  row.body.append(list);
  return row.element;
}

function switchRow(title, hintText, checked, onChange) {
  const row = settingRow(title, hintText);
  const label = document.createElement("label");
  label.className = "switch";
  const input = document.createElement("input");
  input.type = "checkbox";
  input.checked = checked;
  const track = document.createElement("span");
  track.className = "switch-track";
  input.addEventListener("change", () => onChange(input.checked));
  label.append(input, track);
  row.body.append(label);
  return row.element;
}

function settingRow(title, hintText) {
  const element = document.createElement("div");
  element.className = "setting-row";
  const head = document.createElement("div");
  head.className = "setting-head";
  const name = document.createElement("span");
  name.className = "setting-title";
  name.textContent = title;
  head.append(name);
  const body = document.createElement("div");
  body.className = "setting-body";
  element.append(head, body);
  if (hintText) element.append(hint(hintText));
  return { element, body };
}

function hint(text) {
  const element = document.createElement("p");
  element.className = "setting-hint";
  element.textContent = text;
  return element;
}

async function saveAppearance(appearance, { rerender = true } = {}) {
  try {
    snapshot = await invoke("set_app_appearance", { appearance });
    applyAppearance(snapshot.appearance);
    // A colour drag keeps its own row: rebuilding the pane would close the picker
    // that is still under the user's mouse.
    if (rerender) renderPane();
  } catch (err) {
    showError(t("settings.saveFailed", { error: err }));
  }
}

/// Keeps the current look under the typed name (overwrites one of the same name).
async function savePreset(name) {
  try {
    snapshot = await invoke("save_app_preset", { name });
    renderPane();
    renderNav();
  } catch (err) {
    showError(`${err}`);
  }
}

async function applyPreset(name) {
  try {
    snapshot = await invoke("apply_app_preset", { name });
    applyAppearance(snapshot.appearance);
    renderPane();
  } catch (err) {
    showError(`${err}`);
  }
}

async function deletePreset(name) {
  try {
    snapshot = await invoke("delete_app_preset", { name });
    renderPane();
  } catch (err) {
    showError(`${err}`);
  }
}

/// The file dialog lives in Rust (`rfd`); cancelling it changes nothing.
async function pickWallpaper() {
  try {
    snapshot = await invoke("pick_wallpaper");
    applyAppearance(snapshot.appearance);
    renderPane();
  } catch (err) {
    showError(`${err}`);
  }
}

async function clearWallpaper() {
  try {
    snapshot = await invoke("clear_wallpaper");
    applyAppearance(snapshot.appearance);
    renderPane();
  } catch (err) {
    showError(`${err}`);
  }
}

function showError(text) {
  if (!ui) return;
  ui.pane.querySelector(".settings-error")?.remove();
  const element = document.createElement("p");
  element.className = "field-hint warn settings-error";
  element.textContent = text;
  ui.pane.append(element);
}

// --- Soundboard: the extra bindings ------------------------------------------

function renderBindings(pane) {
  const canEdit = windowName() === "soundboard";
  pane.append(
    hint(t(canEdit ? "settings.bindingsEditable" : "settings.bindingsReadOnly")),
  );

  const bindings = snapshot?.bindings ?? {};
  for (const action of ACTIONS) {
    const row = settingRow(t(action.title), t(action.hint));
    if (canEdit) {
      row.body.append(hotkeyField(action, bindings[action.id]));
    } else {
      const readout = document.createElement("span");
      readout.className = "hotkey-readout";
      readout.classList.toggle("is-empty", !bindings[action.id]);
      readout.textContent = bindings[action.id] ?? t("common.notSet");
      row.body.append(readout);
    }
    pane.append(row.element);
  }
}

/// The capture field: click it, press the keys, the combination is saved.
///
/// Deliberately the same rules as the per-sound popup in `soundboard.js` (and the
/// same names, from `hotkey-input.js`) - the backend validates either way, this only
/// makes the field feel right.
function hotkeyField(action, value) {
  const field = document.createElement("div");
  field.className = "hotkey-field";
  field.tabIndex = 0;
  field.setAttribute("role", "button");
  field.dataset.action = action.id;

  const text = document.createElement("span");
  text.className = "hotkey-field-text";
  const clear = document.createElement("button");
  clear.type = "button";
  clear.className = "btn btn-ghost btn-icon";
  clear.title = t("common.clear");
  clear.textContent = "×";

  let listening = false;
  const show = (next) => {
    text.textContent = next ?? t("common.pressKey");
    field.classList.toggle("is-set", Boolean(next));
    clear.hidden = !next;
  };
  show(value);

  const start = () => {
    listening = true;
    field.classList.add("is-listening");
    text.textContent = t("common.pressKey");
    field.focus();
  };
  const stop = () => {
    listening = false;
    field.classList.remove("is-listening");
  };

  field.addEventListener("click", (event) => {
    if (event.target === clear) return;
    start();
  });
  field.addEventListener("keydown", (event) => {
    if (!listening) {
      if (event.key === "Enter" || event.key === " ") {
        event.preventDefault();
        start();
      }
      return;
    }
    event.preventDefault();
    event.stopPropagation();
    if (event.code === "Escape") {
      stop();
      show(value);
      return;
    }
    if (event.code === "Enter" && !event.ctrlKey && !event.altKey && !event.shiftKey) {
      stop();
      show(value);
      return;
    }
    if (isModifierCode(event.code)) {
      text.textContent = modifierPreview(event);
      return;
    }
    const combo = comboFromEvent(event);
    if (!combo) {
      showError(t("hotkey.keyUnusable", { code: event.code }));
      return;
    }
    // This field saves on capture, so there is no "Done" step that could explain a
    // refusal afterwards: a reserved combination is reported here and never sent.
    const reserved = reservedReason(combo);
    if (reserved) {
      stop();
      show(value);
      showError(t(reserved));
      return;
    }
    stop();
    saveBinding(action, combo, show);
  });
  field.addEventListener("blur", () => {
    if (!listening) return;
    stop();
    show(value);
  });
  clear.addEventListener("click", (event) => {
    event.stopPropagation();
    saveBinding(action, null, show);
  });

  field.append(text, clear);
  return field;
}

/// Saves one action binding. `show` repaints this field only, so the popup does not
/// jump while the user binds several actions in a row.
async function saveBinding(action, combo, show) {
  if (windowName() !== "soundboard") return;
  try {
    const result = await invoke("set_app_binding", { action: action.id, hotkey: combo });
    snapshot = { ...snapshot, bindings: result.bindings };
    show(result.bindings[action.id] ?? null);
    const errors = result.errors ?? [];
    if (errors.length > 0) showError(errors.join("; "));
    else ui?.pane.querySelector(".settings-error")?.remove();
  } catch (err) {
    show(combo);
    showError(`${err}`);
  }
}

// --- About -------------------------------------------------------------------

function renderAbout(pane) {
  const app = snapshot?.app ?? {};

  const card = document.createElement("div");
  card.className = "about-card";

  // The mark, the wordmark and the tagline are one row. The logo is the same
  // `assets/logo.svg` the header paints, as a mask, so it takes `--brand` and
  // follows the theme (see `styles.css`).
  const head = document.createElement("div");
  head.className = "about-head";
  const logo = document.createElement("span");
  logo.className = "about-logo";
  logo.setAttribute("role", "img");
  logo.setAttribute("aria-label", t("app.logoAria"));
  const titles = document.createElement("div");
  titles.className = "about-titles";
  const name = document.createElement("div");
  name.className = "about-name";
  name.innerHTML = 'KEN<span class="accent">KU</span>';
  const tagline = document.createElement("p");
  tagline.className = "about-tagline";
  // The tagline is translated like everything else, with the value Rust knows as
  // the fallback for a language that has not written one yet.
  tagline.textContent = t("about.tagline") || (app.tagline ?? "");
  titles.append(name, tagline);
  head.append(logo, titles);
  card.append(head);

  const list = document.createElement("dl");
  list.className = "about-list";
  const rows = [
    [t("about.version"), app.version],
    [t("about.author"), app.author],
    [t("about.window"), app.window === "soundboard" ? t("about.windowPanel") : t("about.windowDsp")],
    [t("about.settingsFile"), app.path],
  ];
  for (const [key, value] of rows) {
    if (!value) continue;
    const term = document.createElement("dt");
    term.textContent = key;
    const detail = document.createElement("dd");
    detail.textContent = value;
    list.append(term, detail);
  }
  card.append(list);

  pane.append(card, hint(t("about.note")));
}

