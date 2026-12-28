import {
  ACTIONS, CLEANUP_DAYS, FOLDER_ACTIONS, availableActions, collectionNote, calendarDate, validImpact, describeImpact
} from "./account-impact.js";

const PAGE_SIZE = 10;
const STATUS_TEXT = {
  loading: "historyLoading",
  error: "historyError",
  diagnosing: "historyDiagnosing",
  recovering: "historyRecovering",
  recovered: "historyRecovered",
  recoveryFailed: "historyRecoveryFailed",
  backupFailed: "historyBackupFailed",
  switching: "historySwitching",
  switched: "historySwitched",
  switchFailed: "historySwitchFailed",
  accountChoose: "historyAccountChoose",
  accountLoading: "historyAccountLoading",
  accountUnavailable: "historyAccountUnavailable",
  accountError: "historyAccountError",
  exporting: "historyExporting",
  exported: "historyExported",
  exportCancelled: "historyExportCancelled",
  exportFailed: "historyExportFailed",
  applying: "historyApplying",
  paused: "historyPaused",
  liveOnly: "historyLiveOnlySet",
  resumed: "historyResumed",
  restored: "historyRestored",
  deletedPaused: "historyDeletedPaused",
  copyCleaned: "historyCopyCleaned",
  deleted: "historyDeleted",
  trimmed: "historyTrimmed",
  cleanupFailed: "historyCleanupFailed"
};

const COMPLETED = {
  export: "exported", delete: "deleted", deleteAndPause: "deletedPaused", cleanCopy: "copyCleaned",
  pause: "paused", liveOnly: "liveOnly", resume: "resumed", restoreLocal: "restored"
};

const DIAGNOSTICS = {
  missingState: "historyMissingState", damagedState: "historyDamagedState",
  invalidCheckpoint: "historyInvalidCheckpoint", interrupted: "historyInterrupted",
  historyMismatch: "historyMismatch", unavailable: "historyUnavailable"
};

const STORAGE_LABELS = {
  v2: ["historyMigrate", "historyMigrateWarning", "historyConfirmMigration"],
  legacy: ["historyRollback", "historyRollbackWarning", "historyConfirmRollback"],
  recover: ["historyPreviewRecovery", "historyRecoveryWarning", "historyConfirmRecovery"]
};

export function createHistoryView({
  document, t, formatNumber, readInventory, switchStorage, previewAccount, applyAccount,
  diagnoseHistory, recoverHistory
}) {
  const element = name => document.getElementById("history" + name);
  const toggle = element("Toggle");
  const localToggle = element("LocalToggle");
  const rows = element("Rows");
  const count = value => Number.isSafeInteger(value) && value >= 0 ? formatNumber(value) : "—";
  let generation = 0;
  let status = "closed";
  let inventory = null;
  let diagnosis = null;
  let local = null;
  let page = 0;
  let confirming = false;
  let submitting = false;
  const action = element("AccountAction");
  let impact = null;
  let actions = [];

  // The backend owns eligibility and binds its opaque revision to the preview.
  // Never construct a target or revision from displayed dates, counts or rows.
  function storageTarget() {
    if (diagnosis?.revision && !submitting) return "recover";
    const storage = inventory?.storage;
    if (local || submitting || typeof switchStorage !== "function"
      || typeof storage?.revision !== "string" || !storage.revision) return null;
    if (storage.mode === "legacy" && storage.canMigrate === true) return "v2";
    if (storage.mode === "v2" && storage.canRollback === true) return "legacy";
    return null;
  }

  function renderStorage() {
    const storage = local ? null : inventory?.storage;
    const known = storage?.mode === "legacy" || storage?.mode === "v2";
    const target = storageTarget();
    const [label, warning, confirm] = STORAGE_LABELS[target] || [];
    const review = element("Review");
    element("Storage").hidden = !known && !diagnosis;
    element("StorageTitle").textContent = diagnosis ? t("historyDiagnosis") : known ? t(storage.mode === "v2" ? "historyV2" : "historyLegacy") : "";
    const notes = [];
    if (diagnosis) notes.push(t(target ? "historyVerifiedState" : "historyPreserveFiles"));
    if (target === "recover") notes.push(t("historyRecoveryScope", diagnosis.scope));
    if (known && storage.pathBlocked) notes.push(t("historyPathBlocked"));
    else if (known && storage.collection) notes.push(collectionNote(storage.collection, t));
    if (known && storage.shared === true) notes.push(t(actions.includes("restoreLocal") ? "historyCanRestore" : "historyShared"));
    if (storage?.mode === "v2" && storage.canRollback === false) notes.push(t("historyRollbackBlocked"));
    element("StorageNote").textContent = notes.join(" ");
    review.hidden = !target || confirming;
    review.textContent = label ? t(label) : "";
    review.setAttribute("aria-expanded", String(confirming));
    element("Confirmation").hidden = !confirming;
    element("Warning").textContent = confirming ? t(warning) : "";
    element("Confirm").textContent = confirming ? t(confirm) : "";
    element("Cancel").textContent = confirming ? t("historyCancel") : "";
  }

  function renderAccount() {
    const managing = status.startsWith("account");
    const available = inventory && !local && !confirming && !inventory.storage?.pathBlocked
      && ["legacy", "v2"].includes(inventory.storage?.mode);
    const details = element("ImpactDetails");
    details.replaceChildren();
    element("Account").hidden = (!available && !managing) || !previewAccount || !applyAccount;
    element("AccountTitle").textContent = t("historyAccountTitle");
    for (const name of ACTIONS) {
      const id = name[0].toUpperCase() + name.slice(1);
      const option = element(id);
      option.textContent = CLEANUP_DAYS[name] ? t("historyKeepDays", { days: CLEANUP_DAYS[name] }) : t("history" + id);
      option.disabled = !actions.includes(name);
      option.hidden = option.disabled && name === "restoreLocal";
    }
    const review = element("AccountPreview");
    review.textContent = t("historyPreview");
    review.disabled = status === "accountLoading" || Boolean(impact) || !actions.includes(action.value);
    review.setAttribute("aria-expanded", String(managing));
    element("Impact").hidden = !managing;
    element("AccountCancel").textContent = t("historyCancel");
    const confirm = element("AccountConfirm");
    confirm.textContent = "";
    confirm.hidden = true;
    if (!impact) return;
    const message = describeImpact(impact.action, impact.plan, t, count);
    for (const text of message.details) {
      const paragraph = document.createElement("p");
      paragraph.textContent = text;
      details.append(paragraph);
    }
    if (message.warning) {
      const warning = document.createElement("p");
      warning.className = "history-warning";
      warning.textContent = message.warning;
      details.append(warning);
    }
    confirm.textContent = message.confirm;
    confirm.hidden = !message.confirm;
    confirm.setAttribute("data-cleanup", String(impact.action !== "export" && !FOLDER_ACTIONS.includes(impact.action)));
  }

  function renderLanguage() {
    renderStorage();
    renderAccount();
    const open = status !== "closed";
    element("Title").textContent = t("historyTitle");
    element("ReadOnly").textContent = t("historyReadOnly");
    toggle.textContent = t(open ? "historyClose" : "historyOpen");
    toggle.setAttribute("aria-expanded", String(open));
    element("Panel").hidden = !open;
    element("Content").hidden = !inventory;
    element("Status").textContent = "";
    rows.replaceChildren();
    element("Table").hidden = true;
    element("Pager").hidden = true;
    element("Page").textContent = "";
    if (!inventory) {
      localToggle.hidden = true;
      localToggle.textContent = t("historyReveal");
      for (const name of ["Caption", "First", "Second", "Third", "Scope"]) element(name).textContent = "";
      if (diagnosis) element("Status").textContent = t(DIAGNOSTICS[diagnosis.issue]);
      else if (open && STATUS_TEXT[status]) element("Status").textContent = t(STATUS_TEXT[status]);
      return;
    }

    const source = local || inventory;
    const totals = {
      accounts: count(inventory.accountSnapshots), folders: count(inventory.localDirectories),
      sessions: count(source.sessions), samples: count(source.quotaSamples)
    };
    const entries = local ? local.days : inventory.accounts;
    const empty = !local && !entries.length && !inventory.localDirectories;
    element("Status").textContent = local
      ? t("historyLocalSummary", totals)
      : empty ? t("historyEmpty") : t("historySummary", totals);
    localToggle.textContent = t(local ? "historyBack" : "historyReveal");
    localToggle.hidden = !local && !inventory.localDirectories;
    element("Scope").textContent = local ? t("historyLocalScope") : t("historyScope");
    if (local?.undatedSessions) {
      element("Scope").textContent += " " + t("historyUndated", { count: count(local.undatedSessions) });
    }
    if (!entries.length) {
      if (local) element("Scope").textContent += " " + t("historyNoDays");
      else element("Scope").textContent = empty ? "" : t("historyNoAccounts") + " · " + t("historyScope");
      return;
    }

    element("Table").hidden = false;
    element("Caption").textContent = t(local ? "historyLocal" : "historyAccounts");
    element("First").textContent = t(local ? "historyDate" : "historyFirstDate");
    element("Second").textContent = t(local ? "historySessions" : "historyLastDate");
    element("Third").textContent = t(local ? "historyTokens" : "historyDays");
    for (const item of entries.slice(page * PAGE_SIZE, (page + 1) * PAGE_SIZE)) {
      const values = local
        ? [calendarDate(item.date), count(item.sessions), count(item.tokens)]
        : [calendarDate(item.firstDate), calendarDate(item.lastDate), count(item.days)];
      const row = document.createElement("tr");
      for (const value of values) {
        const cell = document.createElement("td");
        cell.textContent = value;
        row.append(cell);
      }
      rows.append(row);
    }

    const pages = Math.ceil(entries.length / PAGE_SIZE);
    element("Pager").hidden = pages <= 1;
    element("Previous").textContent = t("historyPrevious");
    element("Next").textContent = t("historyNext");
    element("Previous").disabled = page === 0;
    element("Next").disabled = page === pages - 1;
    element("Page").textContent = t("historyPage", { page: count(page + 1), pages: count(pages) });
  }

  function clear(nextStatus) {
    generation++;
    impact = null;
    if (!nextStatus.startsWith("account")) {
      action.value = "export";
      actions = [];
    }
    confirming = false;
    status = nextStatus;
    inventory = null;
    diagnosis = null;
    local = null;
    page = 0;
    renderLanguage();
  }

  async function diagnose() {
    if (typeof diagnoseHistory !== "function") return clear("error");
    clear("diagnosing");
    const request = generation;
    let report;
    try {
      report = await diagnoseHistory();
    } catch {
      // Neither native paths nor error details belong in the diagnostic view.
    }
    if (request !== generation) return;
    const issue = typeof report?.issue === "string" && Object.hasOwn(DIAGNOSTICS, report.issue)
      ? report.issue : "unavailable";
    const counts = [report?.pausedFolders, report?.liveFolders, report?.protectedFolders];
    const eligible = (issue === "missingState" || issue === "damagedState")
      && counts.every(n => Number.isSafeInteger(n) && n >= 0)
      && report.canRecover === true && typeof report.revision === "string" && report.revision.trim()
      && typeof recoverHistory === "function";
    diagnosis = { issue, revision: eligible ? report.revision : null,
      scope: eligible ? { paused: count(counts[0]), live: count(counts[1]), protected: count(counts[2]) } : null };
    status = "diagnosed";
    renderLanguage();
  }

  async function load(includeLocal) {
    clear("loading");
    const request = generation;
    try {
      const result = await readInventory(includeLocal);
      if (request !== generation) return;
      const { accountSnapshots, localDirectories, sessions, quotaSamples, accounts, storage } = result;
      inventory = { accountSnapshots, localDirectories, sessions, quotaSamples, accounts, storage };
      local = includeLocal ? result.local : null;
      actions = storage?.pathBlocked ? [] : availableActions(accountSnapshots, storage);
      // With no active snapshot, start on a non-destructive folder action.
      if (!accountSnapshots && actions.length) action.value = actions.find(item => FOLDER_ACTIONS.includes(item));
      status = "ready";
      renderLanguage();
    } catch {
      if (request === generation) return diagnose();
    }
  }

  const reset = () => clear("closed");
  // The native export chooser takes focus. Its preview was already removed
  // on submission, so allow only the generic completion message to return.
  function blur() {
    if (status !== "exporting") reset();
  }

  action.addEventListener("change", () => {
    if (element("Account").hidden || submitting) return;
    if (status.startsWith("account")) clear("accountChoose");
    else renderAccount();
  });
  element("AccountPreview").addEventListener("click", async () => {
    const selected = action.value;
    if (submitting || element("Account").hidden || element("AccountPreview").disabled || !actions.includes(selected)) return;
    // Each account preview replaces the inventory's storage revision.
    clear("accountLoading");
    const request = generation;
    try {
      const plan = await previewAccount(selected);
      if (request !== generation || selected !== action.value) return;
      if (!validImpact(selected, plan)) return clear("accountError");
      impact = { action: selected, plan };
      status = "accountReady";
      renderLanguage();
      element("AccountCancel").focus?.();
    } catch (error) {
      if (generation === request) clear((error?.message || error) === "accountUnavailable" ? "accountUnavailable" : "accountError");
    }
  });
  element("AccountCancel").addEventListener("click", () => {
    if (!status.startsWith("account")) return;
    reset();
    toggle.focus?.();
  });
  element("AccountConfirm").addEventListener("click", async () => {
    if (!impact || impact.action === "retention" || impact.action !== action.value || element("AccountConfirm").hidden || submitting) return;
    const { action: selected, plan: { revision } } = impact;
    const exporting = selected === "export";
    submitting = true;
    toggle.disabled = true;
    clear(exporting ? "exporting" : "applying");
    const request = generation;
    try {
      const done = await applyAccount(revision);
      if (generation !== request) return;
      if (done === true) clear(COMPLETED[selected] || "trimmed");
      else if (exporting && done === false) clear("exportCancelled");
      else clear(exporting ? "exportFailed" : "cleanupFailed");
    } catch {
      if (generation === request) clear(exporting ? "exportFailed" : "cleanupFailed");
    } finally {
      submitting = false;
      toggle.disabled = false;
    }
  });
  // A successful switch emits a context event before or after the IPC reply.
  // Keep the generic acknowledgement only. Preview data was already dropped
  // at confirmation, and navigation or focus loss still resets everything.
  function invalidatePreview() {
    if (status === "loading" || status === "diagnosing" || diagnosis || inventory || status.startsWith("account")) reset();
  }

  toggle.addEventListener("click", () => {
    if (!submitting) return status === "closed" ? load(false) : reset();
  });
  element("Review").addEventListener("click", () => {
    if (!storageTarget() || confirming) return;
    confirming = true;
    renderStorage();
    renderAccount();
    element("Cancel").focus?.();
  });
  element("Cancel").addEventListener("click", () => {
    if (!confirming) return;
    if (diagnosis) {
      reset();
      toggle.focus?.();
      return;
    }
    confirming = false;
    renderStorage();
    renderAccount();
    element("Review").focus?.();
  });
  element("Confirm").addEventListener("click", async () => {
    const target = storageTarget();
    if (!confirming || !target) return;
    const recovering = target === "recover";
    const revision = recovering ? diagnosis.revision : inventory.storage.revision;
    submitting = true;
    toggle.disabled = true;
    clear(recovering ? "recovering" : "switching");
    const request = generation;
    try {
      if (recovering) await recoverHistory(revision);
      else await switchStorage(target, revision);
      if (request === generation) clear(recovering ? "recovered" : "switched");
    } catch (error) {
      const failed = error === "historyBackupFailed" ? "backupFailed" : "recoveryFailed";
      if (request === generation) clear(recovering ? failed : "switchFailed");
    } finally {
      submitting = false;
      toggle.disabled = false;
    }
  });
  localToggle.addEventListener("click", () => {
    if (!inventory || localToggle.hidden) return;
    if (!local) return load(true);
    local = null;
    page = 0;
    renderLanguage();
  });
  for (const [name, delta] of [["Previous", -1], ["Next", 1]]) {
    element(name).addEventListener("click", () => {
      if (element("Pager").hidden || element(name).disabled) return;
      page += delta;
      confirming = false;
      renderLanguage();
    });
  }
  reset();
  return { reset, blur, invalidatePreview, renderLanguage };
}
