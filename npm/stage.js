"use strict";

// Run `node npm/stage.js VERSION` to regenerate the manifests.
// The release workflow also supplies a directory with <target>/fusor for each target.
const scope = "@fusor-code";
// The owner published these to claim the five names; npm never accepts a version twice.
const placeholders = ["0.0.0", "0.0.0-stage"];
const targets = {
  "darwin-arm64": "aarch64-apple-darwin",
  "darwin-x64": "x86_64-apple-darwin",
  "linux-x64": "x86_64-unknown-linux-gnu",
  "linux-arm64": "aarch64-unknown-linux-gnu",
};
const fs = require("node:fs");
const path = require("node:path");

function manifests(version) {
  if (placeholders.includes(version)) {
    throw new Error(`${version} is a placeholder already on the registry`);
  }
  const common = {
    version,
    license: "Apache-2.0",
    repository: {
      type: "git",
      url: "git+https://github.com/ccf/fusor-code.git",
    },
  };
  const packages = {};
  const optionalDependencies = {};
  for (const platform of Object.keys(targets)) {
    const [os, cpu] = platform.split("-");
    const name = `${scope}/${platform}`;
    optionalDependencies[name] = version;
    packages[platform] = {
      name,
      ...common,
      description: `Fusor binary for ${platform}`,
      os: [os],
      cpu: [cpu],
      ...(os === "linux" && { libc: ["glibc"] }),
      files: ["bin/fusor", "LICENSE", "NOTICE"],
    };
  }
  packages["."] = {
    name: "fusor-code",
    ...common,
    description: "Fusor terminal coding agent",
    engines: { node: "^22.15.0 || >=23.11.0" },
    bin: { fusor: "bin/fusor.js" },
    files: ["bin/fusor.js", "LICENSE", "NOTICE"],
    optionalDependencies,
  };
  return packages;
}

if (require.main === module) {
  const [version, dist] = process.argv.slice(2);
  if (!version) throw new Error("Usage: node npm/stage.js VERSION [DIST]");
  for (const [platform, manifest] of Object.entries(manifests(version))) {
    const dir = path.join(__dirname, platform);
    fs.mkdirSync(dir, { recursive: true });
    fs.writeFileSync(path.join(dir, "package.json"), JSON.stringify(manifest, null, 2) + "\n");
    if (!dist) continue;
    for (const file of ["LICENSE", "NOTICE"]) {
      fs.copyFileSync(path.join(__dirname, "..", file), path.join(dir, file));
    }
    if (platform !== ".") {
      const binary = path.join(dir, "bin", "fusor");
      fs.mkdirSync(path.dirname(binary), { recursive: true });
      fs.copyFileSync(path.join(dist, targets[platform], "fusor"), binary);
      fs.chmodSync(binary, 0o755);
    }
  }
}

module.exports = { manifests };
