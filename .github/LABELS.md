# Labels used by the templates

The three issue forms set the type label themselves; the `area:*` one is added by
`.github/workflows/label-area.yml` from the **Area** dropdown, so a reporter effectively picks two tags
by filling in the form. Everything else (`needs-info`, `confirmed`, ...) is a maintainer decision.

Create the labels once - either in **Settings -> Labels -> New label**, or with the GitHub CLI
(`winget install GitHub.cli`, then `gh auth login`) from the repository root:

```powershell
gh label create "area:pipeline"  --color 1d76db --description "Voice pipeline: capture, built-in DSP, jitter buffer, monitor / cable destinations"
gh label create "area:dsp"       --color 0e8a16 --description "Built-in DSP effects rack (audio/dsp.rs, audio/effects.rs)"
gh label create "area:vst"       --color 5319e7 --description "VST2 hosting: kenku-vst-host, scanning, plugin windows, presets"
gh label create "area:soundboard" --color c2e0c6 --description "Soundboard panel: library, decoding, hotkeys, mic passthrough"
gh label create "area:settings"  --color bfd4f2 --description "Settings, appearance, wallpaper, language"
gh label create "area:windows"   --color fef2c0 --description "Window, title bar, tray, autostart, fade / hook"
gh label create "area:installer" --color fbca04 --description "Installer, portable zip, release workflow"
gh label create "area:build"     --color b60205 --description "cargo / npm scripts, tests, build profiles"
gh label create "area:docs"      --color 006b75 --description "README, CONTRIBUTING and everything the project documents about itself"
gh label create "needs-info"     --color e4e669 --description "Waiting for the reporter: diagnostics or setup missing"
gh label create "needs-repro"    --color f9d0c4 --description "Not reproduced yet"
gh label create "confirmed"      --color 0052cc --description "Reproduced by a maintainer"
gh label create "regression"     --color e11d21 --description "Worked in an earlier release"
```

`--force` on an existing name updates its colour and description instead of failing.

## Type labels (set by the forms)

`bug`, `enhancement` and `question` are GitHub's own defaults, so they exist in a fresh repository -
recreate them if they were deleted (`gh label create bug --color d73a4a --description "Something is not working"`).

| Label | Form | Meaning |
| --- | --- | --- |
| `bug` | Bug report | Something in the app misbehaves (audio glitch, plugin that will not load, window acting up) |
| `enhancement` | Feature request | A new effect, setting, workflow or a change in behaviour |
| `question` | Setup help | "How do I route this", not a defect |
| `documentation` | - | README / reports / comments only |
| `good first issue`, `help wanted` | - | Maintainer's invitation, never set by a template |

## Area labels (set by the labeler)

| Label | Comes from the Area answer that contains |
| --- | --- |
| `area:pipeline` | `Voice pipeline` |
| `area:dsp` | `DSP effects` |
| `area:vst` | `VST2` |
| `area:soundboard` | `Soundboard` |
| `area:settings` | `Settings` |
| `area:windows` | `Window, tray` |
| `area:installer` | `Installer` |
| `area:build` | `Building from source` |
| `area:docs` | `Documentation` |

The **Setup help** form asks for a goal instead of an area ("Send the changed voice to Discord", ...), so
its issues only carry `question` - add an `area:*` by hand if it turns out to be a real defect.

## Triage labels (maintainers)

| Label | When |
| --- | --- |
| `needs-info` | The report has no version, no devices or no diagnostics - ask, then close after two weeks of silence |
| `needs-repro` | The steps do not reproduce on a second machine; ask for the exact plugin / sample rate / buffer |
| `confirmed` | Reproduced; the issue is ready to be worked on |
| `regression` | The report names a version where it still worked (`Did it work in an older version?`) |
| `duplicate`, `invalid`, `wontfix` | Default labels; keep the wording in a comment human ("VST3 cannot be hosted by the `vst` crate" rather than a bare `wontfix`) |

Renaming any of these means editing the matching `name`/`labels`/`case` in
`.github/ISSUE_TEMPLATE/*.yml` and `.github/workflows/label-area.yml` as well.
