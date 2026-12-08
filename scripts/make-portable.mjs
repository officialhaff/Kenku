// Assembles `kenku-portable/`: the three executables next to the two license
// texts and the third-party notices, zipped as
// `kenku-portable-<version>-win64.zip`.
//
// This is the "unzip it and run kenku.exe" distribution, and the safety net the
// README promises: a clean `src-tauri/target` never leaves you without a working
// copy of the last release build. The release workflow runs this very script
// (`npm run portable`), so a local folder cannot drift from the published zip -
// the file list and the archive layout are one implementation.
//
// Everything is copied out of `src-tauri/target/<profile>/`, i.e. it builds
// nothing: run `npm run build:host:release` for the helpers and `npm run build`
// for helpers + app + installer first. `tauri build` leaves the app binary
// there too, so after a normal build this is a pure copy step and takes a
// second.
//
// Usage: node scripts/make-portable.mjs [release|fast|debug] [--no-zip]
//   --no-zip  only refresh the folder and leave an existing archive alone

import { copyFileSync, existsSync, mkdirSync, readFileSync, readdirSync, rmSync, statSync } from "node:fs";
import { execFileSync } from "node:child_process";
import { join } from "node:path";

const args = process.argv.slice(2);
const noZip = args.includes("--no-zip");
const root = process.cwd();
const profile = args.find((arg) => !arg.startsWith("--")) ?? "release";
const known = ["release", "fast", "debug"];
const exe = process.platform === "win32" ? ".exe" : "";

// The three executables, in the order a user meets them: the app, the process
// that hosts VST2 plugins, the sound panel. All three have to sit in one folder
// - `kenku.exe` finds its helpers next to itself.
const BINARIES = ["kenku", "kenku-vst-host", "kenku-soundboard"];
// Files that have to travel with them: the tree is MIT OR Apache-2.0 and both
// texts plus the generated notices are how a copy that leaves the repository
// stays compliant.
const TEXTS = ["LICENSE-MIT", "LICENSE-APACHE", "THIRD-PARTY-LICENSES.md"];

if (!known.includes(profile)) {
  console.error(`[portable] unknown profile '${profile}', expected ${known.join("|")}`);
  process.exit(1);
}

// The version in the archive name comes from `package.json` -
// `scripts/set-version.mjs` keeps it equal to the tag, the crate and
// `tauri.conf.json`, so the zip always matches the exe metadata.
const version = JSON.parse(readFileSync(join(root, "package.json"), "utf8")).version;
const source = join(root, "src-tauri", "target", profile);
const target = join(root, "kenku-portable");
const archive = `kenku-portable-${version}-win64.zip`;

function megabytes(bytes) {
  return `${(bytes / (1024 * 1024)).toFixed(2)} MB`;
}

// --- 1. Everything has to be there ------------------------------------------
// Fail before touching the folder: a half-filled `kenku-portable/` looks like a
// release and would hide the real problem. The size floor also catches a
// placeholder or a truncated build (same guard as `stage-host.mjs`).
const missing = [];
for (const name of BINARIES) {
  const file = join(source, `${name}${exe}`);
  if (!existsSync(file)) {
    missing.push(file);
    continue;
  }
  const size = statSync(file).size;
  if (size < 64 * 1024) {
    console.error(`[portable] ${file} is only ${size} bytes - that is not a real binary`);
    process.exit(1);
  }
}

if (missing.length) {
  console.error(
    `[portable] missing:\n  ${missing.join("\n  ")}\n` +
      "[portable] build them first: npm run build:host:release (and npm run build for kenku.exe)",
  );
  process.exit(1);
}

for (const name of TEXTS) {
  if (!existsSync(join(root, name))) {
    console.error(`[portable] ${name} is missing from the repository root`);
    process.exit(1);
  }
}

// --- 2. Replace the folder wholesale ----------------------------------------
// CI always starts from an empty directory, so delete first instead of copying
// over the top: a leftover `kenku-vst-host.exe` from an older release would
// otherwise sit next to the new one and disagree with it over the wire
// protocol (`shared::PROTOCOL_VERSION`).
rmSync(target, { recursive: true, force: true });
mkdirSync(target, { recursive: true });

// --- 3. Copy ----------------------------------------------------------------
for (const name of BINARIES) {
  const from = join(source, `${name}${exe}`);
  const to = join(target, `${name}${exe}`);
  copyFileSync(from, to);
  // The timestamp is the build time, i.e. it says how old the copy really is.
  const { size, mtime } = statSync(from);
  console.log(
    `[portable] ${name}${exe} -> ${to} (${megabytes(size)}, built ${mtime.toLocaleString()})`,
  );
}

for (const name of TEXTS) {
  const from = join(root, name);
  const to = join(target, name);
  copyFileSync(from, to);
  console.log(`[portable] ${name} -> ${to} (${megabytes(statSync(from).size)})`);
}

// --- 4. The archive ---------------------------------------------------------
// `Compress-Archive -Path kenku-portable` puts the folder itself into the zip
// (entries read `kenku-portable/kenku.exe`), which is the layout README.md and
// the release notes describe. Node has no zip writer in its standard library
// and this project deliberately has no dependencies beyond the Tauri CLI, hence
// PowerShell.
if (noZip || process.platform !== "win32") {
  console.log(
    `[portable] ${noZip ? "--no-zip" : "not Windows"}: skipped ${archive}, the folder is ready`,
  );
} else {
  const path = join(root, archive);
  rmSync(path, { force: true }); // -Force on its own has been patching archives in place
  try {
    execFileSync(
      "powershell",
      [
        "-NoProfile",
        "-NonInteractive",
        "-Command",
        // `$ProgressPreference` keeps Compress-Archive from painting a progress
        // bar into the CI log (PowerShell 5.1 writes it even in a pipeline).
        `$ProgressPreference = 'SilentlyContinue'; ` +
          `Compress-Archive -Path 'kenku-portable' -DestinationPath '${archive}' -Force`,
      ],
      { cwd: root, stdio: "inherit" },
    );
  } catch (error) {
    console.error(`[portable] Compress-Archive failed (${error.message}); the folder is ready`);
    process.exit(1);
  }
  console.log(`[portable] ${archive} (${megabytes(statSync(path).size)})`);
}

console.log(`[portable] ${readdirSync(target).length} files in ${target}`);
