#!/usr/bin/env node
// Compiles all Roc 0.1.0 extension logic + HTML DSL Webviews via `roc-forge build --emit=js`
// and verifies syntax with `node --check`.

import { execFileSync } from "node:child_process";
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const rootDir = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const repoRoot = path.resolve(rootDir, "..", "..");
const outDir = path.join(rootDir, "dist", "gen");
const configPath = path.join(rootDir, "roc-forge.toml");

fs.mkdirSync(outDir, { recursive: true });
fs.writeFileSync(path.join(outDir, "package.json"), JSON.stringify({ type: "module" }, null, 2) + "\n");

const releaseBin = path.join(repoRoot, "target", "release", "roc-forge");
const debugBin = path.join(repoRoot, "target", "debug", "roc-forge");
const rocForgeBin = process.env.ROC_FORGE_BIN || (fs.existsSync(debugBin) ? debugBin : fs.existsSync(releaseBin) ? releaseBin : "roc-forge");

const rocFiles = [
  "roc/ExtensionLogic.roc",
  "roc/webviews/UdfWorkbench.roc",
  "roc/webviews/SqlExplorer.roc",
  "roc/webviews/FlowRunner.roc",
];

for (const rel of rocFiles) {
  const full = path.join(rootDir, rel);
  console.log(`[roc-forge-vscode] compiling ${rel} -> dist/gen/`);
  execFileSync(rocForgeBin, ["build", full, "--config", configPath, "--emit=js", "--out", outDir], {
    stdio: "inherit",
  });
}

for (const file of fs.readdirSync(outDir)) {
  if (file.endsWith(".js") || file.endsWith(".mjs")) {
    execFileSync(process.execPath, ["--check", path.join(outDir, file)], { stdio: "inherit" });
  }
}
execFileSync(process.execPath, ["--check", path.join(rootDir, "src", "extension.cjs")], { stdio: "inherit" });
console.log("[roc-forge-vscode] build + node --check succeeded!");
