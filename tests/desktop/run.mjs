// Build into a separate target so a normal debug launch never starts the harness.
import { spawnSync } from "node:child_process";
import { mkdtempSync, mkdirSync, writeFileSync, readFileSync, rmSync } from "node:fs";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { tmpdir } from "node:os";

const repo = fileURLToPath(new URL("../../", import.meta.url));
const target = join(repo, "src-tauri", "target", "desktop-acceptance");
const suffix = process.platform === "win32" ? ".exe" : "";
const build = {
  ...process.env, CARGO_TARGET_DIR: target,
  TAURI_CONFIG: JSON.stringify({ identifier: "dev.workerpei.dial.acceptance", productName: "Dial Acceptance" })
};
function run(command, args, options = {}, expectedStatus = 0) {
  const result = spawnSync(command, args, { cwd: repo, env: build, stdio: "inherit", ...options });
  if (result.error) throw result.error;
  if (result.status !== expectedStatus) throw new Error(`Acceptance process failed (${result.status ?? result.signal})`);
}
run("cargo", ["build", "--locked", "--manifest-path", "src-tauri/Cargo.toml", "--features", "desktop-e2e"]);
const root = mkdtempSync(join(tmpdir(), "dial-e2e-"));
try {
  writeFileSync(join(root, "fixture.marker"), "dial-acceptance", { flag: "wx" });
  run("rustc", ["--edition=2021", "tests/desktop/mock_cli.rs", "-o", join(root, "mock codex" + suffix)]);
  mkdirSync(join(root, "tmp"));
  // Do not pass through provider credentials, proxy configuration or home paths.
  const env = {};
  for (const key of ["PATH", "SystemRoot", "WINDIR", "LANG", "DISPLAY", "WAYLAND_DISPLAY", "XDG_RUNTIME_DIR", "DBUS_SESSION_BUS_ADDRESS", "XAUTHORITY"]) {
    if (process.env[key]) env[key] = process.env[key];
  }
  Object.assign(env, {
    HOME: root, USERPROFILE: root, CFFIXED_USER_HOME: root, CODEX_HOME: join(root, "codex"),
    XDG_CONFIG_HOME: join(root, "config"), XDG_DATA_HOME: join(root, "data"),
    XDG_CACHE_HOME: join(root, "cache"), APPDATA: join(root, "roaming"), LOCALAPPDATA: join(root, "local"),
    TMPDIR: join(root, "tmp"), TEMP: join(root, "tmp"), TMP: join(root, "tmp")
  });
  if (process.platform === "linux") {
    for (const key of ["LIBGL_ALWAYS_SOFTWARE", "WEBKIT_DISABLE_DMABUF_RENDERER"]) {
      if (process.env[key] === "1") env[key] = "1";
    }
  }
  if (process.platform === "win32") env.WEBVIEW2_USER_DATA_FOLDER = join(root, "webview2");
  const app = join(target, "debug", "dial" + suffix);
  const options = { cwd: root, env, timeout: 90000, killSignal: "SIGKILL" };
  // An unexpected crash or a clean exit must never count as fault injection.
  run(app, [], options, 86);
  if (readFileSync(join(root, "interrupted"), "utf8") !== "v2-staged") throw new Error("Missing migration interruption");
  run(app, ["--restart"], options);
  if (readFileSync(join(root, "passed"), "utf8") !== "ok") throw new Error("Missing desktop completion");
} finally {
  // The WebView2 helper can retain handles briefly after the app exits.
  rmSync(root, { recursive: true, force: true, maxRetries: 5, retryDelay: 200 });
}
