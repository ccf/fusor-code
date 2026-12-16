#!/usr/bin/env node
"use strict";

const fs = require("node:fs");
const path = require("node:path");
const { optionalDependencies } = require("../package.json");

function packageFor(platform, arch, header = {}) {
  const target = `${platform}-${arch}`;
  if (platform === "linux") {
    const [major, minor] = (header.glibcVersionRuntime || "").split(".").map(Number);
    if (!(major > 2 || (major === 2 && minor >= 35))) {
      throw new Error("Linux requires glibc 2.35 or later. Builds for musl are unavailable.");
    }
  }
  if (target === "darwin-x64") {
    throw new Error("Fusor 0.1.0 was the last version with an Intel macOS build. " +
      "To install it, run npm install -g fusor-code@0.1.0.");
  }
  const name = Object.keys(optionalDependencies).find(id => id.endsWith(`/${target}`));
  if (!name) throw new Error(`Unsupported platform ${target}.`);
  return name;
}

function findBinary(name) {
  // Search nested and hoisted dependencies without consulting NODE_PATH.
  for (let dir = path.dirname(__dirname); ; dir = path.dirname(dir)) {
    if (path.basename(dir) === "node_modules") continue;
    const pkg = path.join(dir, "node_modules", name);
    try {
      const manifest = JSON.parse(fs.readFileSync(path.join(pkg, "package.json"), "utf8"));
      if (manifest.name === name && manifest.version === optionalDependencies[name]) {
        const binary = path.join(pkg, "bin", "fusor");
        if (fs.existsSync(binary)) return binary;
        break;
      }
    } catch {
      // Missing or invalid manifest. Keep looking up the tree.
    }
    if (path.dirname(dir) === dir) break;
  }
  throw new Error(`Missing ${name}. Reinstall with npm install -g --include=optional fusor-code.`);
}

function launch() {
  const header = process.platform === "linux" ? process.report.getReport().header : {};
  const name = packageFor(process.platform, process.arch, header);
  if (typeof process.execve !== "function") {
    throw new Error("Use Node.js 22.15 LTS or Node.js 24 or later.");
  }
  const binary = findBinary(name);
  // Replace this process so the terminal, signals and exit status belong to fusor.
  process.execve(binary, [binary, ...process.argv.slice(2)], process.env);
}

if (require.main === module) {
  try {
    launch();
  } catch (error) {
    console.error(`fusor: ${error.message} To build from source, run cargo install fusor-code --locked.`);
    process.exitCode = 1;
  }
}

module.exports = { packageFor };
