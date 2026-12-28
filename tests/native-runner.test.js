const assert = require("node:assert/strict");
const { test } = require("node:test");
const { join } = require("node:path");

const runner = import("../scripts/test-native.mjs");

test("native acceptance rejects a cross build and unknown hosts", async () => {
  const { checkHost } = await runner;
  checkHost("linux", "aarch64-unknown-linux-gnu");
  checkHost("win32", "x86_64-pc-windows-msvc");
  checkHost("darwin", "aarch64-apple-darwin");
  assert.throws(() => checkHost("darwin", "x86_64-pc-windows-msvc"));
  assert.throws(() => checkHost("darwin", "aarch64-apple-darwin", "x86_64-pc-windows-msvc"));
  assert.throws(() => checkHost("linux", undefined));
  assert.throws(() => checkHost("android", "aarch64-linux-android"));
});

test("headless Linux wraps the original desktop command without shell interpolation", async () => {
  const { desktopPlan } = await runner;
  const command = ["node", "/path with $space/cli.js", "run", "test:desktop"];
  const plan = desktopPlan("linux", {}, command);
  assert.deepEqual(plan.command.slice(0, 4), ["dbus-run-session", "--", "xvfb-run", "-a"]);
  assert.deepEqual(plan.command.slice(-command.length), command);
  assert.ok(plan.tools.includes("openbox") && plan.tools.includes("xauth") && plan.tools.includes("xprop"));
  assert.equal(plan.env.LIBGL_ALWAYS_SOFTWARE, "1");
  assert.equal(plan.env.WEBKIT_DISABLE_SANDBOX_THIS_IS_DANGEROUS, undefined);
});

test("desktop sessions use their own display and get a private bus only when needed", async () => {
  const { desktopPlan } = await runner;
  const cmd = ["npm", "run", "test:desktop"];
  for (const os of ["win32", "darwin"]) assert.deepEqual(desktopPlan(os, {}, cmd).command, cmd);
  assert.deepEqual(desktopPlan("linux", { WAYLAND_DISPLAY: "wayland-0" }, cmd).command, ["dbus-run-session", "--", ...cmd]);
  assert.deepEqual(desktopPlan("linux", { DISPLAY: ":1", DBUS_SESSION_BUS_ADDRESS: "fixture" }, cmd).command, cmd);
});

test("temporary home isolates provider paths, fixture flags and signing inputs", async () => {
  const { isolatedEnv } = await runner;
  const env = isolatedEnv("synthetic", {
    HOME: "old", USERPROFILE: "old", CODEX_HOME: "old", APPDATA: "old", TMP: "old", DISPLAY: ":2",
    PATH: "tools", XAUTHORITY: "fixture", CARGO_HOME: "cargo", CARGO_BUILD_TARGET: "other",
    CARGO_PROFILE_DEV_DEBUG: "0", CARGO_PROFILE_TEST_DEBUG: "0", CARGO_INCREMENTAL: "0",
    OPENAI_API_KEY: "unused", DIAL_STORAGE_CRASH_FIXTURE: "unused", TAURI_SIGNING_PRIVATE_KEY: "unused"
  });
  assert.equal(env.PATH, "tools");
  assert.equal(env.CARGO_HOME, "cargo");
  assert.equal(env.CARGO_PROFILE_DEV_DEBUG, "0");
  assert.equal(env.CARGO_PROFILE_TEST_DEBUG, "0");
  assert.equal(env.CARGO_INCREMENTAL, "0");
  assert.equal(env.XAUTHORITY, "fixture");
  assert.equal(env.HOME, "synthetic");
  assert.equal(env.USERPROFILE, env.HOME);
  assert.equal(env.CODEX_HOME, join(env.HOME, "codex"));
  assert.equal(env.APPDATA, join(env.HOME, "roaming"));
  assert.equal(env.TMP, join(env.HOME, "tmp"));
  for (const key of ["CARGO_BUILD_TARGET", "OPENAI_API_KEY", "DIAL_STORAGE_CRASH_FIXTURE", "TAURI_SIGNING_PRIVATE_KEY"]) {
    assert.equal(env[key], undefined);
  }
});

test("preflight, failed builds and actual desktop success have distinct results", async () => {
  const { runStages } = await runner;
  const logs = [];
  const log = line => logs.push(line);
  const ran = [];
  const stages = ["preflight", "tests", "desktop"].map(name => [name, () => ran.push(name)]);
  assert.equal(runStages(stages, true, log), true);
  assert.deepEqual(ran, ["preflight"]);
  assert.equal(logs.at(-1), "[native] SKIP desktop");
  ran.length = 0;
  assert.equal(runStages(stages, false, log), true);
  assert.deepEqual(ran, ["preflight", "tests", "desktop"]);
  assert.equal(logs.at(-1), "[native] PASS desktop");
  ran.length = 0;
  stages[2][1] = () => { throw new Error("WebView unavailable"); };
  assert.equal(runStages(stages, false, log), false);
  assert.deepEqual(ran, ["preflight", "tests"]);
  assert.equal(logs.at(-1), "[native] FAIL desktop (WebView unavailable)");
  ran.length = 0;
  stages[1][1] = () => { throw new Error("build failure"); };
  assert.equal(runStages(stages, false, log), false);
  assert.deepEqual(ran, ["preflight"]);
  assert.equal(logs.at(-2), "[native] FAIL tests (build failure)");
  assert.equal(logs.at(-1), "[native] SKIP desktop");
});

test("desktop cleanup rescans the fixture after a late WebView write", async t => {
  const { cleanupTempDir } = await runner;
  const fs = require("node:fs");
  const parent = fs.mkdtempSync(join(require("node:os").tmpdir(), "dial-cleanup-"));
  t.after(() => fs.rmSync(parent, { recursive: true, force: true }));
  const root = join(parent, "dial-e2e-fixture");
  const profile = join(root, "webview2", "EBWebView", "Default");
  fs.mkdirSync(profile, { recursive: true });
  fs.writeFileSync(join(parent, "sibling"), "untouched");
  let passes = 0;
  await cleanupTempDir(root, {
    remove(path, options) {
      assert.equal(path, root);
      if (++passes === 1) {
        // Reproduce a file appearing after the directory was enumerated.
        fs.writeFileSync(join(profile, "late"), "fixture");
        fs.rmdirSync(profile);
      }
      fs.rmSync(path, options);
    },
    wait: async () => {}
  });
  assert.equal(passes, 2);
  assert.equal(fs.existsSync(root), false);
  assert.equal(fs.readFileSync(join(parent, "sibling"), "utf8"), "untouched");
  await cleanupTempDir(root);
});

test("native cleanup waits for the document portal and retries directory races", async () => {
  const { cleanupTempDir } = await runner;
  let waits = 0;
  let passes = 0;
  await cleanupTempDir("fixture", {
    stat(path) {
      if (path !== join("fixture", "runtime", "doc")) return { dev: 1 };
      if (waits === 0) return { dev: 2 };
      // D-Bus has exited but the FUSE mount is still disconnecting.
      const code = ["ECONNABORTED", "ENOTCONN"][waits - 1];
      if (code) throw Object.assign(new Error(code), { code });
      return undefined;
    },
    remove() {
      assert.ok(waits >= 3, "must not traverse the mounted portal");
      const code = ["EISDIR", "EBUSY", "EPERM"][passes++];
      if (code) throw Object.assign(new Error(code), { code });
    },
    wait: async ms => { assert.ok(ms > 0); waits++; }
  });
  assert.equal(passes, 4);
  assert.equal(waits, 6);
});

test("cleanup preserves persistent and unexpected errors with bounded retries", async () => {
  const { cleanupTempDir } = await runner;
  for (const code of ["ENOTEMPTY", "EIO"]) {
    const failure = Object.assign(new Error("fixture cleanup failed"), { code });
    let waits = 0;
    await assert.rejects(cleanupTempDir("fixture", {
      stat: () => undefined,
      remove: () => { throw failure; },
      wait: async () => { assert.ok(++waits < 30); }
    }), error => error === failure);
    if (code === "EIO") assert.equal(waits, 0);
    else assert.ok(waits > 0);
  }
});
