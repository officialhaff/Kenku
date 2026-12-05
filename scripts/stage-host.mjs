// Stages the out-of-process VST host where Tauri's bundler expects external
// binaries: `<dir>/<name>-<target-triple>[.exe]`.
//
// Without this the installer would only contain kenku.exe: the app would start,
// but the VST stage would be disabled ("host not found") on the installed
// machine, because `kenku-vst-host.exe` has to sit next to the app binary.
// `tauri-build` also validates the file, so every build (including `tauri dev`)
// needs it to be staged first.
//
// Usage: node scripts/stage-host.mjs [release|fast|debug]   (default: release)

import { copyFileSync, existsSync, mkdirSync, statSync } from "node:fs";
import { execFileSync } from "node:child_process";
import { join } from "node:path";

const root = process.cwd();
const profile = process.argv[2] ?? "release";
const known = ["release", "fast", "debug"];
const exe = process.platform === "win32" ? ".exe" : "";

if (!known.includes(profile)) {
  console.error(`[stage-host] unknown profile '${profile}', expected ${known.join("|")}`);
  process.exit(1);
}

function targetTriple() {
  // `rustc -vV` is the only source that cannot get out of sync with the build.
  const out = execFileSync("rustc", ["-vV"], { encoding: "utf8" });
  const line = out.split(/\r?\n/).find((l) => l.startsWith("host:"));
  if (!line) throw new Error("could not read the host triple from `rustc -vV`");
  return line.slice("host:".length).trim();
}

const source = join(root, "src-tauri", "target", profile, `kenku-vst-host${exe}`);
if (!existsSync(source)) {
  console.error(
    `[stage-host] ${source} is missing.\n` +
      `[stage-host] build it first: npm run build:host` +
      (profile === "debug" ? "" : ` (or --profile ${profile})`),
  );
  process.exit(1);
}

const dir = join(root, "src-tauri", "binaries");
mkdirSync(dir, { recursive: true });
const destination = join(dir, `kenku-vst-host-${targetTriple()}${exe}`);
copyFileSync(source, destination);

const kb = Math.round(statSync(destination).size / 1024);
console.log(`[stage-host] ${profile} -> ${destination} (${kb} KB)`);
