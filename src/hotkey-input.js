// Turning a key press into the name the Rust parser knows.
//
// `KeyboardEvent.code`, not `.key`: the physical key is what `RegisterHotKey` ends
// up bound to, so pressing the key that prints "Q" on a Cyrillic layout binds `Q`
// and the combination keeps working after a layout switch.
//
// Shared by the per-sound hotkey popup (`soundboard.js`) and the settings popup
// (`settings.js`), so both capture fields accept exactly the same keys - and the
// names here are the ones `src-tauri/src/hotkey_text.rs` understands.

import { t } from "./i18n.js";

const CODE_NAMES = {
  Space: "Space",
  Tab: "Tab",
  Backspace: "Backspace",
  Insert: "Insert",
  Delete: "Delete",
  Home: "Home",
  End: "End",
  PageUp: "PageUp",
  PageDown: "PageDown",
  ArrowLeft: "Left",
  ArrowUp: "Up",
  ArrowRight: "Right",
  ArrowDown: "Down",
  Minus: "-",
  Equal: "=",
  BracketLeft: "[",
  BracketRight: "]",
  Backslash: "\\",
  Semicolon: ";",
  Quote: "'",
  Comma: ",",
  Period: ".",
  Slash: "/",
  Backquote: "`",
  NumpadAdd: "NumpadAdd",
  NumpadSubtract: "NumpadSub",
  NumpadMultiply: "NumpadMul",
  NumpadDivide: "NumpadDiv",
  NumpadDecimal: "NumpadDecimal",
};

export function keyNameFromCode(code) {
  if (!code) return null;
  if (/^Key[A-Z]$/.test(code)) return code.slice(3);
  if (/^Digit[0-9]$/.test(code)) return code.slice(5);
  if (/^Numpad[0-9]$/.test(code)) return code;
  if (/^F([1-9]|1[0-9]|2[0-4])$/.test(code)) return code;
  return CODE_NAMES[code] ?? null;
}

/// A press that is only a modifier: `Ctrl` on its own is not a combination yet.
export function isModifierCode(code) {
  return /^(Control|Alt|Shift|Meta)/.test(code ?? "");
}

/// `"Ctrl+Shift+9"` for the press, or `null` when the key has no name here.
export function comboFromEvent(event) {
  const name = keyNameFromCode(event.code);
  if (!name) return null;
  const parts = [];
  if (event.ctrlKey) parts.push("Ctrl");
  if (event.altKey) parts.push("Alt");
  if (event.shiftKey) parts.push("Shift");
  if (event.metaKey) parts.push("Win");
  parts.push(name);
  return parts.join("+");
}

/// What to show while the user is still holding modifiers down (`"Ctrl+…"`).
export function modifierPreview(event) {
  const parts = [];
  if (event.ctrlKey) parts.push("Ctrl");
  if (event.altKey) parts.push("Alt");
  if (event.shiftKey) parts.push("Shift");
  if (event.metaKey) parts.push("Win");
  return parts.length ? `${parts.join("+")}+…` : t("common.pressKey");
}

/// Combinations the app reserves for itself, mirroring `RESERVED` in
/// `src-tauri/src/hotkey_text.rs`: the window's title bar opens the Windows 11 Snap
/// Layouts flyout with `Win+Z`, so a sound bound to it would steal the shortcut.
///
/// The value is a *key*, not a sentence: the popup translates it (`t(reason)`).
const RESERVED = new Map([["Win+Z", "hotkey.reservedWinZ"]]);

/// Why `combination` cannot be bound, as an i18n key, or `null` when it can.
///
/// The backend refuses a reserved combination too; the point of saying it *while the
/// key is still in the capture box* is that "Done" would otherwise look broken - the
/// popup would simply keep the old combination and nothing would explain why.
export function reservedReason(combination) {
  return combination ? (RESERVED.get(combination) ?? null) : null;
}
