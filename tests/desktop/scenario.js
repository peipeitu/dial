// Injected only into the isolated desktop test build. Exercise the real
// controls and IPC. The native harness owns every fixture and the watchdog.
void (async () => {
  const id = name => document.getElementById(name);
  const text = name => id(name)?.textContent.trim();
  const visible = node => Boolean(node?.getClientRects().length);
  const delay = ms => new Promise(resolve => setTimeout(resolve, ms));
  const signal = step => window.__TAURI__.core.invoke("desktop_step", { step });
  const assert = condition => { if (!condition) throw new Error(); };
  const serviceDay = window.dialDay;
  let stage = "load";
  async function wait(check) {
    const deadline = performance.now() + 12000;
    while (!check()) {
      assert(performance.now() < deadline);
      await delay(50);
    }
  }
  async function report(step) {
    stage = step;
    assert(await signal(step) === true);
  }
  function click(node) {
    assert(visible(node) && !node.disabled);
    node.scrollIntoView({ block: "nearest" });
    node.click();
  }
  const invalidated = () => text("statusHeading")?.startsWith("Sign-in or source changed")
    && text("accountName") === "Codex" && text("codexDayTokens") === "-";

  async function dashboard(name, tokens, total, hidden = false) {
    await wait(() => visible(id("codexDayTokens")) && !id("refreshButton").disabled
      && text("accountName") === name);
    click(id("providerMenuButton"));
    assert(visible(id("accountName")) && text("accountName") === name);
    click(id("providerMenuButton"));
    const status = text("codexUsageStatus");
    if (tokens) {
      assert(text("codexDayRange") === serviceDay);
      for (const period of ["Day", "Week", "Month"]) {
        assert(id("codex" + period + "Tokens").title === tokens.toLocaleString("en-US") + " token");
      }
      assert(text("tokensTotal") === total);
      assert(status.startsWith(tokens === 2468 ? "Live query only" : "Service calendar dates"));
    } else {
      assert(status.startsWith("Account queries paused"));
      for (const period of ["Day", "Week", "Month"]) assert(text("codex" + period + "Tokens") === "-");
    }
    assert(text("statusHeading").startsWith("Local sessions and quotas hidden") === hidden);
    const tray = await window.__TAURI__.core.invoke("get_tray_status");
    assert(tray.provider === "codex" && tray.remainingPercent === null && tray.windows.length === 0
      && tray.statusLabel === "Usage unavailable");
  }

  function openData() {
    click(id("settingsButton"));
    click(document.querySelector('[data-settings-section="settingsDataSection"]'));
  }

  async function preview(action) {
    stage = action + "-inventory";
    openData();
    click(id("historyToggle"));
    await wait(() => visible(id("historyAccountAction")));
    const select = id("historyAccountAction");
    select.value = action;
    assert(select.value === action && !select.selectedOptions[0].disabled);
    select.dispatchEvent(new Event("change", { bubbles: true }));
    stage = action + "-preview";
    click(id("historyAccountPreview"));
  }

  async function change(action, confirmation) {
    await preview(action);
    await wait(() => visible(id("historyAccountConfirm")));
    assert(id("historyImpactDetails").querySelector(".history-warning"));
    stage = action + "-confirm";
    click(id("historyAccountConfirm"));
    await wait(() => text("historyStatus")?.startsWith(confirmation) && !id("historyToggle").disabled);
    await wait(invalidated);
    stage = action + "-refresh";
    click(id("settingsBackButton"));
    click(id("refreshButton"));
  }

  async function switchStorage(migrate) {
    stage = migrate ? "migration" : "rollback";
    openData();
    click(id("historyToggle"));
    await wait(() => visible(id("historyReview")));
    assert(text("historyStorageTitle") === "History storage · " + (migrate ? "Legacy" : "v2"));
    assert(text("historyReview") === (migrate ? "Migrate to v2…" : "Revert to legacy…"));
    click(id("historyReview"));
    assert(text("historyConfirm") === (migrate ? "Confirm migration" : "Confirm rollback"));
    click(id("historyConfirm"));
    await wait(() => text("historyStatus")?.startsWith("Storage switched.") && !id("historyToggle").disabled);
    await wait(invalidated);
    await window.__TAURI__.core.invoke("check_context");
    click(id("settingsBackButton"));
    await report(migrate ? "migrated" : "rollback");
  }

  async function raceRebuild() {
    stage = "deletion-preview";
    const invoke = window.__TAURI__.core.invoke;
    const { revision } = await invoke("preview_account_history", { action: "delete" });
    assert(revision);
    openData();
    stage = "rebuild";
    const started = performance.now();
    click(id("rebuildCacheButton"));
    await wait(() => id("rebuildCacheButton").disabled && text("rebuildCacheStatus") === "Rebuilding");
    // The second app confirms Pause from its own WebView while the first
    // mock request is blocked. Submit the old confirmation as a delayed IPC.
    await report("race");
    stage = "stale-confirmation";
    const reason = await invoke("apply_account_history", { revision }).then(() => "", e => e?.message || e);
    assert(reason === "historyChanged");
    stage = "cancel-rebuild";
    await wait(() => invalidated() && !id("rebuildCacheButton").disabled);
    await report("cancelled");
    // Include launch, confirmation, invalidation and observed lock release.
    // A natural expiration of the 30-second RPC is not cancellation.
    assert(performance.now() - started < 25000);
    assert(invalidated() && text("rebuildCacheStatus") === "-");
    click(id("settingsBackButton"));
    click(id("refreshButton"));
    await dashboard("Dial Beta", null, null, true);
    await report("interrupt");
  }

  try {
    if (window.dialPeer) {
      stage = "peer-offline";
      await wait(() => text("codexUsageStatus")?.startsWith("Refresh failed") && !id("refreshButton").disabled);
      assert(text("accountName") === "Dial Beta" && text("tokensTotal") === "43.2K");
      assert(text("statusHeading").startsWith("Local sessions and quotas hidden"));
      await report("peer-open");
      await change("pause", "Account queries and snapshot saves paused");
      await dashboard("Dial Beta", null, null, true);
      await report("peer-paused");
      return;
    }
    if (window.dialRestart) {
      stage = "reload-paused";
      await dashboard("Dial Beta", null, null, true);
      await report("restart");
      await switchStorage(true);
      await switchStorage(false);
      click(id("refreshButton"));
      await dashboard("Dial Beta", null, null, true);
      await report("done");
      return;
    }
    await dashboard("Dial Alpha", 1234, "12.3K");
    // No mutation until the test-only command has verified the sandbox.
    await report("initial");
    stage = "offline-refresh";
    click(id("refreshButton"));
    await wait(() => text("codexUsageStatus")?.startsWith("Refresh failed") && !id("refreshButton").disabled);
    assert(text("tokensTotal") === "12.3K" && text("codexDayRange") === serviceDay);
    await report("offline");
    await preview("retention");
    await wait(() => text("historyImpactDetails")?.includes("UTC"));
    const details = text("historyImpactDetails");
    for (const days of [30, 90, 365]) {
      const start = new Date();
      start.setUTCDate(start.getUTCDate() - days + 1);
      const cutoff = start.toISOString().slice(0, 10);
      const kept = days === 30 ? 0 : 1;
      assert(details.includes(days + " days · " + kept + " recorded days since " + cutoff + ", " + (1 - kept) + " outside"));
    }
    assert(id("historyAccountConfirm").hidden && text("historyImpactDetails").includes("Simulation only."));
    click(id("historyAccountCancel"));
    click(id("settingsBackButton"));
    await report("retention");
    await change("liveOnly", "Live queries only");
    await dashboard("Dial Alpha", 2468, "24.7K");
    await report("live");
    await change("pause", "Account queries and snapshot saves paused");
    await dashboard("Dial Alpha", null);
    await report("paused");
    stage = "missing-state";
    await window.__TAURI__.core.invoke("check_context");
    openData();
    click(id("historyToggle"));
    await wait(() => visible(id("historyReview")));
    assert(text("historyStatus").includes("state file is missing"));
    assert(text("historyReview") === "Preview recovery");
    assert(text("historyStorageNote").includes("1 paused, 0 live-only and 0 protected"));
    click(id("historyReview"));
    assert(text("historyConfirm") === "Confirm recovery");
    stage = "recover-confirm";
    click(id("historyConfirm"));
    await wait(() => text("historyStatus")?.startsWith("History state restored."));
    click(id("settingsBackButton"));
    click(id("refreshButton"));
    await dashboard("Dial Alpha", null);
    await report("recovered");
    await change("deleteAndPause", "Active account snapshot deleted");
    await dashboard("Dial Alpha", null, null, true);
    await report("deleted");
    await change("restoreLocal", "Local details and tray quotas restored");
    await dashboard("Dial Alpha", null);
    await report("restored");
    await change("resume", "Account queries and snapshot saves resumed");
    await dashboard("Dial Alpha", 1234, "12.3K");
    await report("resumed");

    await report("switch");
    stage = "switch-invalidation";
    await wait(invalidated);
    click(id("refreshButton"));
    stage = "switch-refresh";
    await dashboard("Dial Beta", 4321, "43.2K", true);
    await report("beta");
    let cleared = false;
    let restored = false;
    // Tauri listeners may run in either order. Inspect the DOM mutation
    // instead of assuming the renderer already handled the hide event.
    const observer = new MutationObserver(() => { if (invalidated()) cleared = true; });
    observer.observe(id("statusHeading"), { childList: true });
    await window.__TAURI__.event.listen("dial-main-restored", () => { restored = true; });
    await report("hide");
    stage = "reopen";
    await wait(() => cleared && restored);
    observer.disconnect();
    await delay(2000);
    await dashboard("Dial Beta", 4321, "43.2K", true);
    await report("reopened");
    await raceRebuild();
  } catch {
    // Never forward exception text, DOM, paths, or provider payloads.
    await signal("fail-" + stage);
  }
})();
