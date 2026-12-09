// Checks that every copy of a helper binary is the *same* build.
//
// Three places can hold `kenku-vst-host.exe` / `kenku-soundboard.exe`:
//   * `src-tauri/target/<profile>/`  - what cargo just built,
//   * `src-tauri/binaries/`          - what `tauri build` puts into the installer,
//   * `kenku-portable/`              - what the portable zip is made of.
//
// `scripts/stage-host.mjs` and `scripts/make-portable.mjs` copy from `target/` at
// different moments, so a hand-run build can produce an installer and a portable
// zip with *different* helpers (`SECURITY-AUDIT.md`, S-18). In CI this script
// makes that a hard failure instead of a silent difference.
//
// This is not theoretical: the release pipeline used to build the helpers with a
// plain `cargo build --release` and then run `tauri build`, which compiles with
// `tauri/custom-protocol` and `TAURI_CONFIG` - cargo recompiled all three
// executables, so `target/` no longer matched what had already been staged and
// copied. `npm run build` now compiles through the CLI, stages, and bundles with
// `tauri bundle` (no cargo), see `scripts/build-release.mjs`. If only `target`
// shows up in a mismatch, that order has been broken again.
//
//   node scripts/check-artifacts.mjs [profile]     # release | fast | debug

import { createHash } from "node:crypto";
import { execFileSync } from "node:child_process";
import { existsSync, readFileSync, readdirSync, statSync } from "node:fs";
import { basename, join } from "node:path";

const profile = process.argv[2] ?? "release";
const known = ["release", "fast", "debug"];
if (!known.includes(profile)) {
  console.error(`[artifacts] unknown profile '${profile}', expected ${known.join("|")}`);
  process.exit(1);
}

const root = process.cwd();
const exe = process.platform === "win32" ? ".exe" : "";
const NAMES = ["kenku", "kenku-vst-host", "kenku-soundboard"];

function targetTriple() {
  const out = execFileSync("rustc", ["-vV"], { encoding: "utf8" });
  const line = out.split(/\r?\n/).find((entry) => entry.startsWith("host:"));
  if (!line) throw new Error("could not read the host triple from `rustc -vV`");
  return line.slice("host:".length).trim();
}

const triple = targetTriple();
const digest = (path) => createHash("sha256").update(readFileSync(path)).digest("hex");

let mismatches = 0;
let compared = 0;

for (const name of NAMES) {
  const places = [
    ["target", join(root, "src-tauri", "target", profile, `${name}${exe}`)],
    ["binaries", join(root, "src-tauri", "binaries", `${name}-${triple}${exe}`)],
    ["portable", join(root, "kenku-portable", `${name}${exe}`)],
  ].filter(([, path]) => existsSync(path) && statSync(path).isFile());

  if (places.length < 2) {
    console.log(`[artifacts] ${name}: skipped (${places.length} copy found)`);
    continue;
  }

  const hashes = places.map(([label, path]) => [label, digest(path)]);
  const [firstLabel, firstHash] = hashes[0];
  const different = hashes.slice(1).filter(([, hash]) => hash !== firstHash);

  compared += 1;
  if (different.length === 0) {
    console.log(
      `[artifacts] ${name}: ${firstHash.slice(0, 12)}… in ${hashes.map(([label]) => label).join(", ")}`,
    );
    continue;
  }

  mismatches += 1;
  console.error(
    `[artifacts] ${name}: SHA-256 differs - ${firstLabel} (${firstHash.slice(0, 12)}…) vs ` +
      different.map(([label, hash]) => `${label} (${hash.slice(0, 12)}…)`).join(", "),
  );
}

// The installer is the fourth place a helper ends up (inside the NSIS archive),
// and the only one that cannot be compared byte for byte. Its timestamp is the
// check: an installer older than the executables `npm run portable` copies was
// built before the last link, so it does not wrap the current build - and the
// release would ship an installer and a zip from two different builds.
const bundleDir = join(root, "src-tauri", "target", profile, "bundle", "nsis");
const installers = existsSync(bundleDir)
  ? readdirSync(bundleDir).filter((name) => name.endsWith("-setup.exe"))
  : [];
if (installers.length === 0) {
  console.log(`[artifacts] no installer in ${bundleDir} - nothing to compare (npm run build writes one)`);
} else {
  // Newest wins: `bundle/nsis/` keeps the installers of earlier versions
  // (`target/` is cached between CI runs), and only the latest can wrap this build.
  const [installer] = installers
    .map((name) => join(bundleDir, name))
    .sort((a, b) => statSync(b).mtimeMs - statSync(a).mtimeMs);
  const installerName = basename(installer);
  const installerTime = statSync(installer).mtimeMs;
  // `kenku.exe` is not compared: the bundler patches it with bundle type
  // information, which rewrites the file, so its timestamp says nothing about
  // when the installer was compiled. The helpers are only ever read.
  const stale = NAMES.filter((name) => name !== "kenku")
    .map((name) => [name, join(root, "src-tauri", "target", profile, `${name}${exe}`)])
    .filter(([, path]) => existsSync(path) && statSync(path).mtimeMs > installerTime)
    .map(([name]) => `target/${profile}/${name}${exe}`);
  if (stale.length) {
    mismatches += 1;
    console.error(
      `[artifacts] ${installerName} is older than ${stale.join(", ")} - the installer does not ` +
        "wrap the executables the portable zip is made of",
    );
  } else {
    console.log(`[artifacts] ${installerName} is newer than the executables it wraps`);
  }
}

if (mismatches > 0) {
  console.error(
    `[artifacts] ${mismatches} of ${compared} binaries differ - a release built now would ` +
      "ship different helpers in the installer and in the portable zip.\n" +
      "[artifacts] Fix: `npm run build` (the Tauri CLI compiles, those bytes are staged, then " +
      "`tauri bundle` packages the installer) and then `npm run portable`. Two hand-made orders " +
      "create this: a plain `cargo build --release` before `tauri build` (different features, " +
      "`tauri/custom-protocol`) and using `tauri build` as the bundling step (it runs cargo again " +
      "and linking is not reproducible), so the staged helpers and `target/release` are different " +
      "links of the same code.",
  );
  process.exit(1);
}

console.log(`[artifacts] ${compared} binaries compared, all copies identical`);
