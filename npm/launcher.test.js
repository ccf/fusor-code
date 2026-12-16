"use strict";

const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const { spawnSync } = require("node:child_process");
const { test } = require("node:test");
const { packageFor } = require("./bin/fusor.js");
const { manifests } = require("./stage.js");
const main = require("./package.json");

test("the checked-in packages match the release script", () => {
  for (const [dir, manifest] of Object.entries(manifests(main.version))) {
    assert.deepEqual(require(`./${dir}/package.json`), manifest);
  }
});

test("refuse the placeholder versions already on the registry", () => {
  for (const version of ["0.0.0", "0.0.0-stage"]) {
    assert.throws(() => manifests(version), /placeholder/);
  }
  assert.notEqual(main.version, "0.0.0");
});

for (const [os, cpu] of [["darwin", "arm64"], ["linux", "arm64"], ["linux", "x64"]]) {
  test(`resolve the pinned binary for ${os}-${cpu}`, () => {
    const header = os === "linux" ? { glibcVersionRuntime: "2.38" } : {};
    const name = packageFor(os, cpu, header);
    const pkg = require(`./${os}-${cpu}/package.json`);
    assert.equal(name, pkg.name);
    assert.equal(main.optionalDependencies[name], main.version);
    assert.equal(pkg.version, main.version);
    assert.deepEqual(pkg.os, [os]);
    assert.deepEqual(pkg.cpu, [cpu]);
    assert.deepEqual(pkg.libc, os === "linux" ? ["glibc"] : undefined);
  });
}

test("the release has exactly the three supported binaries", () => {
  assert.deepEqual(Object.keys(main.optionalDependencies).sort(), [
    "@fusor-code/darwin-arm64", "@fusor-code/linux-arm64", "@fusor-code/linux-x64",
  ]);
  assert.equal(fs.existsSync(path.join(__dirname, "darwin-x64")), false);
});

test("refuse an Intel Mac and point it at 0.1.0", () => {
  assert.throws(() => packageFor("darwin", "x64"), {
    message: "Fusor 0.1.0 was the last version with an Intel macOS build. " +
      "To install it, run npm install -g fusor-code@0.1.0.",
  });
});

test("reject musl, unknown Linux libc, and unsupported platforms", () => {
  assert.throws(() => packageFor("linux", "x64", { glibcVersionCompiler: "2.38" }), /musl/);
  assert.throws(() => packageFor("linux", "arm64"), /glibc/);
  assert.throws(() => packageFor("win32", "x64"), /Unsupported/);
  assert.throws(() => packageFor("darwin", "ia32"), /Unsupported/);
});

test("Linux requires glibc 2.35 or later", () => {
  const select = version => packageFor("linux", "x64", { glibcVersionRuntime: version });
  assert.throws(() => select("2.34"), /glibc 2\.35/);
  assert.throws(() => select("2.9"), /glibc 2\.35/);
  assert.equal(select("2.35"), require("./linux-x64/package.json").name);
});

function launcherTest(title, check) {
  const header = process.platform === "linux" ? process.report.getReport().header : {};
  try {
    packageFor(process.platform, process.arch, header);
  } catch {
    return test.skip(title, check);
  }
  if (!process.execve) return test.skip(title, check);
  test(title, t => check(fixture(t)));
}

function fixture(t) {
  const root = fs.mkdtempSync(path.join(__dirname, ".launcher-"));
  t.after(() => fs.rmSync(root, { recursive: true, force: true }));
  const hoisted = path.join(root, "node_modules");
  const launcher = path.join(hoisted, main.name);
  const nested = path.join(launcher, "node_modules");
  const external = path.join(root, "external");
  const cli = path.join(launcher, main.bin.fusor);
  fs.mkdirSync(path.dirname(cli), { recursive: true });
  fs.copyFileSync(path.join(__dirname, main.bin.fusor), cli);
  // Use a fixture scope so the missing-binary check cannot start an installed Fusor.
  const name = `@test/${process.platform}-${process.arch}`;
  fs.writeFileSync(path.join(launcher, "package.json"), JSON.stringify({
    optionalDependencies: { [name]: main.version },
  }));
  const run = (...args) => spawnSync(process.execPath, [cli, ...args], {
    encoding: "utf8", env: { ...process.env, NODE_PATH: external },
  });
  function install(dir, overrides = {}) {
    const pkg = path.join(dir, name);
    fs.mkdirSync(path.join(pkg, "bin"), { recursive: true });
    fs.writeFileSync(path.join(pkg, "package.json"), JSON.stringify({
      name, version: main.version, ...overrides,
    }));
    fs.writeFileSync(path.join(pkg, "bin", "fusor"), `#!/bin/sh
if [ "$1" = signal ]; then kill -TERM $$; fi
printf '%s\\n' "$@"
exit 17
`, { mode: 0o755 });
  }
  return { install, run, external, hoisted, nested };
}

launcherTest("ignore matching binaries on NODE_PATH", ({ install, run, external }) => {
  install(external);
  const result = run("stand-in");
  assert.equal(result.status, 1);
  assert.equal(result.stdout, "");
  assert.match(result.stderr, /Missing @test\/.*cargo install fusor-code --locked/);
});

launcherTest("only accept the pinned name and version", ({ install, run, nested, hoisted }) => {
  install(nested, { name: "wrong" });
  install(hoisted, { version: "0.0.0-wrong" });
  assert.match(run().stderr, /Missing @test\//);
  install(hoisted);
  assert.equal(run().status, 17);
});

launcherTest("the launcher preserves arguments, exit status and signals", ({ install, run, nested }) => {
  install(nested);
  const result = run("--flag", "two words", "$HOME");
  assert.equal(result.stdout, "--flag\ntwo words\n$HOME\n");
  assert.equal(result.status, 17);
  assert.equal(run("signal").signal, "SIGTERM");
});
