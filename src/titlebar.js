// The window's own title bar: the minimize / maximize / close buttons at the right
// of `.topbar`, dragging the window by that bar, and the Snap Layouts flyout.
//
// `index.html` and `soundboard.html` both call `initTitlebar()`. The buttons are
// built here instead of being copied into two pages, and every action is a Rust
// command (`src-tauri/src/titlebar.rs`) rather than the `window` JS API: the panel
// ships no capability file, so `plugin:window|*` calls are denied there while app
// commands always work.
//
// The bar itself is `.topbar`, so the existing look (theme colour, blur, the
// `--topbar-h` height) is the title bar - there is no second strip.

const { invoke } = window.__TAURI__.core;

// The button labels are translated (`src/i18n.js`): the bar is drawn before the
// language file has loaded, so they are painted by `relabel()` - at startup and
// again whenever the language changes.
import { t } from "./i18n.js";

/// The glyphs are drawn, not typed: 1px strokes on a 10x10 grid, the same weight
/// Windows uses at 100 % scaling. `currentColor` lets the theme colour them.
const ICONS = {
  minimize: '<svg viewBox="0 0 10 10" aria-hidden="true"><path d="M2 5h6" /></svg>',
  maximize:
    '<svg class="win-glyph-max" viewBox="0 0 10 10" aria-hidden="true">' +
    '<rect x="2.5" y="2.5" width="5" height="5" rx="0.6" /></svg>' +
    '<svg class="win-glyph-restore" viewBox="0 0 10 10" aria-hidden="true">' +
    '<path d="M3.8 6.4V2.6h3.8" /><rect x="2.4" y="3.6" width="4" height="4" rx="0.6" /></svg>',
  close: '<svg viewBox="0 0 10 10" aria-hidden="true"><path d="M2.4 2.4l5.2 5.2M7.6 2.4l-5.2 5.2" /></svg>',
};

/// Windows' own hover delay for the Snap Layouts flyout is ~600ms; anything
/// shorter makes the flyout appear while the pointer is just passing through.
const SNAP_HOVER_DELAY = 620;
/// Two presses closer together than this are a double click. Shorter than Windows'
/// 500ms on purpose: the first press already started a drag.
const DOUBLE_PRESS = 350;

/** Console-only: these commands cannot fail in a way the user could act on. */
function logError(error) {
  console.error("titlebar:", error);
}

/// Builds the controls and wires the bar. Safe to call twice.
export function initTitlebar() {
  const bar = document.querySelector(".topbar");
  if (!bar || bar.querySelector(".window-controls")) return;

  const controls = document.createElement("div");
  controls.className = "window-controls";
  controls.setAttribute("role", "group");
  controls.innerHTML = `
    <button class="win-btn" type="button" data-win="minimize">${ICONS.minimize}</button>
    <button class="win-btn" type="button" data-win="maximize">${ICONS.maximize}</button>
    <button class="win-btn is-close" type="button" data-win="close">${ICONS.close}</button>
  `;
  bar.append(controls);

  const maxBtn = controls.querySelector('[data-win="maximize"]');
  /// One source of truth for the glyph: the square means "maximize", the two
  /// overlapping frames mean "restore".
  let maximizedNow = false;

  /// Paints every label of the bar in the current language. Titles and aria-labels
  /// are set together: the glyphs carry no text of their own.
  function relabel() {
    controls.setAttribute("aria-label", t("win.group"));
    for (const [action, key] of [
      ["minimize", "win.minimize"],
      ["close", "win.close"],
    ]) {
      const button = controls.querySelector(`[data-win="${action}"]`);
      button.title = t(key);
      button.setAttribute("aria-label", t(key));
    }
    const label = t(maximizedNow ? "win.restore" : "win.maximize");
    maxBtn.title = label;
    maxBtn.setAttribute("aria-label", label);
  }

  function setMaximized(maximized) {
    maximizedNow = Boolean(maximized);
    controls.dataset.maximized = String(maximizedNow);
    relabel();
  }

  window.addEventListener("i18n:changed", relabel);
  relabel();

  const syncMaximized = () =>
    invoke("window_is_maximized").then(setMaximized).catch(logError);
  const toggleMaximized = () =>
    invoke("window_toggle_maximize").then(setMaximized).catch(logError);

  controls.addEventListener("click", (event) => {
    const button = event.target.closest("[data-win]");
    if (!button) return;
    const action = button.dataset.win;
    // Minimize is Windows' own minimize (taskbar + Alt+Tab); close fades the window
    // into the tray, where the app keeps running. The two are deliberately different.
    if (action === "minimize") invoke("window_minimize").catch(logError);
    else if (action === "close") invoke("window_close").catch(logError);
    else if (action === "maximize") toggleMaximized();
  });

  // Snap Layouts: Windows shows the flyout for its own maximize button, and this
  // one is drawn by the page - `titlebar.rs` asks for it with the shortcut Windows
  // uses for it. A click cancels a pending flyout, so the button stays a button.
  let snapTimer = 0;
  const cancelSnap = () => {
    clearTimeout(snapTimer);
    snapTimer = 0;
  };
  maxBtn.addEventListener("pointerenter", () => {
    cancelSnap();
    snapTimer = setTimeout(() => invoke("window_snap_overlay").catch(logError), SNAP_HOVER_DELAY);
  });
  maxBtn.addEventListener("pointerleave", cancelSnap);
  maxBtn.addEventListener("pointerdown", cancelSnap);

  // The bar drags the window. Controls, the transport and the panel tabs must get
  // the click instead, so they are excluded - the whole `.brand` (logo and
  // wordmark) drags, like the caption of a native window.
  const isControl = (element) =>
    Boolean(
      element.closest(
        "button, input, select, textarea, a, label, .tabs, .window-controls, .topbar-actions",
      ),
    );

  let lastPress = 0;
  bar.addEventListener("mousedown", (event) => {
    if (event.button !== 0 || isControl(event.target)) return;
    // Text selection must not start, and the OS move loop takes the mouse anyway.
    event.preventDefault();
    if (event.timeStamp - lastPress < DOUBLE_PRESS) {
      lastPress = 0;
      toggleMaximized();
      return;
    }
    lastPress = event.timeStamp;
    // Windows runs the move loop, which is also what makes Aero Snap work.
    invoke("window_start_drag").catch(logError);
  });

  // Win+Up, a drag to a screen edge or the taskbar menu maximize the window without
  // the page: the glyph follows the window, not the click.
  let resizeTimer = 0;
  window.addEventListener("resize", () => {
    clearTimeout(resizeTimer);
    resizeTimer = setTimeout(syncMaximized, 120);
  });

  syncMaximized();
}
