const { test } = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const { createHistoryView } = require("../src/renderer/history-view.js");
const { createFormatters } = require("../src/renderer/formatters.js");

function node() {
  return {
    textContent: "", children: [], hidden: false, disabled: false,
    addEventListener(event, callback) { this[event] = callback; },
    setAttribute(name, value) { this[name] = String(value); },
    append(...children) { this.children.push(...children); },
    replaceChildren(...children) { this.children = children; }
  };
}

function fixture(overrides = {}) {
  const markup = fs.readFileSync(path.join(__dirname, "../src/renderer/components/SettingsView.vue"), "utf8");
  const nodes = Object.fromEntries([...markup.matchAll(/\bid="(history\w+)"/g)].map(([, id]) => [id, node()]));
  const requests = [];
  const switches = [];
  const previews = [];
  const applies = [];
  let language = "zh";
  const view = createHistoryView({
    document: { getElementById: id => nodes[id], createElement: node },
    ...createFormatters(() => language),
    previewAccount: action => new Promise((resolve, reject) => previews.push({ action, resolve, reject })),
    applyAccount: revision => new Promise((resolve, reject) => applies.push({ revision, resolve, reject })),
    switchStorage: (target, revision) => new Promise((resolve, reject) => switches.push({ target, revision, resolve, reject })),
    readInventory: includeLocal => new Promise((resolve, reject) => requests.push({ includeLocal, resolve, reject })),
    ...overrides
  });
  return {
    nodes, view, requests, switches, previews, applies,
    useEnglish() { language = "en"; view.renderLanguage(); },
    text() { return JSON.stringify(nodes); },
    rows() { return nodes.historyRows.children.map(row => row.children.map(cell => cell.textContent)); }
  };
}

const inventory = {
  accountSnapshots: 1, localDirectories: 2, sessions: 3000, quotaSamples: 5,
  accounts: [{ days: 90, firstDate: "2025-01-01", lastDate: "2025-03-31", name: "private" }]
};
const local = {
  sessions: 5, quotaSamples: 2, undatedSessions: 1,
  days: [{ date: "2026-02-02", tokens: null, sessions: 4 }, { date: "2026-02-01", tokens: 0, sessions: 0 }]
};

test("history requires two explicit actions and only renders allowed fields and validated dates", async () => {
  const f = fixture();
  const { historyToggle, historyPanel, historyLocalToggle } = f.nodes;
  assert.equal(historyPanel.hidden, true);
  assert.equal(f.requests.length, 0);
  const opening = historyToggle.click();
  assert.equal(f.requests[0].includeLocal, false);
  assert.equal(historyToggle["aria-expanded"], "true");
  f.requests[0].resolve({ ...inventory, local });
  await opening;
  assert.match(f.text(), /3,000/);
  assert.match(f.text(), /2025-01-01/);
  assert.match(f.text(), /多个账号/);
  assert.doesNotMatch(f.text(), /private|2026-02-02/);
  const revealing = historyLocalToggle.click();
  assert.equal(f.requests[1].includeLocal, true);
  f.requests[1].resolve({ ...inventory, local });
  await revealing;
  assert.deepEqual(f.rows(), [["2026-02-02", "4", "—"], ["2026-02-01", "0", "0"]]);
  assert.match(f.text(), /1 条会话/);
  f.useEnglish();
  assert.equal(f.requests.length, 2);
  assert.match(f.text(), /Unassigned/);
  await historyLocalToggle.click();
  assert.doesNotMatch(f.text(), /2026-02-02/);
  assert.equal(f.requests.length, 2);
  historyToggle.click();
  assert.equal(historyPanel.hidden, true);
  assert.equal(historyToggle["aria-expanded"], "false");
  assert.doesNotMatch(f.text(), /3,000|2025-01-01/);
});

test("reset clears local rows, cancels pending results and a stale rejection cannot replace a reopened view", async () => {
  const f = fixture();
  const { historyToggle, historyLocalToggle } = f.nodes;
  const first = historyToggle.click();
  f.view.reset();
  const second = historyToggle.click();
  f.requests[1].resolve(inventory);
  await second;
  f.requests[0].reject(new Error("private"));
  await first;
  assert.match(f.text(), /2025-03-31/);
  const late = historyLocalToggle.click();
  f.view.reset();
  f.requests[2].resolve({ ...inventory, local });
  await late;
  f.useEnglish();
  assert.doesNotMatch(f.text(), /2025-03-31|2026-02-02|private|3,000/);
  assert.deepEqual(f.rows(), []);
  assert.equal(f.nodes.historyPanel.hidden, true);
});

test("history page size stays bounded for many profiles and years of daily aggregates", async () => {
  const f = fixture();
  const { historyToggle, historyLocalToggle, historyNext, historyPrevious } = f.nodes;
  const opening = historyToggle.click();
  f.requests[0].resolve({ ...inventory, accountSnapshots: 31, accounts: Array(31).fill(inventory.accounts[0]) });
  await opening;
  assert.equal(f.rows().length, 10);
  assert.equal(historyPrevious.disabled, true);
  historyNext.click();
  assert.equal(historyPrevious.disabled, false);
  const days = Array.from({ length: 1095 }, (_, index) => ({
    date: new Date(Date.UTC(2026, 0, 1 - index)).toISOString().slice(0, 10),
    tokens: 1000 + index, sessions: index
  }));
  const reveal = historyLocalToggle.click();
  f.requests[1].resolve({ ...inventory, local: { ...local, days } });
  await reveal;
  assert.equal(f.rows().length, 10);
  assert.equal(historyPrevious.disabled, true);
  assert.equal(f.rows()[0][0], "2026-01-01");
  for (let i = 1; i <= 109; i++) historyNext.click();
  assert.equal(f.rows().length, 5);
  assert.equal(historyNext.disabled, true);
  assert.equal(f.rows().at(-1)[0], days.at(-1).date);
  historyPrevious.click();
  assert.equal(f.rows().length, 10);
  assert.equal(f.requests.length, 2);
  f.view.reset();
  assert.deepEqual(f.rows(), []);
  assert.doesNotMatch(f.text(), /2026-01-01|110/);
});

test("empty inventory, invalid fields and read errors are distinct and never reveal raw content", async () => {
  const f = fixture();
  const { historyToggle, historyStatus } = f.nodes;
  f.useEnglish();
  const failed = historyToggle.click();
  f.requests[0].reject(new Error("private/file.json"));
  await failed;
  assert.doesNotMatch(f.text(), /private/);
  assert.match(historyStatus.textContent, /read/i);
  f.view.reset();
  const empty = historyToggle.click();
  f.requests[1].resolve({ accountSnapshots: 0, localDirectories: 0, sessions: 0, quotaSamples: 0, accounts: [] });
  await empty;
  assert.match(historyStatus.textContent, /No /);
  assert.deepEqual(f.rows(), []);
  f.view.reset();
  const bad = historyToggle.click();
  f.requests[2].resolve({ ...inventory, accounts: [{ firstDate: "private", lastDate: "2025-02-29", days: "private" }] });
  await bad;
  assert.doesNotMatch(f.text(), /private|2025-02-29/);
});

const legacy = { mode: "legacy", revision: "opaque-9007199254740993", canMigrate: true, canRollback: false, shared: true };
const v2 = { mode: "v2", revision: "opaque-next", canMigrate: false, canRollback: true, shared: false };

async function openStorage(f, storage) {
  const ready = f.nodes.historyToggle.click();
  f.requests.at(-1).resolve({ ...inventory, storage });
  await ready;
}

test("migration and rollback require an explicit second step bound to the preview", async () => {
  for (const [storage, target] of [[legacy, "v2"], [v2, "legacy"]]) {
    const f = fixture();
    const n = f.nodes;
    await openStorage(f, storage);
    assert.equal(n.historyReview.hidden, false);
    assert.equal(n.historyConfirmation.hidden, true);
    assert.doesNotMatch(f.text(), /opaque/);
    if (storage.shared) assert.match(n.historyStorageNote.textContent, /目录保护/);
    n.historyConfirm.click();
    n.historyReview.click();
    assert.equal(n.historyConfirmation.hidden, false);
    assert.match(n.historyWarning.textContent, /退出/);
    if (target === "v2") assert.match(n.historyWarning.textContent, /副本.*旧文件.*回退/);
    n.historyCancel.click();
    n.historyConfirm.click();
    assert.equal(n.historyConfirmation.hidden, true);
    assert.equal(f.switches.length, 0);
    n.historyReview.click();
    f.useEnglish();
    assert.match(n.historyWarning.textContent, /Quit/);
    const done = n.historyConfirm.click();
    n.historyConfirm.click();
    assert.deepEqual(f.switches.map(({ target, revision }) => [target, revision]), [[target, storage.revision]]);
    f.switches[0].resolve();
    await done;
    assert.equal(n.historyStorage.hidden, true);
    assert.equal(f.requests.length, 1);
    assert.deepEqual(f.rows(), []);
  }
});

test("no storage writes from unavailable, unknown or unassigned views, or after invalidation", async () => {
  const f = fixture();
  const n = f.nodes;
  for (const storage of [null, { ...legacy, mode: "v3" }, { ...legacy, revision: "" },
    { ...legacy, canMigrate: "true" }, { ...v2, canRollback: false }]) {
    await openStorage(f, storage);
    assert.equal(n.historyReview.hidden, true);
    n.historyReview.click();
    n.historyConfirm.click();
    f.view.reset();
  }
  await openStorage(f, legacy);
  n.historyReview.click();
  const details = n.historyLocalToggle.click();
  f.requests.at(-1).resolve({ ...inventory, local, storage: v2 });
  await details;
  assert.equal(n.historyStorage.hidden, true);
  n.historyConfirm.click();
  n.historyLocalToggle.click();
  assert.equal(n.historyConfirmation.hidden, true);
  n.historyReview.click();
  f.view.reset();
  n.historyConfirm.click();
  assert.equal(f.switches.length, 0);
  assert.doesNotMatch(f.text(), /目录保护|opaque|退出/);
});

test("switch failures forget the preview and later completion cannot reopen it", async () => {
  const f = fixture();
  const n = f.nodes;
  await openStorage(f, legacy);
  n.historyReview.click();
  const denied = n.historyConfirm.click();
  f.switches[0].reject(new Error("private/file.json"));
  await denied;
  assert.match(n.historyStatus.textContent, /重新/);
  assert.doesNotMatch(f.text(), /private|opaque|2025-03-31/);
  f.view.reset();
  await openStorage(f, legacy);
  n.historyReview.click();
  const late = n.historyConfirm.click();
  f.view.reset();
  assert.equal(n.historyToggle.disabled, true);
  n.historyToggle.click();
  assert.equal(f.requests.length, 2);
  f.switches[1].resolve();
  await late;
  assert.equal(n.historyToggle.disabled, false);
  assert.equal(n.historyPanel.hidden, true);
  await openStorage(f, v2);
  assert.equal(n.historyConfirmation.hidden, true);
});

const impact = {
  revision: "opaque-account", collection: "normal", mode: "v2", firstDate: "2025-01-01", lastDate: "2025-03-31",
  days: 90, affectedDays: 60, remainingDays: 30, cutoff: "2025-03-02", hasLifetime: true,
  otherSnapshots: 2, localSessions: 31, quotaSamples: 6, otherCopy: "contains",
  blocksRollback: true, protectLocal: false, willIsolate: false, unexpectedName: "private"
};
const deleting = { ...impact, cutoff: null, affectedDays: 90, remainingDays: 0, protectLocal: true };
const exporting = { ...impact, cutoff: null, affectedDays: 90, remainingDays: 90, blocksRollback: false };
function choose(n, action) {
  n.historyAccountAction.value = action;
  n.historyAccountAction.change();
}
async function preview(f, action, data) {
  choose(f.nodes, action);
  const loading = f.nodes.historyAccountPreview.click();
  assert.equal(f.previews.at(-1).action, action);
  f.previews.at(-1).resolve(data);
  await loading;
}

test("one-off cleanup shows the active account impact and re-previews after a policy change", async () => {
  const f = fixture();
  const n = f.nodes;
  await openStorage(f, v2);
  assert.equal(n.historyAccount.hidden, false);
  n.historyAccountConfirm.click();
  assert.equal(f.previews.length, 0);
  await preview(f, "keep30", impact);
  assert.equal(n.historyStorage.hidden, true);
  assert.equal(n.historyAccountConfirm.hidden, false);
  assert.match(f.text(), /60 天.*30 天/);
  assert.match(f.text(), /2025-03-02/);
  assert.match(f.text(), /31 条.*6 次/);
  assert.match(f.text(), /副本.*当前账号/);
  assert.match(f.text(), /无法直接回退/);
  assert.match(f.text(), /刷新.*重新/);
  assert.doesNotMatch(f.text(), /private|opaque/);
  choose(n, "delete");
  assert.doesNotMatch(f.text(), /2025-03/);
  n.historyAccountConfirm.click();
  assert.equal(f.previews.length, 1);
  assert.equal(f.applies.length, 0);
  await preview(f, "delete", { ...deleting, revision: "delete-token" });
  assert.match(f.text(), /单账号.*托盘/);
  assert.match(f.text(), /中断.*快照/);
  f.useEnglish();
  assert.match(f.text(), /lifetime/i);
  assert.match(f.text(), /cannot be undone/i);
  const done = n.historyAccountConfirm.click();
  n.historyAccountConfirm.click();
  n.historyAccountPreview.click();
  n.historyConfirm.click();
  assert.equal(f.previews.length, 2);
  assert.equal(f.switches.length, 0);
  assert.deepEqual(f.applies.map(x => x.revision), ["delete-token"]);
  f.view.invalidatePreview();
  f.applies[0].resolve(true);
  await done;
  assert.match(n.historyStatus.textContent, /deleted/i);
  assert.doesNotMatch(f.text(), /2025-03|delete-token/);
});

test("zero-day changes, total expiration, malformed previews and invalid actions never apply", async () => {
  const f = fixture();
  const n = f.nodes;
  await openStorage(f, legacy);
  choose(n, "private-path");
  n.historyAccountPreview.click();
  assert.equal(f.previews.length, 0);
  await preview(f, "keep365", { ...impact, remainingDays: 90, affectedDays: 0, blocksRollback: false });
  assert.match(f.text(), /无需清理/);
  assert.equal(n.historyAccountConfirm.hidden, true);
  n.historyAccountConfirm.click();
  await preview(f, "keep90", { ...impact, remainingDays: 0, affectedDays: 90, blocksRollback: false });
  assert.match(f.text(), /整份/);
  n.historyAccountConfirm.click();
  for (const invalid of [
    { ...impact, revision: "" }, { ...impact, firstDate: "private" },
    { ...impact, affectedDays: 999 }, { ...impact, otherCopy: "private" }
  ]) {
    await preview(f, "keep30", invalid);
    n.historyAccountConfirm.click();
    assert.equal(n.historyAccountConfirm.hidden, true);
    assert.doesNotMatch(f.text(), /private|opaque/);
  }
  assert.equal(f.applies.length, 0);
});

test("account previews are cleared on cancel, loss of focus, invalidation and late responses", async () => {
  const f = fixture();
  const n = f.nodes;
  for (const stop of [() => n.historyAccountCancel.click(), f.view.blur, f.view.invalidatePreview]) {
    await openStorage(f, v2);
    await preview(f, "delete", deleting);
    stop();
    n.historyAccountConfirm.click();
    assert.doesNotMatch(f.text(), /2025-03/);
    assert.equal(n.historyPanel.hidden, true);
  }
  await openStorage(f, legacy);
  choose(n, "delete");
  const first = n.historyAccountPreview.click();
  choose(n, "export");
  const second = n.historyAccountPreview.click();
  f.previews.at(-1).reject("accountUnavailable");
  await second;
  f.previews.at(-2).resolve(deleting);
  await first;
  assert.match(n.historyStatus.textContent, /登录/);
  assert.doesNotMatch(f.text(), /2025-03/);
  n.historyAccountConfirm.click();
  assert.equal(f.applies.length, 0);
});

test("a native export dialog may blur the window without restoring sensitive data", async () => {
  for (const outcome of ["success", "cancel", "error"]) {
    const f = fixture();
    const n = f.nodes;
    await openStorage(f, legacy);
    await preview(f, "export", exporting);
    assert.match(f.text(), /明文 JSON/);
    assert.match(f.text(), /硬链接/);
    const done = n.historyAccountConfirm.click();
    f.view.blur();
    assert.doesNotMatch(f.text(), /2025-03|opaque-account/);
    assert.equal(f.applies[0].revision, "opaque-account");
    if (outcome === "error") f.applies[0].reject(new Error("private/token"));
    else f.applies[0].resolve(outcome === "success");
    await done;
    assert.match(n.historyStatus.textContent, outcome === "error" ? /核对/ : outcome === "cancel" ? /取消/ : /已导出/);
    assert.doesNotMatch(f.text(), /private|opaque|2025-03/);
  }
});

const policy = {
  ...impact, firstDate: "", lastDate: "", days: 0, affectedDays: 0, remainingDays: 0,
  cutoff: null, hasLifetime: false, blocksRollback: false
};
const copy = { ...deleting, protectLocal: false };

async function emptyInventory(f, collection, canReviewRestore = false) {
  const opening = f.nodes.historyToggle.click();
  f.requests.at(-1).resolve({
    accountSnapshots: 0, localDirectories: 0, sessions: 0, quotaSamples: 0, accounts: [],
    storage: { ...v2, shared: true, collection, canReviewRestore }
  });
  await opening;
}

test("folder controls remain available after deleting the last snapshot and require fresh confirmation", async () => {
  for (const [action, collection, warning, saved] of [
    ["pause", "normal", /all logins/i, /paused/i],
    ["liveOnly", "paused", /snapshot/i, /live/i],
    ["resume", "liveOnly", /again/i, /resumed/i],
    ["restoreLocal", "paused", /other logins/i, /restored/i]
  ]) {
    const f = fixture();
    const n = f.nodes;
    await emptyInventory(f, collection, action === "restoreLocal");
    assert.equal(n.historyAccount.hidden, false);
    assert.match(n.historyStorageNote.textContent, /当前目录/);
    assert.equal(n.historyRestoreLocal.hidden, action !== "restoreLocal");
    assert.equal(n.historyDelete.disabled, true);
    assert.equal(n.historyExport.disabled, true);
    assert.equal(n.historyCleanCopy.disabled, false);
    assert.equal(n.historyPause.disabled, collection === "paused");
    assert.equal(n.historyResume.disabled, collection === "normal");
    await preview(f, action, { ...policy, collection });
    assert.equal(n.historyAccountConfirm.hidden, false);
    assert.doesNotMatch(f.text(), /2025-03|opaque|private/);
    if (action !== "restoreLocal") assert.match(f.text(), /摘要.*凭据.*永久隔离/);
    f.useEnglish();
    assert.match(n.historyImpactDetails.children.map(p => p.textContent).join(" "), warning);
    assert.equal(f.applies.length, 0);
    const done = n.historyAccountConfirm.click();
    n.historyAccountConfirm.click();
    assert.deepEqual(f.applies.map(call => call.revision), [policy.revision]);
    f.view.invalidatePreview();
    f.applies[0].resolve(true);
    await done;
    assert.match(n.historyStatus.textContent, saved);
  }
});

test("inactive-copy cleanup names the other format and never offers to remove the active file", async () => {
  for (const [mode, target] of [["legacy", /v2/], ["v2", /旧格式/]]) {
    const f = fixture();
    const n = f.nodes;
    await emptyInventory(f, "paused");
    await preview(f, "cleanCopy", { ...copy, mode, collection: "paused", blocksRollback: mode === "v2" });
    const details = n.historyImpactDetails.children.map(p => p.textContent).join(" ");
    assert.match(details, target);
    assert.match(details, /副本.*90 天/);
    assert.match(details, /活动文件.*不变/);
    assert.doesNotMatch(details, /本次不清理该副本|删除活动文件/);
    assert.equal(details.includes("无法直接回退"), mode === "v2");
    assert.match(n.historyAccountConfirm.textContent, /副本/);
    f.view.invalidatePreview();
    n.historyAccountConfirm.click();
    assert.equal(f.applies.length, 0);
  }
});

test("deleting and pausing shows both effects and a separate interruption warning", async () => {
  const f = fixture();
  const n = f.nodes;
  await openStorage(f, v2);
  await preview(f, "deleteAndPause", deleting);
  const details = n.historyImpactDetails.children.map(p => p.textContent).join(" ");
  assert.match(details, /暂停.*查询/);
  assert.match(details, /摘要.*凭据.*永久隔离/);
  assert.match(details, /中断.*快照/);
  assert.match(details, /活动文件/);
  assert.doesNotMatch(details, /后续.*刷新.*重新/);
  assert.match(n.historyAccountConfirm.textContent, /删除.*暂停/);
  const done = n.historyAccountConfirm.click();
  f.applies[0].resolve(true);
  await done;
  assert.match(n.historyStatus.textContent, /删除.*暂停/);
});

test("mis-scoped or malformed lifecycle previews cannot be submitted", async () => {
  const f = fixture();
  const n = f.nodes;
  await openStorage(f, v2);
  choose(n, "restoreLocal");
  n.historyAccountPreview.click();
  assert.equal(f.previews.length, 0);
  for (const [action, data] of [
    ["pause", { ...policy, collection: "private" }],
    ["liveOnly", { ...policy, collection: "liveOnly" }],
    ["pause", deleting],
    ["deleteAndPause", policy],
    ["deleteAndPause", copy],
    ["cleanCopy", deleting],
    ["cleanCopy", { ...copy, otherCopy: "unknown" }],
    ["cleanCopy", { ...copy, otherCopy: "absent" }]
  ]) {
    await preview(f, action, data);
    n.historyAccountConfirm.click();
    assert.equal(n.historyAccountConfirm.hidden, true);
    assert.doesNotMatch(f.text(), /private|opaque/);
  }
  assert.equal(f.applies.length, 0);
});

test("permanent isolation cannot be bypassed or mistaken for a reversible single-account deletion", async () => {
  const f = fixture();
  const n = f.nodes;
  await openStorage(f, { ...v2, canReviewRestore: true, shared: true });
  for (const [action, plan] of [["cleanCopy", copy], ["pause", policy], ["delete", deleting], ["keep30", impact]]) {
    await preview(f, action, { ...plan, willIsolate: true });
    assert.match(n.historyImpactDetails.children.at(-1).textContent, /永久隔离.*无法/);
    assert.doesNotMatch(n.historyImpactDetails.children.at(-1).textContent, /可恢复/);
  }
  for (const denied of [{ willIsolate: true }, { otherCopy: "unknown" }]) {
    await preview(f, "restoreLocal", { ...policy, ...denied });
    n.historyAccountConfirm.click();
    assert.equal(f.applies.length, 0);
  }
  await preview(f, "restoreLocal", policy);
  assert.equal(n.historyAccountConfirm.hidden, false);
  f.view.blur();
  n.historyAccountConfirm.click();
  assert.equal(f.applies.length, 0);
  assert.equal(n.historyRestoreLocal.hidden, true);
});

test("a blocked path explains how to recover without offering a resume action", async () => {
  const f = fixture();
  const n = f.nodes;
  const opening = n.historyToggle.click();
  f.requests[0].resolve({ ...inventory, storage: {
    mode: "legacy", collection: "paused", shared: true, pathBlocked: true
  } });
  await opening;
  assert.match(n.historyStorageNote.textContent, /原来的目录路径/);
  assert.equal(n.historyAccount.hidden, true);
  n.historyAccountAction.value = "resume";
  n.historyAccountPreview.click();
  assert.equal(f.previews.length, 0);
  f.useEnglish();
  assert.match(n.historyStorageNote.textContent, /original folder path/);
});

function recoveryFixture() {
  const checks = [];
  const recoveries = [];
  const f = fixture({
    diagnoseHistory: () => new Promise((resolve, reject) => checks.push({ resolve, reject })),
    recoverHistory: revision => new Promise((resolve, reject) => recoveries.push({ revision, resolve, reject }))
  });
  return {
    ...f, checks, recoveries,
    async check(report) {
      const opening = f.nodes.historyToggle.click();
      f.requests.at(-1).reject(new Error("/private/history"));
      await Promise.resolve();
      checks.at(-1).resolve(report);
      await opening;
    }
  };
}

const recoverable = { issue: "missingState", canRecover: true, revision: "opaque-key", pausedFolders: 2, liveFolders: 1, protectedFolders: 3, extra: "private" };

test("verified recovery requires a separate review and a single confirmation without triggering migration", async () => {
  for (const issue of ["missingState", "damagedState"]) {
    const f = recoveryFixture();
    const n = f.nodes;
    await f.check({ ...recoverable, issue });
    assert.match(n.historyStatus.textContent, issue === "missingState" ? /缺失/ : /损坏/);
    assert.equal(n.historyContent.hidden, true);
    assert.equal(n.historyAccount.hidden, true);
    assert.equal(n.historyStorage.hidden, false);
    assert.match(n.historyReview.textContent, /预览恢复/);
    assert.match(n.historyStorageNote.textContent, /所有目录.*2.*1.*3/);
    n.historyConfirm.click();
    n.historyReview.click();
    assert.match(n.historyWarning.textContent, /隔离.*查询/);
    assert.equal(f.recoveries.length, 0);
    assert.doesNotMatch(f.text(), /private|opaque/);
    f.useEnglish();
    assert.match(n.historyConfirm.textContent, /Confirm recovery/);
    const pending = n.historyConfirm.click();
    n.historyConfirm.click();
    n.historyToggle.click();
    assert.deepEqual(f.recoveries.map(item => item.revision), ["opaque-key"]);
    assert.equal(n.historyStorage.hidden, true);
    f.view.invalidatePreview();
    f.recoveries[0].resolve();
    await pending;
    assert.match(n.historyStatus.textContent, /restored/);
    assert.equal(f.requests.length, 1);
    assert.equal(f.switches.length, 0);
    assert.doesNotMatch(f.text(), /private|opaque/);
  }
});

test("history diagnostics reject unknown, incomplete, ineligible and inconsistent recovery responses", async () => {
  for (const report of [
    { ...recoverable, issue: "invalidCheckpoint" }, { ...recoverable, issue: "historyMismatch" },
    { ...recoverable, issue: "interrupted" }, { ...recoverable, issue: "unavailable" },
    { ...recoverable, issue: "/private/unknown" }, { ...recoverable, issue: "__proto__" },
    { ...recoverable, canRecover: false }, { ...recoverable, canRecover: "true" },
    { ...recoverable, pausedFolders: "/private" }, { ...recoverable, liveFolders: -1 },
    { ...recoverable, revision: "" }, { ...recoverable, revision: 1 }, null
  ]) {
    const f = recoveryFixture();
    const n = f.nodes;
    await f.check(report);
    assert.equal(n.historyReview.hidden, true);
    n.historyReview.click();
    n.historyConfirm.click();
    assert.equal(f.recoveries.length, 0);
    assert.match(n.historyStorageNote.textContent, /完整备份/);
    f.useEnglish();
    assert.match(n.historyStorageNote.textContent, /complete backup/);
    assert.doesNotMatch(f.text(), /private|opaque|__proto__/);
  }
});

test("context changes cancel recovery, hide stale diagnosis and prevent stale errors from reopening the panel", async () => {
  const f = recoveryFixture();
  const n = f.nodes;
  const pending = n.historyToggle.click();
  f.requests[0].reject(new Error("private"));
  await Promise.resolve();
  assert.equal(f.checks.length, 1);
  f.view.invalidatePreview();
  f.checks[0].resolve(recoverable);
  await pending;
  assert.equal(n.historyPanel.hidden, true);
  for (const cancel of [f.view.blur, f.view.invalidatePreview, () => n.historyCancel.click()]) {
    await f.check(recoverable);
    n.historyReview.click();
    cancel();
    n.historyConfirm.click();
    assert.equal(n.historyPanel.hidden, true);
    assert.equal(f.recoveries.length, 0);
  }
  await f.check(recoverable);
  n.historyReview.click();
  const late = n.historyConfirm.click();
  f.view.reset();
  f.recoveries[0].reject(new Error("private"));
  await late;
  assert.equal(n.historyPanel.hidden, true);
  assert.equal(n.historyToggle.disabled, false);
  await f.check(recoverable);
  n.historyReview.click();
  const denied = n.historyConfirm.click();
  f.recoveries[1].reject(new Error("private"));
  await denied;
  n.historyConfirm.click();
  assert.equal(f.recoveries.length, 2);
  assert.match(n.historyStatus.textContent, /重新/);
  assert.doesNotMatch(f.text(), /opaque|private/);
});

function retentionFixture() {
  const today = Date.now();
  const ago = n => new Date(today - n * 86_400_000).toISOString().slice(0, 10);
  const windows = [[30, 0], [90, 1], [365, 2]].map(([days, remainingDays]) => ({
    days, cutoff: ago(days - 1), remainingDays, affectedDays: 3 - remainingDays
  }));
  return {
    ...impact, revision: "", days: 3, firstDate: ago(400), lastDate: ago(60),
    affectedDays: 0, remainingDays: 3, cutoff: null, blocksRollback: false,
    retention: { asOf: ago(0), windows, copyDays: 1095 }
  };
}

test("read-only retention compares sparse UTC windows without issuing a confirmation", async () => {
  const f = fixture();
  const n = f.nodes;
  const plan = retentionFixture();
  await openStorage(f, v2);
  await preview(f, "retention", plan);
  const details = () => n.historyImpactDetails.children.map(p => p.textContent).join(" ");
  assert.match(details(), /UTC.*30 日.*保留 0 天.*90 日.*保留 1 天.*365 日.*保留 2 天/);
  assert.match(details(), /全部记录过期.*累计用量.*非活动副本.*1,095.*重新获取.*离线/);
  assert.doesNotMatch(details(), /private|无法直接回退|永久隔离/);
  assert.equal(n.historyAccountConfirm.hidden, true);
  assert.equal(n.historyAccountConfirm.textContent, "");
  f.useEnglish();
  assert.match(details(), /UTC.*lifetime.*inactive copy.*Simulation only.*offline.*unknown/i);
  assert.equal(f.previews.length, 1);
  n.historyAccountConfirm.hidden = false;
  n.historyAccountConfirm.click();
  assert.equal(f.applies.length, 0);
  f.view.invalidatePreview();
  assert.equal(details(), "");
  assert.equal(n.historyPanel.hidden, true);
});

test("retention respects non-saving modes and unknown copies without implying a lifetime total", async () => {
  for (const [collection, label] of [["liveOnly", /仅实时查询/], ["paused", /已暂停/]]) {
    const f = fixture();
    const plan = retentionFixture();
    await openStorage(f, legacy);
    await preview(f, "retention", {
      ...plan, collection, hasLifetime: false, otherCopy: "unknown", retention: { ...plan.retention, copyDays: null }
    });
    const text = f.nodes.historyImpactDetails.children.map(p => p.textContent).join(" ");
    assert.match(text, label);
    assert.match(text, /没有累计用量.*无法确认.*副本/);
    assert.doesNotMatch(text, /重新获取并保存|1,095/);
    f.nodes.historyAccountCancel.click();
    assert.equal(f.nodes.historyPanel.hidden, true);
    assert.equal(f.applies.length, 0);
  }
});

test("retention rejects stale days, forged confirmations and invalid rows", async () => {
  const plan = retentionFixture();
  const { retention } = plan;
  const [first, second, last] = retention.windows;
  const f = fixture();
  const n = f.nodes;
  await openStorage(f, v2);
  for (const invalid of [
    { ...plan, revision: "opaque" },
    { ...plan, blocksRollback: true },
    { ...plan, otherCopy: "absent" },
    { ...plan, retention: { ...retention, asOf: first.cutoff } },
    { ...plan, retention: { ...retention, windows: [first, second] } },
    { ...plan, retention: { ...retention, windows: [first, second, { ...last, cutoff: "private" }] } },
    { ...plan, retention: { ...retention, windows: [first, { ...second, affectedDays: 99 }, last] } }
  ]) {
    await preview(f, "retention", invalid);
    assert.match(n.historyStatus.textContent, /无法预览/);
    assert.equal(n.historyImpactDetails.children.length, 0);
    assert.equal(n.historyAccountConfirm.hidden, true);
  }
  assert.equal(f.applies.length, 0);
});

test("backup failure identifies recovery prerequisites without exposing native errors or reusing the preview", async () => {
  const f = recoveryFixture();
  const n = f.nodes;
  await f.check({ ...recoverable, issue: "damagedState" });
  n.historyReview.click();
  const pending = n.historyConfirm.click();
  f.recoveries[0].reject("historyBackupFailed");
  await pending;
  assert.match(n.historyStatus.textContent, /原件.*空间.*硬链接/);
  assert.equal(n.historyConfirm.hidden || n.historyStorage.hidden, true);
  f.useEnglish();
  assert.match(n.historyStatus.textContent, /original.*space.*hard links/);
  assert.doesNotMatch(f.text(), /opaque|private|historyBackupFailed/);
  n.historyConfirm.click();
  assert.equal(f.recoveries.length, 1);
});
