#!/usr/bin/env node
"use strict";

const { optionalDependencies } = require("../package.json");

function packageFor(platform, arch, header = {}) {
  const target = `${platform}-${arch}`;
  if (platform === "linux" && !header.glibcVersionRuntime) {
    throw new Error("Linux requires glibc. Builds for musl are unavailable.");
  }
  const name = Object.keys(optionalDependencies).find(id => id.endsWith(`/${target}`));
  if (!name) throw new Error(`Unsupported platform ${target}.`);
  return name;
}

function launch() {
  const header = process.platform === "linux" ? process.report.getReport().header : {};
  const name = packageFor(process.platform, process.arch, header);
  if (typeof process.execve !== "function") {
    throw new Error("Use Node.js 22.15 LTS or Node.js 24 or later.");
  }
  let binary;
  try {
    binary = require.resolve(`${name}/bin/fusor`);
  } catch {
    throw new Error(`Missing ${name}. Reinstall with npm install -g --include=optional fusor-code.`);
  }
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
