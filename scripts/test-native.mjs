// Native acceptance always runs on the local host. A successful preflight or
// cross-build alone cannot be reported as a successful desktop run.
import { spawnSync } from "node:child_process";
import { existsSync, lstatSync, mkdirSync, mkdtempSync, readdirSync, rmSync } from "node:fs";
import { homedir, tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { setTimeout as delay } from "node:timers/promises";
import { fileURLToPath, pathToFileURL } from "node:url";

const repo = fileURLToPath(new URL("../", import.meta.url));
const manifest = "src-tauri/Cargo.toml";

export function isolatedEnv(root, source) {
  // Retain build caches and native toolchain setup, never provider overrides,
  // service credentials, signing keys or user-controlled test fixture flags.
  const env = {};
  for (const key of [
    "PATH", "LANG", "TZ", "DISPLAY", "WAYLAND_DISPLAY", "DBUS_SESSION_BUS_ADDRESS", "XDG_RUNTIME_DIR", "XAUTHORITY",
    "CARGO_HOME", "RUSTUP_HOME", "RUSTUP_TOOLCHAIN", "CARGO_NET_OFFLINE", "CARGO_BUILD_JOBS", "PKG_CONFIG_PATH",
    "CARGO_PROFILE_DEV_DEBUG", "CARGO_PROFILE_TEST_DEBUG", "CARGO_INCREMENTAL", "CARGO_NET_RETRY",
    "CC", "CXX", "SDKROOT", "MACOSX_DEPLOYMENT_TARGET", "DEVELOPER_DIR",
    "SystemRoot", "WINDIR", "ComSpec", "PATHEXT", "ProgramFiles", "ProgramFiles(x86)", "ProgramW6432", "ProgramData",
    "INCLUDE", "LIB", "LIBPATH", "VCINSTALLDIR", "VCToolsInstallDir", "WindowsSdkDir", "WindowsSDKVersion"
  ]) {
    if (source[key]) env[key] = source[key];
  }
  env.CARGO_HOME ??= join(homedir(), ".cargo");
  env.RUSTUP_HOME ??= join(homedir(), ".rustup");
  // Preserve X11 authorization when the caller already has a display.
  if (env.DISPLAY && !env.XAUTHORITY) env.XAUTHORITY = join(homedir(), ".Xauthority");
  return Object.assign(env, {
    HOME: root, USERPROFILE: root, CFFIXED_USER_HOME: root,
    XDG_CONFIG_HOME: join(root, "config"), XDG_DATA_HOME: join(root, "data"), XDG_CACHE_HOME: join(root, "cache"),
    APPDATA: join(root, "roaming"), LOCALAPPDATA: join(root, "local"),
    TMPDIR: join(root, "tmp"), TEMP: join(root, "tmp"), TMP: join(root, "tmp"),
    CODEX_HOME: join(root, "codex"), CLAUDE_CONFIG_DIR: join(root, "claude"),
    GITHUB_COPILOT_HOME: join(root, "copilot"), AI_USAGE_CURSOR_HOME: join(root, "cursor"),
    AI_USAGE_CHATGPT_HOME: join(root, "chatgpt"),
    CARGO_TARGET_DIR: join(repo, "src-tauri", "target", "native")
  });
}

const windowManager = `
  openbox --sm-disable &
  wm=$!
  trap 'kill "$wm" 2>/dev/null || true' EXIT
  i=0
  until xprop -root _NET_SUPPORTING_WM_CHECK | grep -q 'window id #'; do
    kill -0 "$wm" && [ "$i" -lt 100 ] || { echo "Openbox did not start" >&2; exit 1; }
    i=$((i + 1))
    sleep 0.1
  done
  "$@"
`;

export function desktopPlan(platform, env, command) {
  if (platform !== "linux") return { mode: "desktop", tools: [], command };
  if (env.DISPLAY || env.WAYLAND_DISPLAY) {
    return env.DBUS_SESSION_BUS_ADDRESS
      ? { mode: "desktop", tools: [], command }
      : { mode: "desktop+dbus", tools: ["dbus-run-session"], command: ["dbus-run-session", "--", ...command] };
  }
  return {
    mode: "xvfb+openbox+dbus",
    tools: ["dbus-run-session", "dbus-daemon", "Xvfb", "xvfb-run", "xauth", "openbox", "xprop", "grep"],
    // Pass command arguments positionally. Paths may contain spaces or shell metacharacters.
    command: ["dbus-run-session", "--", "xvfb-run", "-a", "-s", "-screen 0 1440x900x24",
      "sh", "-ec", windowManager, "dial-native", ...command],
    env: { LIBGL_ALWAYS_SOFTWARE: "1", WEBKIT_DISABLE_DMABUF_RENDERER: "1" }
  };
}

// A registry-free hint only. WebView2 may also be deployed in a custom location.
function hasWebView2() {
  return ["ProgramFiles(x86)", "ProgramFiles", "LOCALAPPDATA"].some(key => {
    if (!process.env[key]) return false;
    const folder = join(process.env[key], "Microsoft", "EdgeWebView", "Application");
    try {
      return readdirSync(folder).some(version => existsSync(join(folder, version, "msedgewebview2.exe")));
    } catch {
      return false;
    }
  });
}

function execute([file, ...args], env, capture = false) {
  const result = spawnSync(file, args, { cwd: repo, env, encoding: "utf8", stdio: capture ? "pipe" : "inherit" });
  if (result.error) throw result.error;
  if (result.status !== 0) {
    if (capture && result.stderr) console.error(result.stderr.trim());
    throw new Error(`${file} exited with ${result.status ?? result.signal}`);
  }
  return result.stdout?.trim();
}

export function checkHost(platform, rustHost, target) {
  const os = { win32: "-windows-", linux: "-linux-", darwin: "-apple-darwin" }[platform];
  if (!os || !rustHost?.includes(os) || (target && target !== rustHost)) {
    throw new Error("Use a native Rust host and unset cross-compilation targets");
  }
}

function preflight(env, desktop, npm) {
  const probe = (...command) => execute(command, env, true);
  const host = probe("rustc", "-vV").match(/^host: (.+)$/m)?.[1];
  checkHost(process.platform, host, process.env.CARGO_BUILD_TARGET);
  console.log(`[native] ${process.platform}/${process.arch} rustHost=${host} desktop=${desktop.mode}`);
  console.log(`[native] node=${process.version} npm=${probe(...npm, "--version")} ${probe("cargo", "--version")}`);
  probe("cargo", "clippy", "--version");
  probe("rustfmt", "--version");
  if (!existsSync(join(repo, "node_modules", "vite", "package.json"))) throw new Error("Run npm ci first");
  if (process.platform === "linux") {
    probe("pkg-config", "--print-errors", "--exists", "webkit2gtk-4.1", "gtk+-3.0");
    for (const tool of desktop.tools) {
      try {
        probe("sh", "-ec", 'command -v "$1"', "dial-native", tool);
      } catch {
        throw new Error(`Missing Linux desktop tool: ${tool}`);
      }
    }
  }
  if (process.platform === "win32" && !hasWebView2()) {
    console.warn("[native] WebView2 not detected in standard locations. Desktop launch must verify runtime availability.");
  }
}

export function runStages(stages, checkOnly, log = console.log) {
  let failed = false;
  for (const [name, run] of stages) {
    if (failed || (checkOnly && name !== "preflight")) {
      log(`[native] SKIP ${name}`);
      continue;
    }
    try {
      run();
      log(`[native] PASS ${name}`);
    } catch (error) {
      log(`[native] FAIL ${name} (${error.message})`);
      failed = true;
    }
  }
  return !failed;
}

// WebView helpers can write after the app exits. Retry from the root so each
// pass enumerates new files instead of repeatedly removing a nonempty directory.
const retryable = new Set([
  "ENOTEMPTY", "EISDIR", "EBUSY", "EPERM", "EACCES", "ECONNABORTED", "ENOTCONN", "EMFILE", "ENFILE"
]);

export async function cleanupTempDir(root, { remove = rmSync, stat = lstatSync, wait = delay } = {}) {
  for (let attempt = 0; ; attempt++) {
    try {
      // The private Linux session may still have a document portal mounted.
      // Never recurse into that filesystem while waiting for it to detach.
      const doc = stat(join(root, "runtime", "doc"), { throwIfNoEntry: false });
      if (doc && doc.dev !== stat(root).dev) {
        throw Object.assign(new Error("Document portal still mounted"), { code: "EBUSY" });
      }
      remove(root, { recursive: true, force: true });
      return;
    } catch (error) {
      if (!retryable.has(error.code) || attempt >= 12) throw error;
      if (attempt === 0) console.warn(`[native] Retrying temporary directory cleanup (${error.code})`);
      await wait(Math.min(200 * (attempt + 1), 1000));
    }
  }
}

async function main(args) {
  if (args.length && !(args.length === 1 && args[0] === "--check")) {
    throw new Error("Usage: npm run test:native [-- --check]");
  }
  // Use npm's JS entry point to handle Windows without spawning a shell.
  const npm = process.env.npm_execpath ? [process.execPath, process.env.npm_execpath]
    : process.platform === "win32" ? [process.execPath, join(dirname(process.execPath), "node_modules/npm/bin/npm-cli.js")] : ["npm"];
  const root = mkdtempSync(join(tmpdir(), "dial-native-"));
  try {
    const env = isolatedEnv(root, process.env);
    mkdirSync(env.TMPDIR);
    if (process.platform === "linux" && !env.DISPLAY && !env.WAYLAND_DISPLAY) {
      // Headless builders usually lack a login-managed runtime directory.
      env.XDG_RUNTIME_DIR = join(root, "runtime");
      mkdirSync(env.XDG_RUNTIME_DIR, { mode: 0o700 });
    }
    const desktop = desktopPlan(process.platform, env, [...npm, "run", "test:desktop"]);
    const passed = runStages([
      ["preflight", () => preflight(env, desktop, npm)],
      ["tests", () => execute([...npm, "test"], env)],
      ["format", () => execute([...npm, "run", "fmt:check"], env)],
      ["lint", () => execute([...npm, "run", "lint"], env)],
      ["desktop-lint", () => execute(["cargo", "clippy", "--locked", "--manifest-path", manifest,
        "--features", "desktop-e2e", "--all-targets", "--", "-D", "warnings"], env)],
      ["desktop", () => execute(desktop.command, { ...env, ...desktop.env })]
    ], args.includes("--check"));
    if (!passed) process.exitCode = 1;
  } finally {
    await cleanupTempDir(root);
  }
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) await main(process.argv.slice(2));
