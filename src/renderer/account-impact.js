// Account actions use the current sign-in verified by the native process.
// No account identifier, arbitrary path, raw error or opaque token belongs in the preview.
export const CLEANUP_DAYS = { keep30: 30, keep90: 90, keep365: 365 };
const POLICY_TARGETS = { pause: "paused", liveOnly: "liveOnly", resume: "normal" };
export const FOLDER_ACTIONS = [...Object.keys(POLICY_TARGETS), "restoreLocal"];
export const ACTIONS = ["export", "retention", ...Object.keys(CLEANUP_DAYS), "delete", "deleteAndPause", "cleanCopy", ...FOLDER_ACTIONS];

// Inventory can rule out impossible operations. The backend re-checks the
// login and contents before preview and again immediately before writing.
export function availableActions(accountSnapshots, storage) {
  return ACTIONS.filter(action => {
    if (action === "restoreLocal") return storage?.canReviewRestore === true;
    if (Object.hasOwn(POLICY_TARGETS, action)) return POLICY_TARGETS[action] !== storage?.collection;
    return action === "cleanCopy" || accountSnapshots > 0;
  });
}

const COLLECTION_NOTES = {
  normal: "historyCollectionNormal", paused: "historyCollectionPaused", liveOnly: "historyCollectionLive"
};
const COPY_NOTES = {
  none: "historyCopyNone", contains: "historyCopyContains",
  absent: "historyCopyAbsent", unknown: "historyCopyUnknown"
};

export function collectionNote(collection, t) {
  return Object.hasOwn(COLLECTION_NOTES, collection) ? t(COLLECTION_NOTES[collection]) : "";
}

export function calendarDate(value) {
  if (typeof value !== "string" || !/^\d{4}-\d{2}-\d{2}$/.test(value)) return "—";
  const parsed = new Date(value + "T00:00:00Z");
  return Number.isFinite(parsed.getTime()) && parsed.toISOString().startsWith(value) ? value : "—";
}

function validRetention(plan) {
  const simulation = plan.retention;
  const today = new Date().toISOString().slice(0, 10);
  const intervals = Object.values(CLEANUP_DAYS);
  if (plan.revision || plan.cutoff !== null || plan.affectedDays || plan.remainingDays !== plan.days
    || plan.blocksRollback || plan.protectLocal || plan.willIsolate || plan.lastDate > today
    || simulation?.asOf !== today || !Array.isArray(simulation.windows) || simulation.windows.length !== intervals.length
    || (simulation.copyDays !== null && (plan.otherCopy !== "contains"
      || !Number.isSafeInteger(simulation.copyDays) || simulation.copyDays <= 0))) return false;
  return simulation.windows.every((row, i, rows) => {
    const start = new Date(today + "T00:00:00Z");
    start.setUTCDate(start.getUTCDate() - intervals[i] + 1);
    return row?.days === intervals[i] && row.cutoff === start.toISOString().slice(0, 10)
      && Number.isSafeInteger(row.affectedDays) && row.affectedDays >= 0
      && Number.isSafeInteger(row.remainingDays) && row.remainingDays >= 0 && row.remainingDays <= row.days
      && row.affectedDays + row.remainingDays === plan.days
      && Boolean(row.affectedDays) === (plan.firstDate < row.cutoff)
      && Boolean(row.remainingDays) === (plan.lastDate >= row.cutoff)
      && (!i || row.remainingDays >= rows[i - 1].remainingDays);
  });
}

export function validImpact(action, plan) {
  if (!ACTIONS.includes(action) || !plan || typeof plan.revision !== "string" || (action !== "retention" && (!plan.revision || plan.retention !== undefined))
    || typeof plan.collection !== "string" || !Object.hasOwn(COLLECTION_NOTES, plan.collection)
    || !["legacy", "v2"].includes(plan.mode) || typeof plan.otherCopy !== "string" || !Object.hasOwn(COPY_NOTES, plan.otherCopy)
    || [plan.hasLifetime, plan.blocksRollback, plan.protectLocal, plan.willIsolate].some(flag => typeof flag !== "boolean")
    || [plan.days, plan.affectedDays, plan.remainingDays, plan.otherSnapshots, plan.localSessions, plan.quotaSamples]
      .some(count => !Number.isSafeInteger(count) || count < 0)) return false;
  if (FOLDER_ACTIONS.includes(action)) {
    if (action === "restoreLocal" && (plan.willIsolate || plan.otherCopy === "unknown")) return false;
    return !plan.days && !plan.affectedDays && !plan.remainingDays && plan.firstDate === "" && plan.lastDate === ""
      && plan.cutoff === null && !plan.hasLifetime && !plan.blocksRollback && !plan.protectLocal
      && POLICY_TARGETS[action] !== plan.collection;
  }
  if (!plan.days || [plan.firstDate, plan.lastDate].some(date => calendarDate(date) === "—")
    || plan.firstDate > plan.lastDate) return false;
  if (action === "retention") return validRetention(plan);
  if (action === "export") return plan.affectedDays === plan.days && plan.remainingDays === plan.days;
  if (plan.affectedDays + plan.remainingDays !== plan.days) return false;
  if (Object.hasOwn(CLEANUP_DAYS, action)) return calendarDate(plan.cutoff) !== "—" && !plan.protectLocal;
  if (plan.remainingDays || plan.cutoff !== null) return false;
  return action === "cleanCopy" ? plan.otherCopy === "contains" && !plan.protectLocal : plan.protectLocal;
}

function describeFolder(action, plan, t, count) {
  const current = collectionNote(plan.collection, t);
  if (action === "restoreLocal") {
    return {
      details: [current, t("historyRestoreDetails", { sessions: count(plan.localSessions), samples: count(plan.quotaSamples) })],
      warning: t("historyRestoreWarning"), confirm: t("historyRestoreLocal")
    };
  }
  const label = { pause: "historyPause", liveOnly: "historyLiveOnly", resume: "historyResume" }[action];
  return {
    details: [current, t(label + "Details"), t("historyPolicyScope"), t("historyIdentityRule")],
    warning: [t(label + "Warning"), plan.willIsolate && t("historyPermanent")].filter(Boolean).join(" "),
    confirm: t(label)
  };
}

export function describeImpact(action, plan, t, count) {
  if (FOLDER_ACTIONS.includes(action)) return describeFolder(action, plan, t, count);
  const copy = action === "cleanCopy";
  const format = copy ? (plan.mode === "v2" ? "legacy" : "v2") : plan.mode;
  const summary = t(copy ? "historyCopySummary" : "historyAccountSummary", {
    storage: t(format === "v2" ? "historyV2" : "historyLegacy"),
    first: plan.firstDate, last: plan.lastDate, days: count(plan.days)
  });
  if (action === "retention") {
    const { asOf, windows, copyDays } = plan.retention;
    return {
      details: [
        summary, t("historyRetentionAsOf", { asOf }),
        ...windows.map(row => t("historyRetentionWindow", {
          days: row.days, cutoff: row.cutoff, affected: count(row.affectedDays), remaining: count(row.remainingDays)
        })),
        windows.some(row => !row.remainingDays) && t("historyRetentionExpired"),
        t(plan.hasLifetime ? "historyPreserveTotal" : "historyRetentionNoTotal"),
        copyDays === null ? t(COPY_NOTES[plan.otherCopy]) : t("historyRetentionCopy", { days: count(copyDays) }),
        collectionNote(plan.collection, t),
        plan.collection === "normal" && t("historyRecollect")
      ].filter(Boolean),
      warning: t("historyRetentionWarning"), confirm: ""
    };
  }
  if (action === "export") {
    return {
      details: [summary, t("historyExportDetails", { total: plan.hasLifetime ? t("historyExportTotal") : "" })],
      warning: t("historyExportWarning"), confirm: t("historyConfirmExport")
    };
  }
  const deleting = action === "delete" || action === "deleteAndPause";
  if (!deleting && !copy && (!plan.affectedDays || !plan.remainingDays)) {
    return {
      details: [summary, t(plan.affectedDays ? "historyAllExpired" : "historyNoCleanup", { cutoff: plan.cutoff })],
      warning: "", confirm: ""
    };
  }
  const scope = deleting || copy ? t(copy ? "historyCleanCopyDetails" : "historyDeleteDetails", {
    days: count(plan.days), total: plan.hasLifetime ? t("historyDeleteTotal") : ""
  }) : t("historyCutoff", {
    cutoff: plan.cutoff, affected: count(plan.affectedDays), remaining: count(plan.remainingDays)
  });
  const pausing = action === "deleteAndPause";
  return {
    details: [
      summary, scope,
      !deleting && !copy && plan.hasLifetime && t("historyPreserveTotal"),
      !copy && t("historyUnaffected", {
        others: count(plan.otherSnapshots), sessions: count(plan.localSessions), samples: count(plan.quotaSamples)
      }),
      !copy && t(COPY_NOTES[plan.otherCopy]),
      collectionNote(plan.collection, t),
      pausing && t("historyPauseDetails"),
      deleting && t("historyIdentityRule")
    ].filter(Boolean),
    warning: [
      plan.protectLocal && t(plan.willIsolate ? "historyProtectFirst" : "historyIsolate"),
      plan.willIsolate && t("historyPermanent"),
      pausing && t("historyPauseFirst"),
      copy && t("historyCopyWarning"),
      plan.blocksRollback && t("historyDisableRollback"),
      t("historyIrreversible"),
      !copy && !pausing && plan.collection === "normal" && t("historyRecollect")
    ].filter(Boolean).join(" "),
    confirm: t(copy ? "historyCleanCopy" : pausing ? "historyDeleteAndPause" : deleting ? "historyConfirmDelete" : "historyConfirmRetention")
  };
}
