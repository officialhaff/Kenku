// Stages the out-of-process VST host where Tauri's bundler expects external
// binaries: `<dir>/<name>-<target-triple>[.exe]`.
//
// Without this the installer would only contain kenku.exe: the app would start,
// but the VST stage would be disabled ("host not found") on the installed
// machine, because `kenku-vst-host.exe` has to sit next to the app binary.
// `tauri-build` also validates the file, so every build (including `tauri dev`)
// needs it to be staged first.
//
// Usage: node scripts/stage-host.mjs [release|fast|debug] [--touch]
//   --touch  create an empty placeholder instead of failing when the build
//            output does not exist yet (used by CI: `tauri-build` validates
//            `bundle.externalBin` while compiling *this same package*, i.e.
//            before the helper binary has been produced).

import { copyFileSync, existsSync, mkdirSync, statSync, writeFileSync } from "node:fs";
import { execFileSync } from "node:child_process";
import { join } from "node:path";

const args = process.argv.slice(2);
const touch = args.includes("--touch");
const root = process.cwd();
const profile = args.find((arg) => !arg.startsWith("--")) ?? "release";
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
const dir = join(root, "src-tauri", "binaries");
const destination = join(dir, `kenku-vst-host-${targetTriple()}${exe}`);

if (!existsSync(source)) {
  if (touch) {
    mkdirSync(dir, { recursive: true });
    writeFileSync(destination, "");
    console.log(`[stage-host] placeholder -> ${destination} (replaced once the helper is built)`);
    process.exit(0);
  }
  console.error(
    `[stage-host] ${source} is missing.\n` +
      `[stage-host] build it first: npm run build:host` +
      (profile === "debug" ? "" : ` (or --profile ${profile})`),
  );
  process.exit(1);
}

const size = statSync(source).size;
if (size < 64 * 1024) {
  // Guards against publishing a placeholder or a truncated build.
  console.error(`[stage-host] ${source} is only ${size} bytes - that is not a real binary`);
  process.exit(1);
}

mkdirSync(dir, { recursive: true });
copyFileSync(source, destination);

const kb = Math.round(size / 1024);
console.log(`[stage-host] ${profile} -> ${destination} (${kb} KB)`);
