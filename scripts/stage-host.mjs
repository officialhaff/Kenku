// Stages the out-of-process helpers where Tauri's bundler expects external
// binaries: `<dir>/<name>-<target-triple>[.exe]`.
//
// Two helpers are staged:
//   * `kenku-vst-host`  - hosts the VST2 plugins (a crashing plugin cannot take
//     the app down);
//   * `kenku-soundboard` - the sound panel, a second Tauri application with its
//     own window, WebView2 profile and audio streams.
//
// Without this the installer would only contain kenku.exe: the app would start,
// but the VST panel would report "host: not found" and the Soundboard tab would
// fail to find the panel on the installed machine.
// `tauri-build` also validates every `bundle.externalBin` entry, so every build
// (including `tauri dev`) needs them staged first.
//
// Usage: node scripts/stage-host.mjs [release|fast|debug] [--touch]
//   --touch  create an empty placeholder instead of failing when the build
//            output does not exist yet (used by CI: `tauri-build` validates
//            `bundle.externalBin` while compiling *this same package*, i.e.
//            before the helper binaries have been produced).

import { copyFileSync, existsSync, mkdirSync, statSync, writeFileSync } from "node:fs";
import { execFileSync } from "node:child_process";
import { join } from "node:path";

const args = process.argv.slice(2);
const touch = args.includes("--touch");
const root = process.cwd();
const profile = args.find((arg) => !arg.startsWith("--")) ?? "release";
const known = ["release", "fast", "debug"];
const exe = process.platform === "win32" ? ".exe" : "";

const BINARIES = ["kenku-vst-host", "kenku-soundboard"];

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

const dir = join(root, "src-tauri", "binaries");
const triple = targetTriple();

for (const name of BINARIES) {
  const source = join(root, "src-tauri", "target", profile, `${name}${exe}`);
  const destination = join(dir, `${name}-${triple}${exe}`);

  if (!existsSync(source)) {
    if (touch) {
      mkdirSync(dir, { recursive: true });
      writeFileSync(destination, "");
      console.log(
        `[stage-host] placeholder for ${name} -> ${destination} (replaced once the helper is built)`,
      );
      continue;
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
}

