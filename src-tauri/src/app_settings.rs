//! Application settings: the gear popup both windows share.
//!
//! `%LOCALAPPDATA%\kenku\settings.json`, next to `soundboard.json` and
//! `routing.json`. The DSP window and the sound panel are two processes, so
//! "settings" has to be a file both of them can read - and the file is the single
//! source of truth. Appearance is shared by definition (the two windows are two tabs
//! of one product), while a section may belong to one side: the extra bindings are
//! the panel's, and the panel is the process that registers them.
//!
//! A change is announced over the named-event channel the tab switching already
//! uses (`ipc::SETTINGS_CHANGED`), so flipping a switch in one window reaches the
//! other one without a restart. The message carries nothing: the receiving side
//! re-reads the file, which is why two windows can never disagree for more than a
//! moment.
//!
//! Adding a setting later means: a field here (or in a new struct), a row in the
//! popup (`src/settings.js`, which renders from a section registry), and - only if
//! it needs one - a `#[tauri::command]` wrapper in the binaries.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager, State};

use crate::autostart;
use crate::hotkey_text;
use crate::ipc;

pub const APP_NAME: &str = "Kenku";
pub const APP_AUTHOR: &str = "haff";
pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const APP_TAGLINE: &str = "real-time voice changer & soundboard";

/// Themes the stylesheet knows (`:root[data-theme=...]` in `styles.css`). The first
/// one - `dark` - is what a fresh install gets and what an unknown value falls back
/// to; the rest are choices in the Appearance pane, `true-dark` among them.
pub const THEMES: [&str; 4] = ["dark", "true-dark", "midnight", "light"];
/// Accents the stylesheet knows (`:root[data-accent=...]`).
pub const ACCENTS: [&str; 4] = ["indigo", "teal", "rose", "amber"];

/// Languages the pages know, one file each in `src/locales/<id>.js`. The first one is
/// what a fresh install gets, and what a value this build does not know falls back to.
///
/// Adding a language is a file there plus an id here and in `src/i18n.js` (the popup
/// lists exactly those ids); `npm run i18n:check` keeps the two lists honest.
pub const LANGUAGES: [&str; 2] = ["en", "ru"];
/// The language a fresh install - or a hand-edited file - starts in.
pub const DEFAULT_LANGUAGE: &str = LANGUAGES[0];

/// One of a handful of strings the *backend* has to say itself: the tray menu, the
/// native file dialogs. Everything else is translated by the pages.
///
/// A language this build knows is matched here; anything else gets English, which is
/// what the pages fall back to as well.
pub fn tr<'a>(language: &str, en: &'a str, ru: &'a str) -> &'a str {
    if language == "ru" {
        ru
    } else {
        en
    }
}

/// CSS custom properties the colour pickers may override.
///
/// These *are* the tokens `styles.css` reads, so a picker paints exactly what the
/// stylesheet paints - there is no second definition of "the window colour". A value
/// outside this list is dropped on load, so a hand-edited file cannot inject CSS.
pub const COLOR_TOKENS: [&str; 10] = [
    "--bg",
    "--surface",
    "--surface-2",
    "--topbar",
    "--border",
    "--text",
    "--accent",
    "--brand",
    "--tile",
    "--slider",
];

/// Wallpaper images live here, next to the settings file: one file per chosen image,
/// so two windows (and a restart) see the same picture.
pub fn wallpaper_dir() -> Option<PathBuf> {
    path()?.parent().map(|dir| dir.join("wallpapers"))
}

/// Deletes the pictures the app copied into its own folder.
///
/// The originals are the user's and are never touched: what goes is the copy that
/// was made when the picture was picked, because nothing in the settings points at
/// it any more.
fn remove_wallpaper_files() {
    let Some(dir) = wallpaper_dir() else {
        return;
    };
    for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
        let _ = std::fs::remove_file(entry.path());
    }
}

/// How many pixels the wallpaper may be blurred by, and how much of the window
/// colour is laid over it (percent).
pub const WALLPAPER_BLUR_MAX: u8 = 40;
pub const WALLPAPER_DIM_MAX: u8 = 85;
/// How the picture is made to fill the window: `cover` (fill and crop),
/// `contain` (the whole picture, bars at the sides), `stretch` (squash it to fit)
/// and `tile` (its own size, repeated). Mirrors the `<select>` in `settings.js`.
pub const WALLPAPER_FITS: [&str; 4] = ["cover", "contain", "stretch", "tile"];
/// Zoom on top of the fit, in percent (`100 ..= WALLPAPER_ZOOM_MAX`).
pub const WALLPAPER_ZOOM_MAX: u8 = 200;
/// Which part of the picture stays in view when the fit crops it ("choose the
/// borders of the image"): the nine `background-position` anchors.
pub const WALLPAPER_POSITIONS: [&str; 9] = [
    "center",
    "top",
    "bottom",
    "left",
    "right",
    "top left",
    "top right",
    "bottom left",
    "bottom right",
];
/// A picture the user picked is copied into [`wallpaper_dir`]; anything bigger than
/// this is refused instead of being turned into a data URL the size of a song.
const WALLPAPER_MAX_BYTES: u64 = 12 * 1024 * 1024;

/// How the application looks. Shared by both windows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Appearance {
    /// One of [`THEMES`].
    pub theme: String,
    /// One of [`ACCENTS`].
    pub accent: String,
    /// Tighter paddings and a shorter top bar.
    pub compact: bool,
    /// Per-token overrides, `--bg` -> `#101014`. Empty means "the theme decides",
    /// which is why removing a colour from the picker is a real reset.
    pub colors: BTreeMap<String, String>,
    /// File name inside [`wallpaper_dir`], `None` for the plain background.
    pub wallpaper: Option<String>,
    /// Blur radius of the picture, in pixels (`0 ..= WALLPAPER_BLUR_MAX`).
    pub wallpaper_blur: u8,
    /// How much the window colour covers the picture, in percent
    /// (`0 ..= WALLPAPER_DIM_MAX`) - the knob that keeps the text readable.
    pub wallpaper_dim: u8,
    /// One of [`WALLPAPER_FITS`]: how the picture fills the window. A photo is
    /// almost never the size of the window, and "it just sits there, small" is not
    /// a look anybody asked for.
    pub wallpaper_fit: String,
    /// Zoom on top of the fit, in percent (`100 ..= WALLPAPER_ZOOM_MAX`). `u32` so a
    /// hand-edited file with a silly number is clamped instead of breaking the parse.
    pub wallpaper_zoom: u32,
    /// One of [`WALLPAPER_POSITIONS`]: which part of the picture the crop keeps.
    pub wallpaper_position: String,
}

impl Default for Appearance {
    /// The untouched look: the first theme, the first accent, nothing overridden.
    fn default() -> Self {
        Self {
            theme: THEMES[0].to_string(),
            accent: ACCENTS[0].to_string(),
            compact: false,
            colors: BTreeMap::new(),
            wallpaper: None,
            wallpaper_blur: 12,
            wallpaper_dim: 45,
            wallpaper_fit: WALLPAPER_FITS[0].to_string(),
            wallpaper_zoom: 100,
            wallpaper_position: WALLPAPER_POSITIONS[0].to_string(),
        }
    }
}

impl Appearance {
    /// Unknown values become the defaults: a hand-edited file cannot leave a window
    /// with no `data-theme`, which is the one state the stylesheet has no answer to.
    pub fn sanitized(mut self) -> Self {
        if !THEMES.contains(&self.theme.as_str()) {
            self.theme = THEMES[0].to_string();
        }
        if !ACCENTS.contains(&self.accent.as_str()) {
            self.accent = ACCENTS[0].to_string();
        }
        self.colors = self
            .colors
            .into_iter()
            .filter(|(token, value)| {
                COLOR_TOKENS.contains(&token.as_str()) && is_hex_color(value)
            })
            .collect();
        // The wallpaper is a *file name* inside `wallpapers/`, never a path: the
        // field lives in a plain JSON file and `Path::join` with an absolute path
        // (or a `..` segment) reads any file on the disk otherwise
        // (SECURITY-AUDIT.md, S-7).
        self.wallpaper = self.wallpaper.filter(|name| is_plain_file_name(name));
        self.wallpaper_blur = self.wallpaper_blur.min(WALLPAPER_BLUR_MAX);
        self.wallpaper_dim = self.wallpaper_dim.min(WALLPAPER_DIM_MAX);
        if !WALLPAPER_FITS.contains(&self.wallpaper_fit.as_str()) {
            self.wallpaper_fit = WALLPAPER_FITS[0].to_string();
        }
        self.wallpaper_zoom = self.wallpaper_zoom.clamp(100, u32::from(WALLPAPER_ZOOM_MAX));
        if !WALLPAPER_POSITIONS.contains(&self.wallpaper_position.as_str()) {
            self.wallpaper_position = WALLPAPER_POSITIONS[0].to_string();
        }
        self
    }
}

/// The `--bg` a theme paints the window with.
///
/// Mirrors the `:root[data-theme=...]` blocks in `styles.css`: the window and the
/// webview behind the page are filled with it *before* the page exists, so the first
/// frames (and the gap while a borderless window is resized) match the theme instead
/// of the config's dark default. Duplicating these five values is deliberate - one
/// copy is CSS, the other has to be known by a process that has not run the
/// stylesheet yet - and both sit next to the theme list they belong to.
fn theme_background(theme: &str) -> &'static str {
    match theme {
        "midnight" => "#101218",
        "light" => "#eceef4",
        "true-dark" => "#000000",
        // `dark`, and whatever a hand-edited file invented: `:root` *is* the dark
        // theme, so an unknown id falls back to the same surface.
        _ => "#1a1b1e",
    }
}

impl Appearance {
    /// The colour the window is painted with before its page draws: the user's own
    /// `--bg` override when there is one, otherwise the theme's.
    pub fn background(&self) -> &str {
        self.colors
            .get("--bg")
            .map(String::as_str)
            .unwrap_or_else(|| theme_background(&self.theme))
    }
}

/// Paints the window (and the webview behind the page) with [`Appearance::background`].
///
/// Called at startup - before the window is shown, because the config's
/// `backgroundColor` is only the dark default - and again whenever the settings
/// change, so switching to the light theme cannot leave the window's own background
/// dark behind a resize.
pub fn paint_window_background(app: &AppHandle) {
    let (Some(window), Some(settings)) =
        (app.get_webview_window("main"), app.try_state::<Settings>())
    else {
        return;
    };

    let appearance = settings.get().appearance;
    let background = appearance.background();
    match background.parse::<tauri::window::Color>() {
        Ok(color) => {
            if let Err(err) = window.set_background_color(Some(color)) {
                eprintln!("[settings] window background: {err}");
            }
        }
        // `sanitized` already dropped anything that is not hex, so this is a bug, not
        // user input - say so instead of silently painting the default.
        Err(err) => eprintln!("[settings] window background {background}: {err}"),
    }
}

/// `#rgb`, `#rrggbb` or `#rrggbbaa` - the shapes `<input type="color">` produces.
///
/// Deliberately strict: the value ends up inside a `style.setProperty` call, and
/// "just any string" would be a hole in the wall for anyone editing the file.
fn is_hex_color(value: &str) -> bool {
    let Some(digits) = value.strip_prefix('#') else {
        return false;
    };
    matches!(digits.len(), 3 | 6 | 8) && digits.chars().all(|ch| ch.is_ascii_hexdigit())
}

/// True for a bare file name (`wallpaper.png`), false for anything that could
/// step out of the wallpapers folder (`..\..\x`, `C:\Windows\win.ini`, `a/b`).
fn is_plain_file_name(name: &str) -> bool {
    let path = Path::new(name);
    !name.is_empty()
        && !name.contains(['/', '\\', ':'])
        && path.components().count() == 1
        && path.file_name().is_some()
        && name != "."
        && name != ".."
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppSettings {
    pub appearance: Appearance,
    /// Named looks the user saved ("Neon", "Work"...). Stored in the file next to the
    /// live one, so a preset is one click away and needs no export step.
    pub presets: BTreeMap<String, Appearance>,
    /// Hotkeys that are not tied to a sound, keyed by action id (`toggle_track`).
    /// Stored as canonical text, so two spellings cannot claim one combination.
    pub bindings: BTreeMap<String, String>,
    /// One of [`LANGUAGES`]: what both windows and the tray menu speak. `serde(default)`
    /// gives a file written before this field existed the default language.
    pub language: String,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            appearance: Appearance::default(),
            presets: BTreeMap::new(),
            bindings: BTreeMap::new(),
            language: DEFAULT_LANGUAGE.to_string(),
        }
    }
}

impl AppSettings {
    /// The file without the look: every appearance field back to its default and the
    /// saved looks gone. Language, bindings and the startup entry are not appearance
    /// and stay - that is the difference between this and deleting the file.
    pub fn reset_appearance(mut self) -> Self {
        self.appearance = Appearance::default();
        self.presets.clear();
        self
    }
    /// Reads the file. A missing or broken file is not an error: the defaults are a
    /// usable application, and a settings file must never stop one from starting.
    pub fn load() -> Self {
        let Some(path) = path() else {
            return Self::default();
        };
        let Ok(text) = std::fs::read_to_string(path) else {
            return Self::default();
        };
        serde_json::from_str::<Self>(&text)
            .map(Self::sanitized)
            .unwrap_or_default()
    }

    /// Drops what cannot be used (a theme that does not exist, a combination that
    /// does not parse) so the rest of the application can trust the values.
    fn sanitized(mut self) -> Self {
        self.appearance = self.appearance.sanitized();
        if !LANGUAGES.contains(&self.language.as_str()) {
            self.language = DEFAULT_LANGUAGE.to_string();
        }
        self.presets = self
            .presets
            .into_iter()
            .map(|(name, look)| (name, look.sanitized()))
            .collect();
        self.bindings = self
            .bindings
            .into_iter()
            .filter_map(|(action, text)| Some((action, hotkey_text::parse(&text).ok()?.text())))
            .collect();
        self
    }

    /// Settings are small and written on every change, so a crash cannot lose them.
    ///
    /// Written through [`write_atomic`]: both windows (and a second instance, see
    /// `lib.rs`) save the same file, and a torn write would lose every setting at
    /// once.
    pub fn save(&self) {
        let Some(path) = path() else {
            return;
        };
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(text) = serde_json::to_string_pretty(self) {
            write_atomic(&path, &text);
        }
    }
}

/// Writes `text` to `path` through a sibling `.tmp` file and a rename.
///
/// A crash - or two processes writing at the same time - can then never leave a
/// truncated file behind: a reader sees either the old content or the new one,
/// never half of it.
pub fn write_atomic(path: &Path, text: &str) {
    let temp = path.with_extension("tmp");
    if std::fs::write(&temp, text).is_err() {
        // A read-only folder or a locked file: keep the previous behaviour so this
        // failure mode does not become a new one.
        let _ = std::fs::write(path, text);
        return;
    }
    if std::fs::rename(&temp, path).is_err() {
        let _ = std::fs::remove_file(&temp);
        let _ = std::fs::write(path, text);
    }
}

/// `%LOCALAPPDATA%\kenku\settings.json` - the folder the other two files use.
pub fn path() -> Option<PathBuf> {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("APPDATA").map(PathBuf::from))?;
    Some(base.join("kenku").join("settings.json"))
}

/// Event the pages listen to (`src/settings.js`).
pub const EVENT_CHANGED: &str = "settings-changed";

/// What the About tab needs; constant per build, so it is not stored anywhere.
#[derive(Debug, Clone, Serialize)]
pub struct AppInfo {
    pub name: &'static str,
    pub author: &'static str,
    pub version: &'static str,
    pub tagline: &'static str,
    /// Which window is asking (`dsp` / `soundboard`).
    pub window: &'static str,
    /// Where the file lives, so the user can find (and delete) it.
    pub path: String,
}

/// Everything the popup renders from, in one round trip.
#[derive(Debug, Clone, Serialize)]
pub struct Snapshot {
    pub appearance: Appearance,
    /// The saved looks, by name.
    pub presets: BTreeMap<String, Appearance>,
    pub bindings: BTreeMap<String, String>,
    /// The language both windows speak (`en`, `ru`, ...).
    pub language: String,
    /// Whether Windows starts Kenku at sign-in. Read live from the Run key
    /// (`crate::autostart`) rather than stored here: Task Manager can flip it too,
    /// and the tray's tick and this switch have to agree with what Windows will do.
    pub autostart: bool,
    /// `Some("user-writable")` when the startup entry points into a folder other
    /// programs can write to (`Downloads`, `Desktop`, `%TEMP%`, ...). The page
    /// turns the code into a sentence (SECURITY-AUDIT.md, S-18).
    pub autostart_risk: Option<&'static str>,
    pub app: AppInfo,
}

/// Answer to a binding change: the fresh map plus whatever the system refused
/// (a combination another application already owns). Only the panel can know that,
/// because only the panel registers hotkeys.
#[derive(Debug, Clone, Serialize)]
pub struct BindingResult {
    pub bindings: BTreeMap<String, String>,
    pub errors: Vec<String>,
}

/// Managed state: one in-memory copy, so both windows and every thread agree.
///
/// `window` is which side this process is (`dsp` / `soundboard`); the About tab uses
/// it, and it means the commands below can live here instead of being copied into
/// both binaries.
pub struct Settings {
    window: &'static str,
    inner: Mutex<AppSettings>,
}

impl Settings {
    pub fn new(window: &'static str) -> Self {
        Self {
            window,
            inner: Mutex::new(AppSettings::load()),
        }
    }

    pub fn get(&self) -> AppSettings {
        self.inner.lock().clone()
    }

    /// The popup's whole content.
    pub fn snapshot(&self) -> Snapshot {
        let settings = self.get();
        Snapshot {
            appearance: settings.appearance,
            presets: settings.presets,
            bindings: settings.bindings,
            language: settings.language,
            autostart: autostart::is_enabled(),
            autostart_risk: autostart::risk(),
            app: AppInfo {
                name: APP_NAME,
                author: APP_AUTHOR,
                version: APP_VERSION,
                tagline: APP_TAGLINE,
                window: self.window,
                path: path().map(|p| p.display().to_string()).unwrap_or_default(),
            },
        }
    }

    /// The language the windows (and the tray) speak right now.
    pub fn language(&self) -> String {
        self.inner.lock().language.clone()
    }

    /// Stores the language of both windows. The caller announces the change, which is
    /// what makes the other process - and this one's own pages - pick it up.
    pub fn set_language(&self, language: &str) -> Result<String, String> {
        if !LANGUAGES.contains(&language) {
            return Err(format!("Unknown language \"{language}\""));
        }
        let mut settings = self.inner.lock();
        settings.language = language.to_string();
        settings.save();
        Ok(settings.language.clone())
    }

    /// Stores and saves the appearance; the caller announces the change.
    pub fn set_appearance(&self, appearance: Appearance) -> Appearance {
        let mut settings = self.inner.lock();
        settings.appearance = appearance.sanitized();
        let stored = settings.appearance.clone();
        settings.save();
        stored
    }

    /// Remembers the current look under `name` (overwriting a preset of that name).
    pub fn save_preset(&self, name: &str) -> Result<(), String> {
        let name = name.trim();
        if name.is_empty() {
            return Err("Give the preset a name".to_string());
        }
        let mut settings = self.inner.lock();
        let look = settings.appearance.clone();
        settings.presets.insert(name.to_string(), look);
        settings.save();
        Ok(())
    }

    /// Switches to a saved look. A preset is a snapshot, including "no colour
    /// overrides" if that is how it was saved - it is not merged over the current one.
    pub fn apply_preset(&self, name: &str) -> Result<(), String> {
        let mut settings = self.inner.lock();
        let Some(look) = settings.presets.get(name).cloned() else {
            return Err(format!("No preset called \"{name}\""));
        };
        settings.appearance = look;
        settings.save();
        Ok(())
    }

    pub fn delete_preset(&self, name: &str) -> Result<(), String> {
        let mut settings = self.inner.lock();
        if settings.presets.remove(name).is_none() {
            return Err(format!("No preset called \"{name}\""));
        }
        settings.save();
        Ok(())
    }

    /// Binds (or clears, with `None`) an action hotkey.
    ///
    /// The text is validated here rather than by the caller: both windows go through
    /// this function, so a combination that reaches the file is one the panel can
    /// register. An unknown action is still stored under its name - the panel decides
    /// which actions it knows (`hotkeys::action_id`), and a newer version may know
    /// more of them than this one.
    pub fn set_binding(
        &self,
        action: &str,
        combination: Option<&str>,
    ) -> Result<AppSettings, String> {
        let mut settings = self.inner.lock();
        let text = match combination.map(str::trim).filter(|text| !text.is_empty()) {
            Some(text) => Some(hotkey_text::parse(text)?.text()),
            None => None,
        };
        match text {
            Some(text) => {
                settings.bindings.insert(action.to_string(), text);
            }
            None => {
                settings.bindings.remove(action);
            }
        }
        settings.save();
        Ok(settings.clone())
    }

    /// Adopts a picture the user picked: the file is copied into the app's own folder
    /// (so the look survives moving or deleting the original) and named after the copy.
    pub fn set_wallpaper(&self, source: &Path) -> Result<(), String> {
        let extension = source
            .extension()
            .and_then(|ext| ext.to_str())
            .map(|ext| ext.to_ascii_lowercase())
            .filter(|ext| matches!(ext.as_str(), "png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp"))
            .ok_or_else(|| "That file is not an image (png, jpg, webp, gif, bmp)".to_string())?;
        let bytes = std::fs::read(source).map_err(|err| format!("{}: {err}", source.display()))?;
        if bytes.len() as u64 > WALLPAPER_MAX_BYTES {
            return Err(format!(
                "That image is too big ({} MB, the limit is {} MB)",
                bytes.len() / (1024 * 1024),
                WALLPAPER_MAX_BYTES / (1024 * 1024)
            ));
        }
        let dir = wallpaper_dir().ok_or_else(|| "No settings folder".to_string())?;
        std::fs::create_dir_all(&dir).map_err(|err| format!("{}: {err}", dir.display()))?;
        // One picture at a time: the previous one has no reason to stay.
        for old in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            let _ = std::fs::remove_file(old.path());
        }
        let name = format!("wallpaper.{extension}");
        let target = dir.join(&name);
        std::fs::write(&target, &bytes).map_err(|err| format!("{}: {err}", target.display()))?;

        let mut settings = self.inner.lock();
        settings.appearance.wallpaper = Some(name);
        settings.save();
        Ok(())
    }

    /// Forgets the picture (the file goes too).
    pub fn clear_wallpaper(&self) {
        {
            let mut settings = self.inner.lock();
            settings.appearance.wallpaper = None;
            settings.save();
        }
        remove_wallpaper_files();
    }

    /// Deletes the look: every appearance setting back to its default, the saved looks
    /// removed and the copied wallpaper deleted. Language, bindings and the startup
    /// entry belong to the General tab and stay.
    ///
    /// The caller announces the change (`broadcast`), which is what makes both windows
    /// repaint with the defaults - and repaint their own window background.
    pub fn reset_appearance(&self) {
        {
            let mut guard = self.inner.lock();
            // The pure half (`AppSettings::reset_appearance`) is what the unit test
            // covers; this only stores the result.
            let cleared = guard.clone().reset_appearance();
            *guard = cleared;
            guard.save();
        }
        remove_wallpaper_files();
    }

    /// The picture as a `data:` URL, or `None` when there is none.
    ///
    /// A data URL rather than a file URL: the two windows are webviews with no
    /// filesystem access of their own, and the alternative (Tauri's asset protocol)
    /// would mean widening the security scope of both applications for a background.
    pub fn wallpaper_data_url(&self) -> Option<String> {
        let name = self.inner.lock().appearance.wallpaper.clone()?;
        // Defence in depth: `sanitized()` already dropped anything that is not a
        // bare file name, but this is the line that actually opens the file.
        if !is_plain_file_name(&name) {
            return None;
        }
        let bytes = std::fs::read(wallpaper_dir()?.join(&name)).ok()?;
        let mime = match name.rsplit_once('.').map(|(_, ext)| ext) {
            Some("jpg") | Some("jpeg") => "image/jpeg",
            Some("webp") => "image/webp",
            Some("gif") => "image/gif",
            Some("bmp") => "image/bmp",
            _ => "image/png",
        };
        Some(format!("data:{mime};base64,{}", base64(&bytes)))
    }

    /// Replaces the in-memory copy after the other window wrote the file.
    pub fn reload(&self) {
        *self.inner.lock() = AppSettings::load();
    }
}

/// Standard base64 (RFC 4648). Twenty lines instead of a dependency: the only thing
/// that goes through it is the wallpaper, once per window start.
fn base64(data: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let triple = ((chunk[0] as u32) << 16)
            | ((*chunk.get(1).unwrap_or(&0) as u32) << 8)
            | (*chunk.get(2).unwrap_or(&0) as u32);
        for index in 0..4 {
            if index <= chunk.len() {
                out.push(ALPHABET[((triple >> (18 - index * 6)) & 0x3F) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// Tells both windows that the file changed (best effort: the other one may not be
/// running). Each side has its own event, so neither can swallow the other's wake-up.
pub fn broadcast() {
    ipc::fire(ipc::SETTINGS_CHANGED_DSP);
    ipc::fire(ipc::SETTINGS_CHANGED_PANEL);
}

/// The event *this* window waits on (see [`broadcast`]).
fn changed_event(window: &str) -> &'static str {
    if window == "soundboard" {
        ipc::SETTINGS_CHANGED_PANEL
    } else {
        ipc::SETTINGS_CHANGED_DSP
    }
}

/// Re-reads the file whenever the change is announced, tells the page
/// (`settings-changed`) and runs the caller's side effect.
///
/// The panel uses that side effect to re-register its hotkeys: a binding edited
/// elsewhere has to take effect without touching the panel.
pub fn watch<F>(app: &AppHandle, on_change: F)
where
    F: Fn(&AppHandle) + Send + 'static,
{
    let handle = app.clone();
    let event = handle
        .try_state::<Settings>()
        .map(|state| changed_event(state.window))
        .unwrap_or(ipc::SETTINGS_CHANGED_DSP);
    ipc::listen(event, move || {
        if let Some(state) = handle.try_state::<Settings>() {
            state.reload();
        }
        let _ = handle.emit(EVENT_CHANGED, ());
        on_change(&handle);
    });
}

// --- Commands ----------------------------------------------------------------
//
// They live here rather than in the two binaries: they edit the file and nothing
// else, and `Settings` already knows which window is asking (`About` shows it).
// The panel adds one of its own - the action bindings, because it is the process
// that registers them and can report "already taken".

/// Everything the popup renders from.
#[tauri::command]
pub fn app_settings_snapshot(state: State<'_, Settings>) -> Snapshot {
    state.snapshot()
}

/// Stores the look and tells the other window to repaint.
#[tauri::command]
pub fn set_app_appearance(state: State<'_, Settings>, appearance: Appearance) -> Snapshot {
    state.set_appearance(appearance);
    broadcast();
    state.snapshot()
}

/// Deletes the whole look - theme, accent, colour overrides, wallpaper, density and
/// the saved looks - and tells both windows to repaint.
///
/// The General tab's settings (language, startup entry) and the panel's action
/// bindings are not appearance and are left alone. The page asks first: this is the
/// only command in the popup that throws work away.
#[tauri::command]
pub fn reset_app_appearance(state: State<'_, Settings>) -> Snapshot {
    state.reset_appearance();
    broadcast();
    state.snapshot()
}

/// Adds or removes the Windows startup entry.
///
/// The General tab's switch and the tray's "Автозагрузка" tick are the same thing:
/// both read the registry (`crate::autostart`), so flipping one here is enough -
/// `broadcast` wakes this window and the other one, and each repaints from the
/// registry it re-reads.
#[tauri::command]
pub fn set_app_autostart(state: State<'_, Settings>, enabled: bool) -> Result<Snapshot, String> {
    autostart::set_enabled(enabled)?;
    broadcast();
    Ok(state.snapshot())
}

/// Saves the current look under a name the user picks.
#[tauri::command]
pub fn save_app_preset(state: State<'_, Settings>, name: String) -> Result<Snapshot, String> {
    state.save_preset(&name)?;
    broadcast();
    Ok(state.snapshot())
}

/// Switches to a saved look.
#[tauri::command]
pub fn apply_app_preset(state: State<'_, Settings>, name: String) -> Result<Snapshot, String> {
    state.apply_preset(&name)?;
    broadcast();
    Ok(state.snapshot())
}

#[tauri::command]
pub fn delete_app_preset(state: State<'_, Settings>, name: String) -> Result<Snapshot, String> {
    state.delete_preset(&name)?;
    broadcast();
    Ok(state.snapshot())
}

/// Stores the language and tells the other window to repaint in it.
///
/// The pages keep the file as the source of truth, so this only writes it: the
/// announcement (`broadcast`) makes both windows re-read it, and the tray menu
/// repaints its own two entries from the same value.
#[tauri::command]
pub fn set_app_language(state: State<'_, Settings>, language: String) -> Result<Snapshot, String> {
    state.set_language(&language)?;
    broadcast();
    Ok(state.snapshot())
}

/// Opens a file picker, copies the picture into the app's folder and uses it.
///
/// Cancelling the dialog is not an error: the snapshot simply comes back unchanged.
#[tauri::command]
pub fn pick_wallpaper(state: State<'_, Settings>) -> Result<Snapshot, String> {
    // The dialog is drawn by Windows, so its two strings cannot come from a locale
    // file of the pages; `tr` is the small table that covers this kind of text.
    let language = state.language();
    let picked = rfd::FileDialog::new()
        .set_title(tr(
            &language,
            "Background image",
            "Фоновое изображение",
        ))
        .add_filter(
            tr(&language, "Images", "Изображения"),
            &["png", "jpg", "jpeg", "webp", "gif", "bmp"],
        )
        .pick_file();
    if let Some(path) = picked {
        state.set_wallpaper(&path)?;
        broadcast();
    }
    Ok(state.snapshot())
}

#[tauri::command]
pub fn clear_wallpaper(state: State<'_, Settings>) -> Snapshot {
    state.clear_wallpaper();
    broadcast();
    state.snapshot()
}

/// The picture as a `data:` URL; the page caches it until the name changes.
#[tauri::command]
pub fn app_wallpaper(state: State<'_, Settings>) -> Option<String> {
    state.wallpaper_data_url()
}



#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_a_usable_application() {
        let settings = AppSettings::default();
        assert_eq!(settings.appearance.theme, "dark");
        assert_eq!(settings.appearance.accent, "indigo");
        assert!(!settings.appearance.compact);
        assert!(settings.bindings.is_empty());
        assert_eq!(settings.language, "en", "English is what a fresh install speaks");
    }

    /// The Appearance tab's red button: the look and the saved looks go, everything
    /// that is not appearance (language, bindings, startup entry) stays.
    #[test]
    fn resetting_the_look_keeps_the_rest() {
        let mut settings = AppSettings::default();
        settings.appearance.theme = "true-dark".to_string();
        settings.appearance.accent = "rose".to_string();
        settings.appearance.compact = true;
        settings.appearance.colors.insert("--bg".to_string(), "#101014".to_string());
        settings.appearance.wallpaper = Some("wallpaper.png".to_string());
        settings.presets.insert("Neon".to_string(), settings.appearance.clone());
        settings.language = "ru".to_string();
        settings.bindings.insert("toggle_track".to_string(), "Ctrl+Alt+T".to_string());

        let cleared = settings.reset_appearance();

        assert_eq!(cleared.appearance, Appearance::default(), "the look is back to the defaults");
        assert!(cleared.presets.is_empty(), "the saved looks go with it");
        assert_eq!(cleared.language, "ru", "the language is not appearance");
        assert_eq!(
            cleared.bindings.get("toggle_track").map(String::as_str),
            Some("Ctrl+Alt+T"),
            "hotkeys are not appearance"
        );
    }

    /// A file written before the language existed still loads, and a language this
    /// build does not know lands on English instead of on a blank window.
    #[test]
    fn the_language_falls_back_to_english() {
        assert_eq!(LANGUAGES[0], DEFAULT_LANGUAGE);
        let old: AppSettings = serde_json::from_str(r#"{"appearance":{"theme":"light"}}"#)
            .expect("parse");
        assert_eq!(old.sanitized().language, DEFAULT_LANGUAGE);
        let unknown: AppSettings =
            serde_json::from_str(r#"{"language":"de","appearance":{"theme":"light"}}"#)
                .expect("parse");
        let settings = unknown.sanitized();
        assert_eq!(settings.language, DEFAULT_LANGUAGE);
        // ...but the rest of the file is kept.
        assert_eq!(settings.appearance.theme, "light");
        let russian: AppSettings =
            serde_json::from_str(r#"{"language":"ru"}"#).expect("parse");
        assert_eq!(russian.sanitized().language, "ru");
    }

    /// The three strings the backend has to say itself follow the same language.
    #[test]
    fn backend_texts_follow_the_language() {
        assert_eq!(tr("en", "Start with Windows", "Автозагрузка"), "Start with Windows");
        assert_eq!(tr("ru", "Start with Windows", "Автозагрузка"), "Автозагрузка");
        // An id this build does not know gets English, like the pages do.
        assert_eq!(tr("de", "Start with Windows", "Автозагрузка"), "Start with Windows");
    }

    #[test]
    fn the_window_background_follows_the_theme_and_an_override() {
        let mut look = Appearance {
            theme: "light".to_string(),
            ..Appearance::default()
        };
        assert_eq!(look.background(), "#eceef4", "the light theme's --bg");
        look.theme = "true-dark".to_string();
        assert_eq!(look.background(), "#000000");
        look.theme = "midnight".to_string();
        assert_eq!(look.background(), "#101218");
        look.theme = "dark".to_string();
        assert_eq!(look.background(), "#1a1b1e");
        // A colour picked by hand wins over every theme - `styles.css` says the same,
        // which is exactly why the window has to read it too.
        look.colors.insert("--bg".to_string(), "#123456".to_string());
        assert_eq!(look.background(), "#123456");
    }

    #[test]
    fn unknown_theme_and_accent_fall_back() {
        let appearance = Appearance {
            theme: "neon".to_string(),
            accent: "chartreuse".to_string(),
            compact: true,
            ..Appearance::default()
        }
        .sanitized();
        assert_eq!(appearance.theme, "dark", "unknown themes fall back");
        assert_eq!(appearance.accent, "indigo");
        // ...but the rest of the file is kept.
        assert!(appearance.compact);
    }

    #[test]
    fn colour_overrides_are_checked_against_the_token_list() {
        let parsed: AppSettings = serde_json::from_str(
            r##"{"appearance":{"colors":{"--bg":"#101014","--tile":"#ffffff","nope":"#000000","--text":"red; background:url(x)"}}}"##,
        )
        .expect("parse");
        let colors = parsed.sanitized().appearance.colors;
        assert_eq!(colors.get("--bg").map(String::as_str), Some("#101014"));
        assert_eq!(colors.get("--tile").map(String::as_str), Some("#ffffff"));
        assert!(!colors.contains_key("nope"), "unknown token dropped");
        assert!(!colors.contains_key("--text"), "a non-hex value dropped");
    }

    #[test]
    fn presets_are_sanitized_with_the_file() {
        let parsed: AppSettings = serde_json::from_str(
            r##"{"appearance":{"theme":"light"},"presets":{"Neon":{"theme":"midnight","colors":{"--accent":"#ff00ff","bad":"x"}},"Broken":{"theme":"nope"}}}"##,
        )
        .expect("parse");
        let settings = parsed.sanitized();
        let neon = settings.presets.get("Neon").expect("preset kept");
        assert_eq!(neon.theme, "midnight");
        assert_eq!(neon.colors.get("--accent").map(String::as_str), Some("#ff00ff"));
        assert!(!neon.colors.contains_key("bad"));
        assert_eq!(
            settings.presets.get("Broken").map(|look| look.theme.as_str()),
            Some("dark"),
            "a broken theme inside a preset falls back too"
        );
    }

    #[test]
    fn the_wallpaper_must_be_a_plain_file_name() {
        // The field sits in a plain JSON file and is joined onto the wallpapers
        // folder, so anything with a separator or a drive letter is dropped on load
        // (SECURITY-AUDIT.md, S-7).
        let traversal: AppSettings =
            serde_json::from_str(r#"{"appearance":{"wallpaper":"../../Desktop/secret.txt"}}"#)
                .expect("parse");
        assert_eq!(traversal.sanitized().appearance.wallpaper, None);

        let absolute: AppSettings =
            serde_json::from_str(r#"{"appearance":{"wallpaper":"C:\\Windows\\win.ini"}}"#)
                .expect("parse");
        assert_eq!(absolute.sanitized().appearance.wallpaper, None);

        let plain: AppSettings =
            serde_json::from_str(r#"{"appearance":{"wallpaper":"wallpaper.png"}}"#).expect("parse");
        assert_eq!(
            plain.sanitized().appearance.wallpaper.as_deref(),
            Some("wallpaper.png")
        );
    }

    #[test]
    fn wallpaper_fit_and_zoom_are_checked() {
        // A hand-edited or older file: an unknown fit falls back, zoom is clamped -
        // and a silly number must not make the whole file unreadable.
        let parsed: AppSettings = serde_json::from_str(
            r#"{"appearance":{"wallpaper_fit":"squish","wallpaper_zoom":400}}"#,
        )
        .expect("parse");
        let look = parsed.sanitized().appearance;
        assert_eq!(look.wallpaper_fit, "cover");
        assert_eq!(look.wallpaper_zoom, 200, "clamped to the maximum");

        let parsed: AppSettings = serde_json::from_str(
            r#"{"appearance":{"wallpaper_fit":"contain","wallpaper_zoom":20}}"#,
        )
        .expect("parse");
        let look = parsed.sanitized().appearance;
        assert_eq!(look.wallpaper_fit, "contain");
        assert_eq!(look.wallpaper_zoom, 100, "zoom cannot go below 100 %");
    }

    #[test]
    fn base64_matches_the_standard_encoding() {
        // Known vectors: this is the part that would silently corrupt a wallpaper.
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"foob"), "Zm9vYg==");
        assert_eq!(base64(b"fooba"), "Zm9vYmE=");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
    }

    #[test]
    fn bindings_are_normalized_and_bad_ones_dropped() {
        let parsed: AppSettings = serde_json::from_str(
            r#"{"bindings":{"toggle_track":"shift+ctrl+9","old_thing":"Ctrl+Banana"}}"#,
        )
        .expect("parse");
        let settings = parsed.sanitized();
        assert_eq!(
            settings.bindings.get("toggle_track").map(String::as_str),
            Some("Ctrl+Shift+9"),
            "stored canonically"
        );
        assert!(!settings.bindings.contains_key("old_thing"), "unparsable removed");
    }

    #[test]
    fn a_missing_section_falls_back_to_the_defaults() {
        // A file from before the popup existed, or a hand-written one.
        let parsed: AppSettings =
            serde_json::from_str(r#"{"appearance":{"theme":"light"}}"#).expect("parse");
        assert_eq!(parsed.appearance.theme, "light");
        assert_eq!(parsed.appearance.accent, "indigo");
        assert!(parsed.bindings.is_empty());
    }

    #[test]
    fn a_binding_is_normalized_before_it_is_compared() {
        // Two spellings of the same combination must produce one canonical string,
        // or the "one combination, one action" rule would be a lie.
        let canonical = |text: &str| {
            hotkey_text::parse(text)
                .map(|hotkey| hotkey.text())
                .unwrap_or_else(|err| panic!("{text}: {err}"))
        };
        assert_eq!(canonical("ctrl+shift+9"), canonical("Shift+Ctrl+9"));
        assert_eq!(canonical("ctrl+shift+9"), "Ctrl+Shift+9");
    }
}

