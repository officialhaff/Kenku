<!--
Thanks for the patch. Keep this body short - it is read before the diff.
Delete the sections that do not apply; leave the checkboxes, they are the review list
(each one is a rule from the README, not a formality).
-->

## What and why

<!-- One or two sentences: what changes, and which problem it fixes. -->

Closes #

## Type of change

- [ ] Bug fix
- [ ] Feature / changed behaviour
- [ ] A new built-in DSP effect
- [ ] VST host (`kenku-vst-host`, wire protocol, plugin windows)
- [ ] Soundboard panel (`kenku-soundboard`)
- [ ] UI (`src/*.html`, CSS, i18n keys)
- [ ] Build, dependencies, release workflow
- [ ] Documentation only

## What changed

<!--
Bullets. Name the files worth reading first, and say when a part is mechanical (a rename, a reformat)
so it is not reviewed line by line.
-->

-

## How it was tested

| What | Result |
| --- | --- |
| `cargo test` (in `src-tauri`) | |
| `cargo test --bin kenku-soundboard` | |
| `npm run i18n:check` | |
| Manual: microphone -> DSP -> monitor, 48 kHz | |
| Manual: microphone -> virtual cable, the other app records it | |
| Manual: with a VST2 plugin in the rack | |

<!--
Add what the table misses: the sample rate and buffer size you used, `cargo test --test real_sinks`,
the opt-in tests (`KENKU_TEST_VST`, `KENKU_TEST_INPUT` / `_MONITOR` / `_CABLE`), or an honest
"unit tests only - no real audio hardware here".
-->

## Review checklist

- [ ] **Real-time safety:** nothing but ring-buffer copies and fixed-size blocks runs on a device callback - no allocation, no locking, no logging on the audio thread (README rules 1 and 3; `audio/engine.rs`).
- [ ] **Frame alignment:** interleaved audio is moved in whole frames only; no partial frames, no permanent L/R drift (rule 2).
- [ ] **Latency:** a new stage or effect reports its cost through `latency_samples()` / `dsp_status`, and the number is stated above or in the README.
- [ ] **Bypass:** with the DSP effects card switched off, or with the effect removed, the signal stays bit-exact.
- [ ] **Process boundary:** a crash in the VST host or the panel still cannot take the voice down; if `shared::PROTOCOL_VERSION` changed, both binaries are rebuilt and the release workflow builds both.
- [ ] **i18n:** every new user-visible string is a key in `src/locales/en.js` **and** `src/locales/ru.js`, with `data-i18n*` where it belongs; `npm run i18n:check` passes. Backend error strings stay English on purpose.
- [ ] **Docs:** a new or moved module is in the README `Layout` table, and user-visible behaviour is documented next to whatever already documents it.
- [ ] **Dependencies:** a new crate or crate feature is pure Rust (no C toolchain, no downloaded model), its license is on the allowlist (MIT / Apache-2.0 / BSD / MPL-2.0 / ISC / Zlib / Unicode / CC0 - never GPL or AGPL, see `CONTRIBUTING.md`), and it is justified under Notes.
- [ ] **Tests:** `cargo test` passes and the new behaviour is covered (DSP, ring buffers, the pipeline worker, the panel's library and hotkeys).
- [ ] **Diff hygiene:** no unrelated reformatting, and no version bumps - the release workflow stamps `X.Y.Z` from the tag.

## Screenshots / recordings

<!--
UI changes: before and after, in both `Dark` and `True Dark` (the one theme that spends exactly two
colours), and in both languages if a longer Russian label can overflow the row.
-->

## Notes for reviewers

<!-- Anything surprising, a follow-up you deliberately left out, or a number that looks wrong. -->
