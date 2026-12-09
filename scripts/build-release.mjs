// Builds the release artifacts in the only order that keeps every copy of a
// helper binary byte-identical (`SECURITY-AUDIT.md`, S-18).
//
// Two traps this script exists for:
//
// 1. `tauri build` is not just a bundler, it also compiles - with
//    `tauri/custom-protocol` enabled and `TAURI_CONFIG` set. That is a different
//    cargo environment from a plain `cargo build --release --bins`, so anything
//    staged out of a plain cargo build is a *different build*:
//
//      cargo build --bins -> stage -> tauri build -> copy from target/ for the zip
//          ^ plain features              ^ CLI features, recompiles everything
//
// 2. `tauri build` runs cargo *again* even when it only has to bundle, and the
//    staging itself is a build input (`tauri-build` watches every
//    `bundle.externalBin` file), so a staging step between two `tauri build` runs
//    always recompiles. Linking here is not reproducible (the PE timestamp is a
//    real clock value, rustc does not pass `/Brepro`), so that second link
//    produces different bytes than the file the installer just wrapped.
//
// So the CLI compiles first, the staging happens between compile and bundle, and
// the bundle step is `tauri bundle` - the CLI's "already built by `tauri build`"
// command, which runs no cargo at all and therefore cannot invalidate anything:
//
//   1. `stage-host --touch`      empty placeholders - `tauri-build` validates
//                                `bundle.externalBin` while compiling, before the
//                                helper binaries can exist
//   2. `tauri build --no-bundle` the CLI compiles the lib and all three
//                                executables; those are the bytes that ship
//   3. `stage-host`              `src-tauri/binaries/` = exactly those bytes
//   4. `tauri bundle`            NSIS, no compilation: the installer wraps the
//                                files staged in step 3
//
// Step 5 checks the result instead of trusting the order.
//
// Usage: node scripts/build-release.mjs [--no-installer]
//   --no-installer  stop after step 3 (compile + stage, no NSIS run)

import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { existsSync, readFileSync } from "node:fs";
import { join } from "node:path";

const args = process.argv.slice(2);
const noInstaller = args.includes("--no-installer");
const root = process.cwd();
const profile = "release";
const exe = process.platform === "win32" ? ".exe" : "";

// The two helpers: separate programs of this package that ship as
// `bundle.externalBin`. `kenku.exe` itself is bundled by the CLI, not staged.
const HELPERS = ["kenku-vst-host", "kenku-soundboard"];
const cli = join(root, "node_modules", "@tauri-apps", "cli", "tauri.js");
const source = join(root, "src-tauri", "target", profile);

if (!existsSync(cli)) {
  console.error(`[build] ${cli} is missing - run \`npm ci\` (or \`npm install\`) first`);
  process.exit(1);
}

function run(command, commandArgs, label) {
  console.log(`[build] ${label}`);
  execFileSync(command, commandArgs, { cwd: root, stdio: "inherit" });
}

// The scripts of this repository are all plain node, so the same node that runs
// this file runs them; no npm/shell in between to get the arguments wrong.
function script(name, ...scriptArgs) {
  run(process.execPath, [join(root, "scripts", name), ...scriptArgs], `${name} ${scriptArgs.join(" ")}`);
}

function tauri(...cliArgs) {
  run(process.execPath, [cli, ...cliArgs], `tauri ${cliArgs.join(" ")}`);
}

function targetTriple() {
  const out = execFileSync("rustc", ["-vV"], { encoding: "utf8" });
  const line = out.split(/\r?\n/).find((entry) => entry.startsWith("host:"));
  if (!line) throw new Error("could not read the host triple from `rustc -vV`");
  return line.slice("host:".length).trim();
}

// --- 1. Placeholders ---------------------------------------------------------
// `tauri-build` validates every `bundle.externalBin` entry while compiling this
// package, i.e. before the helper binaries exist on a clean checkout. `--touch`
// writes an empty file *only* when the real one is missing and leaves a staged
// binary alone, so this is safe to run on every build.
script("stage-host.mjs", profile, "--touch");

// --- 2. The CLI's compile pass ----------------------------------------------
// `--no-bundle` keeps it from producing an installer out of the placeholders
// from step 1 - the file it would wrap is empty at this point.
tauri("build", "--no-bundle");

// --- 3. Stage what that pass produced ---------------------------------------
for (const name of HELPERS) {
  if (!existsSync(join(source, `${name}${exe}`))) {
    console.error(
      `[build] ${join(source, `${name}${exe}`)} is missing after \`tauri build --no-bundle\`.\n` +
        "[build] The CLI did not compile the helper binaries in this pass, so there is nothing to\n" +
        "[build] stage: build them with `cargo build --release --manifest-path src-tauri/Cargo.toml\n" +
        "[build] --bins`. SECURITY-AUDIT.md, S-18.",
    );
    process.exit(1);
  }
}
script("stage-host.mjs", profile);

if (noInstaller) {
  console.log("[build] --no-installer: compiled and staged, the installer was not built");
  process.exit(0);
}

// --- 4. Bundle ---------------------------------------------------------------
// `tauri bundle` is the CLI's "the app is already built" command: it runs no
// cargo, only NSIS over `src-tauri/binaries/` and `target/release/kenku.exe`, so
// nothing can be relinked behind the staged files.
tauri("bundle");

// --- 5. The installer must wrap the staged bytes ---------------------------
// Cheap insurance against the order above being changed again: if the bundle step
// ever recompiles, `target/release` (and therefore `npm run portable`) holds a
// different build than the one inside the installer - the exact divergence
// `npm run artifacts:check` exists for, only later and with a worse error.
const triple = targetTriple();
const digest = (path) => createHash("sha256").update(readFileSync(path)).digest("hex");
for (const name of HELPERS) {
  const staged = join(root, "src-tauri", "binaries", `${name}-${triple}${exe}`);
  const built = join(source, `${name}${exe}`);
  if (digest(staged) !== digest(built)) {
    console.error(
      `[build] ${name}: the bundled copy and \`target/release\` are different builds.\n` +
        "[build] The installer wraps `src-tauri/binaries/`, the portable zip copies `target/release`,\n" +
        "[build] so they would ship different helpers. Do not bundle with `tauri build` (it runs\n" +
        "[build] cargo again and relinks after the staging); use `tauri bundle`. SECURITY-AUDIT.md, S-18.",
    );
    process.exit(1);
  }
}

console.log("[build] the installer, target/release and src-tauri/binaries agree");
