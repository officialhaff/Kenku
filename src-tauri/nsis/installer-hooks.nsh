; NSIS hooks for the Kenku setup and uninstaller
; (`bundle > windows > nsis > installerHooks` in `tauri.conf.json`).
;
; The uninstaller already asks one question - *Delete the application data* - and
; Tauri's own block for it removes the WebView2 profile
; (`%LOCALAPPDATA%\io.github.officialhaff.kenku`). Everything the *user*
; configured lives one directory over, in `%LOCALAPPDATA%\kenku`: `settings.json`,
; `routing.json`, `soundboard.json`, `presets/`, `vst-state/` and `wallpapers/`.
; Without this
; hook that folder survived an uninstall, so somebody who ticked the box to get
; rid of Kenku still had a settings file (and the wallpapers) on disk.
;
; The two variables used below are the template's own (`installer.nsi`):
;
;   * `$DeleteAppDataCheckboxState` - the check box on the uninstaller's
;     confirmation page. The `/DELETEAPPDATA` command line flag also sets it, so
;     an unattended `uninstall.exe /S /DELETEAPPDATA` wipes the data as well;
;   * `$UpdateMode` - set by `/UPDATE`. An update must never delete anything,
;     which is why Tauri guards its own block with the same pair.
;
; `SetShellVarContext current` is not optional: the app installs for all users
; (`installMode: perMachine`), so the uninstaller may be running with the "all
; users" shell context, where `$LOCALAPPDATA` does not point at the profile of
; the user who is uninstalling it. Tauri does the same around its own `RmDir`.
;
; `KENKU_DATA_DIR` exists so `scripts/check-nsis-hook.mjs` (`npm run nsis:check`)
; can point the macro at a throwaway folder and prove all three cases; the real
; setup never defines it and always gets the path below.

!ifndef KENKU_DATA_DIR
  !define KENKU_DATA_DIR "$LOCALAPPDATA\kenku"
!endif

!macro NSIS_HOOK_POSTUNINSTALL
  ${If} $DeleteAppDataCheckboxState = 1
  ${AndIf} $UpdateMode <> 1
    SetShellVarContext current
    ; `/r` takes the presets, the plugin state and the wallpapers with it: an
    ; orphaned `presets/` next to a deleted `settings.json` would be the worst of
    ; both worlds.
    ;
    ; Only *this* profile is cleaned: the uninstaller runs as whoever started it
    ; (usually the user who installed the app), so the data of *other* Windows
    ; users on the same machine stays where it is - deleting it would be both
    ; surprising and unreachable for us without enumerating profiles.
    RmDir /r "${KENKU_DATA_DIR}"
  ${EndIf}
!macroend
