// Stamps one version into every manifest that ends up in the shipped binary -
// and into the one that only describes the build tooling.
//
//   node scripts/set-version.mjs 0.2.0        # or `npm run version:set 0.2.0`
//
// `tauri.conf.json` is what Tauri writes into the Windows file version of
// `kenku.exe`, `Cargo.toml` decides the crate version (and therefore the version
// reported by the binaries), and `package.json` keeps the npm side in sync. The
// release workflow runs this with the tag name, so `git tag v0.2.0 && git push
// --tags` is enough - a mismatch between the tag and the manifests would
// otherwise ship an exe labelled with an older version.
//
// `package-lock.json` is stamped as well, although `npm ci` does not compare its
// root version: it sat at the version of the day the lock was created (`0.1.0`)
// for a year, which is exactly how a lock file starts looking like dead weight.

import { existsSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";

const version = (process.argv[2] ?? "").trim().replace(/^v/i, "");
if (!/^\d+\.\d+\.\d+([-.+][0-9A-Za-z.-]+)?$/.test(version)) {
  console.error(
    `[set-version] '${process.argv[2] ?? ""}' is not a version, expected something like 0.2.0 or 0.2.0-beta.1`,
  );
  process.exit(1);
}

const root = process.cwd();
let changed = 0;

/** Rewrites only the top-level `"version"` value, keeping the original layout. */
function stampJson(relativePath) {
  const path = join(root, relativePath);
  const source = readFileSync(path, "utf8");
  // Both files declare `version` as one of their first keys; dependency ranges
  // live under other keys and never match `"version"`.
  const pattern = /("version"\s*:\s*")[^"]*(")/;
  const match = source.match(pattern);
  if (!match) {
    console.error(`[set-version] ${relativePath}: no "version" field found`);
    process.exit(1);
  }
  if (match[0] === `"version": "${version}"`) {
    console.log(`[set-version] ${relativePath}: already ${version}`);
    return;
  }
  writeFileSync(path, source.replace(pattern, `$1${version}$2`));
  console.log(`[set-version] ${relativePath}: ${match[0]} -> "version": "${version}"`);
  changed += 1;
}

/** Only the `[package]` version, not the ones inside `[dependencies]`. */
function stampCargoToml(relativePath) {
  const path = join(root, relativePath);
  const source = readFileSync(path, "utf8");
  const pattern = /^version = "[^"]*"$/m;
  const match = source.match(pattern);
  if (!match) {
    console.error(`[set-version] ${relativePath}: no top-level version line found`);
    process.exit(1);
  }
  if (match[0] === `version = "${version}"`) {
    console.log(`[set-version] ${relativePath}: already ${version}`);
    return;
  }
  writeFileSync(path, source.replace(pattern, `version = "${version}"`));
  console.log(`[set-version] ${relativePath}: ${match[0]} -> version = "${version}"`);
  changed += 1;
}

/** `Cargo.lock` lists our own version too; leaving it stale breaks `--locked`. */
function stampCargoLock(relativePath) {
  const path = join(root, relativePath);
  if (!existsSync(path)) {
    console.log(`[set-version] ${relativePath}: not present, skipped`);
    return;
  }
  const source = readFileSync(path, "utf8");
  const pattern = /(\[\[package\]\]\r?\nname = "kenku"\r?\nversion = ")[^"]*(")/;
  if (!pattern.test(source)) {
    console.error(`[set-version] ${relativePath}: no [[package]] entry for kenku`);
    process.exit(1);
  }
  const updated = source.replace(pattern, `$1${version}$2`);
  if (updated === source) {
    console.log(`[set-version] ${relativePath}: already ${version}`);
    return;
  }
  writeFileSync(path, updated);
  console.log(`[set-version] ${relativePath}: stamped ${version}`);
  changed += 1;
}

/** `package-lock.json` mirrors the root name/version twice: in the top-level
 *  fields and in the `packages[""]` entry. Rewritten as a whole (a regex would
 *  have to tell those two apart from the `version` of every dependency), and
 *  `JSON.stringify` with two spaces is byte-for-byte what npm writes, so the diff
 *  stays two lines. */
function stampPackageLock(relativePath) {
  const path = join(root, relativePath);
  if (!existsSync(path)) {
    console.log(`[set-version] ${relativePath}: not present, skipped`);
    return;
  }
  const source = readFileSync(path, "utf8");
  const lock = JSON.parse(source);
  const rootEntry = lock.packages?.[""];
  if (lock.version === version && (!rootEntry || rootEntry.version === version)) {
    console.log(`[set-version] ${relativePath}: already ${version}`);
    return;
  }
  lock.version = version;
  if (rootEntry) {
    rootEntry.version = version;
  }
  // `core.autocrlf` checks these files out with CRLF on Windows while the
  // repository stores LF, so keep whichever end-of-line the file already uses:
  // rewriting it as LF would touch every line the next time Git normalizes it.
  const eol = source.includes("\r\n") ? "\r\n" : "\n";
  const text = JSON.stringify(lock, null, 2).replace(/\n/g, eol);
  writeFileSync(path, `${text}${eol}`);
  console.log(`[set-version] ${relativePath}: stamped ${version}`);
  changed += 1;
}

stampJson("package.json");
stampPackageLock("package-lock.json");
stampCargoToml("src-tauri/Cargo.toml");
stampCargoLock("src-tauri/Cargo.lock");
stampJson("src-tauri/tauri.conf.json");
// The panel is a Tauri application of its own with its own config; leaving its
// version behind used to ship an exe whose file version (0.9.0) disagreed with the
// product it belongs to, which only confuses incident reports.
stampJson("src-tauri/soundboard/tauri.conf.json");

console.log(`[set-version] ${changed} file(s) updated to ${version}`);
