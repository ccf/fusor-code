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

for (const os of ["darwin", "linux"]) {
  for (const cpu of ["arm64", "x64"]) {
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
}

test("reject musl, unknown Linux libc, and unsupported platforms", () => {
  assert.throws(() => packageFor("linux", "x64", { glibcVersionCompiler: "2.38" }), /musl/);
  assert.throws(() => packageFor("linux", "arm64"), /glibc/);
  assert.throws(() => packageFor("win32", "x64"), /Unsupported/);
  assert.throws(() => packageFor("darwin", "ia32"), /Unsupported/);
});

test("the launcher preserves arguments, exit status and signals", t => {
  const header = process.platform === "linux" ? process.report.getReport().header : {};
  if (!process.execve || !["darwin", "linux"].includes(process.platform) ||
      (process.platform === "linux" && !header.glibcVersionRuntime) ||
      !["x64", "arm64"].includes(process.arch)) {
    return t.skip("Needs a supported release host");
  }
  const root = fs.mkdtempSync(path.join(__dirname, ".launcher-"));
  t.after(() => fs.rmSync(root, { recursive: true, force: true }));
  const cli = path.join(root, main.bin.fusor);
  fs.mkdirSync(path.dirname(cli));
  fs.copyFileSync(path.join(__dirname, main.bin.fusor), cli);
  // Use a fixture scope so the missing-binary check cannot start an installed Fusor.
  const name = `@test/${process.platform}-${process.arch}`;
  fs.writeFileSync(path.join(root, "package.json"), JSON.stringify({
    optionalDependencies: { [name]: main.version },
  }));
  const run = (...args) => spawnSync(process.execPath, [cli, ...args], { encoding: "utf8" });
  assert.match(run().stderr, /cargo install fusor-code --locked/);

  const bin = path.join(root, "node_modules", name, "bin");
  fs.mkdirSync(bin, { recursive: true });
  fs.writeFileSync(path.join(bin, "fusor"), `#!/bin/sh
if [ "$1" = signal ]; then kill -TERM $$; fi
printf '%s\\n' "$@"
exit 17
`, { mode: 0o755 });
  const result = run("--flag", "two words", "$HOME");
  assert.equal(result.stdout, "--flag\ntwo words\n$HOME\n");
  assert.equal(result.status, 17);
  assert.equal(run("signal").signal, "SIGTERM");
});
