# Security policy

Kenku is a desktop voice changer that loads third-party native code (VST2
plugins) and captures a microphone, so security reports are taken seriously and
answered quickly.

## Supported versions

Only the latest release gets fixes. If you are on an older build, update first:
the fixes ship as a new tag (`vX.Y.Z`), never as a patched old binary.

| Version | Supported |
|---|---|
| latest release | yes |
| anything older | no - please reproduce on the latest release |

## How to report

**Do not open a public issue for a vulnerability.** Use either of these:

1. GitHub's private advisory form:
   <https://github.com/officialhaff/Kenku/security/advisories/new>
2. E-mail: `security@` + the repository owner's domain as listed in the profile.

Please include: the version (`About` tab or the exe's properties), what you did,
what happened, and - if you have one - a proof of concept. Russian or English is
fine.

## What to expect

* **Acknowledgement** within 3 working days.
* **An assessment** (severity + whether it is in scope) within 10 working days.
* **A fix and a release** for anything that is exploitable, as soon as it is
  practical; the advisory is published together with the release, and you are
  credited unless you ask not to be.

## Scope

In scope:

* the application itself (`kenku.exe`, `kenku-vst-host.exe`,
  `kenku-soundboard.exe`), its installer and the portable zip;
* the IPC surface (anything a page or a local process can make the app do);
* the way the app handles untrusted input: plugin DLLs, presets, sound files,
  wallpapers, `settings.json`/`soundboard.json`/`routing.json`;
* the release pipeline (workflows, artefact integrity).

Out of scope:

* **a malicious plugin you chose to load** - loading a VST is loading native
  code, that is the product. (What *is* in scope: a plugin being loaded without
  your action, e.g. from a preset or a network share.)
* crashes that need a hand-crafted file but cannot do anything beyond stopping
  the app, unless they are reachable from another process;
* findings that require the attacker to already have code execution as the same
  user (they can read/write the same files anyway);
* third-party dependencies: report those upstream, but tell us so we can bump.

## Hardening already in place

`SECURITY-AUDIT.md` in the repository root describes the audit behind these
measures (S-1…S-20), including what is deliberately *not* defended against:

* strict CSP in both windows, no `opener`/`fs`/`shell` permissions;
* plugin paths are validated (absolute, local disk, real VST2 export) and presets
  may only restore plugins you have picked yourself at least once;
* per-session shared memory names, validated headers, no `PATH` in the DLL search
  order, no parent-directory search for helper binaries;
* `asInvoker` manifest (a UAC shim cannot elevate the app), Control Flow Guard;
* `cargo audit` / `cargo deny` / `npm audit` enforced in CI, actions pinned by
  commit.

## Verifying a download

Every release ships `SHA256SUMS.txt` next to the installer and the portable zip:

```powershell
Get-FileHash .\Kenku_<version>_x64-setup.exe -Algorithm SHA256
Select-String -Path .\SHA256SUMS.txt -Pattern 'setup'
```

The binaries are not Authenticode-signed yet (`SECURITY-AUDIT.md`, S-3), so the
checksum in the release notes is the only integrity check - compare it against a
second source if you can (a mirror, the release page you did not download from).
