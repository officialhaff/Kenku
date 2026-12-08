# Contributing to Kenku

Kenku is a Windows-only Tauri + Rust voice changer: three executables (`kenku`, `kenku-vst-host`,
`kenku-soundboard`), a real-time audio pipeline and a vanilla HTML/CSS/JS UI. The
[README](README.md) is the reference for how all of it fits together - read
[How the audio path is built](README.md#how-the-audio-path-is-built-and-why-it-no-longer-crackles) and
[Layout](README.md#layout) before touching audio code.

## Issues

Use the forms in `.github/ISSUE_TEMPLATE` - they ask for the version, the devices, the diagnostics the
DSP window already shows, and they tag the issue for you:

* **Bug report** - something misbehaves;
* **Feature request** - an effect, a setting, a workflow;
* **Setup help** - routing into Discord/OBS, a hotkey, a device.

Two limits are decisions, not bugs, and are answered as such: **VST3 cannot be hosted** (the `vst` crate
speaks VST2) and **the soundboard cannot decode Opus** (no Opus decoder in `symphonia`). Everything else
is worth an issue.

## Getting a build

| Requirement | Notes |
| --- | --- |
| Rust stable, MSVC target | `rustup default stable-x86_64-pc-windows-msvc` |
| Visual Studio Build Tools (C++ workload) | the linker; `cargo` needs it |
| Node 20+ | only for the Tauri CLI and the scripts in `scripts/` |
| VB-CABLE (optional) | needed only to test the virtual-cable destination |

```powershell
npm install
npm run dev        # builds kenku-vst-host + kenku-soundboard, then `tauri dev`
```

`cargo run` and plain `npm run tauri dev` build **only the default binary**, so the VST host and the panel
are missing and the app reports `host: not found`. The other profiles (`dev:fast`, `dev:release`) and the
installer build are in [Running it](README.md#running-it-and-picking-an-optimization-level).

## Tests

```powershell
cd src-tauri
cargo test                          # DSP, ring buffers, the pipeline worker, the sinks
cargo test --bin kenku-soundboard   # the panel: library, decoding, hotkeys - no device needed
cargo test --test vst_plugin_smoke  # opt-in, KENKU_TEST_VST=<path to a real .dll>
cargo test --test real_sinks        # opt-in, real devices:
#   KENKU_TEST_INPUT / KENKU_TEST_MONITOR / KENKU_TEST_CABLE
cd ..
npm run i18n:check                  # every language has every key, placeholders match, no leftovers
npm run notices:check               # THIRD-PARTY-LICENSES.md still matches Cargo.lock
cargo deny check --manifest-path src-tauri/Cargo.toml   # deny.toml: licenses, bans, sources
```

`real_sinks` opens the physical endpoints at unity gain - point `KENKU_TEST_MONITOR` at something silent
(S/PDIF, an HDMI output without speakers) when you run it unattended.

## House rules the review checks

The full list is in the README; these are the ones that come up in every patch:

1. **Nothing heavy on a device callback** - ring-buffer copies and fixed-size blocks only. The denoiser,
   the pitch shifter and the VST round trip live on the worker thread.
2. **Whole frames only** - a partial frame shifts L/R permanently and turns the output into noise.
3. **A plugin always gets a full block** - a partial buffer with stale samples makes it run fast.
4. **Effects are 1:1 per channel, byte-exact when bypassed**, and they report their latency through
   `latency_samples()` / `dsp_status`.
5. **Pure Rust, no C toolchain, no downloaded models, no extra DLLs** next to `kenku.exe`. A new crate has
   to justify itself in the PR.
6. **Every user-visible string is a key** in `src/locales/en.js` *and* `src/locales/ru.js`;
   `npm run i18n:check` enforces it. Backend error strings stay English on purpose - they are diagnostics.
7. **The README's `Layout` table grows with the code** - a new module is added there in the same PR.
8. **Nothing foreign runs on the UI thread**, and nothing new starts a second plugin instance: the host
   process owns every plugin on one thread.
9. **A dependency change regenerates the notices** - `npm run notices`, then commit
   `THIRD-PARTY-LICENSES.md`. `cargo deny check` (the `deny.toml` policy) fails first if the new crate's
   license is not on the allowlist, which is the whole point of the allowlist.
   Dependabot cannot run the generator (its config has no post-update hook), so a bot PR shows
   `notices:check` as failed-but-allowed and `.github/workflows/notices.yml` refreshes the file on
   `main` right after the merge - you do not have to fix it by hand.

## Adding a built-in effect

1. a variant in `EffectKind` and a parameter table (`ParamSpec`) in `audio/effects.rs`;
2. a `DspEffect` implementation in the same file (sample-accurate, 1:1 per channel, bit-exact bypass);
3. tests next to the existing `dfn_*` / effect tests, and the latency it adds in the README notes.

The chain, the picker, the generated sliders and the presets pick the effect up with no further changes.

## Adding a language

1. copy `src/locales/en.js` to `src/locales/<id>.js` and translate the values;
2. add `{ id, label }` to `LANGUAGES` in `src/i18n.js` (`label` is the language's own name);
3. add the id to `LANGUAGES` in `src-tauri/src/app_settings.rs` (that file validates `settings.json`).

## Branches, commits, pull requests

* Branch off `main` - `fix/vst-editor-deadlock`, `feat/limiter-effect`, `docs/readme-routing`. There are no
  long-lived branches besides `main`.
* Commit messages match the existing log: lowercase, present tense, one line - `add mono source support for
  ASIO drivers`. A version bump is its own commit (`version 2.1.0`) and is normally done by the release
  workflow from a tag, not by hand in a feature PR.
* One topic per pull request. Fill in `.github/PULL_REQUEST_TEMPLATE.md`; its checklist is what a reviewer
  walks through, and "not tested on real hardware" is a valid answer as long as it is said out loud.
* Releases are tags (`vX.Y.Z` on `main`), built by `.github/workflows/release.yml`; see
  [Releasing](README.md#releasing).

## Licensing of contributions

Kenku is dual-licensed under `MIT OR Apache-2.0` ([`LICENSE-MIT`](LICENSE-MIT),
[`LICENSE-APACHE`](LICENSE-APACHE)). There is no CLA: by opening a pull request you agree that your
contribution is licensed under those same two licenses, so it can be merged, shipped in the installer and
reused without a second signature. If your employer owns your work, check that you are allowed to
contribute it. A DCO sign-off (`git commit -s`) is welcome but not required.

A new dependency has to fit that picture: MIT, Apache-2.0, BSD-2/3-Clause, MPL-2.0, ISC, Zlib, Unicode or
CC0 - **no GPL or AGPL anywhere in the tree**, or the dual license stops being true for the binaries.

## What will not be merged

* VST3 support or an Opus decoder bolted onto the current crates;
* anything that runs per sample on the device callback, allocates or locks there;
* a dependency that needs a C toolchain, downloads a model at runtime or ships a DLL;
* loading a plugin (`LoadLibrary`) outside the host process - that is why the scanner reads the PE export
  table instead;
* a second i18n stack in Rust, or translated backend error strings;
* unrelated reformatting in the same PR as a fix.
