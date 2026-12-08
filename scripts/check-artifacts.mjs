// Checks that every copy of a helper binary is the *same* build.
//
// Three places can hold `kenku-vst-host.exe` / `kenku-soundboard.exe`:
//   * `src-tauri/target/<profile>/`  - what cargo just built,
//   * `src-tauri/binaries/`          - what `tauri build` puts into the installer,
//   * `kenku-portable/`              - what the portable zip is made of.
//
// `scripts/stage-host.mjs` and `scripts/make-portable.mjs` copy from `target/` at
// different moments, so a local run can produce an installer and a portable zip
// with *different* helpers (`SECURITY-AUDIT.md`, S-18). In CI this script makes
// that a hard failure instead of a silent difference.
//
//   node scripts/check-artifacts.mjs [profile]     # release | fast | debug

import { createHash } from "node:crypto";
import { execFileSync } from "node:child_process";
import { existsSync, readFileSync, statSync } from "node:fs";
import { join } from "node:path";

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

if (mismatches > 0) {
  console.error(
    `[artifacts] ${mismatches} of ${compared} binaries differ - a release built now would ` +
      "ship different helpers in the installer and in the portable zip. Rebuild them all " +
      "(npm run build:host:release, npm run stage:host, npm run portable) and try again.",
  );
  process.exit(1);
}

console.log(`[artifacts] ${compared} binaries compared, all copies identical`);
