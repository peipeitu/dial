import { availableRateLimitWindows, clampPercent, costMetricsAvailable, dailyUsage, missingUsageLabel } from "./usage-model.js";

function rateLimitWindowByMinutes(stats, windowMinutes) {
  const matches = availableRateLimitWindows(stats?.rateLimits).filter(
    window => Number(window.windowMinutes) === Number(windowMinutes)
  );
  return matches.find(window => window.id === "primary") || matches[0];
}

export function chartModeWindowMinutes(mode) {
  if (mode === "five-hour") return 300;
  if (mode === "weekly") return 10080;
  return null;
}

export function availableChartModes(stats) {
  const modes = ["tokens"];
  if (stats?.rateLimits?.planType !== "local_estimate") {
    for (const mode of ["five-hour", "weekly"]) {
      if (rateLimitWindowByMinutes(stats, chartModeWindowMinutes(mode))) modes.push(mode);
    }
  }
  return modes;
}

// Match the same key as the Rust history store. A previous window with the
// same duration must not provide the baseline for a new projection.
export function quotaBuckets(stats, minutes, nowMs) {
  const limit = rateLimitWindowByMinutes(stats, minutes);
  const count = minutes === 300 ? 10 : 7;
  const duration = minutes * 60_000;
  const bucketMs = duration / count;
  const reset = Date.parse(limit?.resetsAt);
  const start = (Number.isFinite(reset) ? reset : nowMs) - duration;
  const items = Array.from({ length: count }, (_, i) => ({
    timestamp: start + i * bucketMs, value: 0, estimated: false
  }));
  const pending = { items, pending: true, maxValue: 100, referenceValue: null };
  if (!limit || stats.rateLimits.planType === "local_estimate" ||
      !Number.isFinite(reset) || nowMs >= reset || nowMs < start) return pending;
  const history = stats.rateLimitHistory?.find(series =>
    series.id === limit.id && Number(series.windowMinutes) === minutes);
  const points = [];
  for (const point of history?.points || []) {
    const timestamp = Date.parse(point.timestamp);
    const used = Number(point.usedPercent);
    if (timestamp >= start && timestamp <= nowMs && point.usedPercent != null && Number.isFinite(used)) {
      points.push({ timestamp, used: clampPercent(used) });
    }
  }
  points.sort((a, b) => a.timestamp - b.timestamp);
  if (points.length < 2 || points[0].timestamp === points.at(-1).timestamp) return pending;

  let previous = null;
  let visibleActual = 0;
  for (const { timestamp, used } of points) {
    const elapsed = timestamp - start;
    const delta = previous === null ? (elapsed <= bucketMs * 1.25 ? used : 0)
      : used >= previous ? used - previous : used;
    previous = used;
    // Snapshots describe the interval ending at the sample. At an exact
    // boundary the next interval is available for projections.
    const index = Math.max(0, Math.ceil(elapsed / bucketMs) - 1);
    items[index].value += delta;
    visibleActual += delta;
  }

  const officialUsed = clampPercent(limit.usedPercent);
  const elapsedFraction = Math.max(0.01, (nowMs - start) / duration);
  const additional = Math.min(100, officialUsed / elapsedFraction) - officialUsed;
  const firstFuture = Math.ceil((nowMs - start) / bucketMs);
  for (let i = firstFuture; additional > 0 && i < count; i++) {
    items[i].value = additional / (count - firstFuture);
    items[i].estimated = true;
  }
  const referenceValue = 100 / count;
  const maxValue = Math.max(referenceValue, ...items.map(item => item.value)) * 1.12;
  return { items, pending: false, maxValue, referenceValue, visibleActual, officialUsed };
}

export function projectedRateLimitRemaining(limit, nowMs) {
  const usedPercent = Number(limit?.usedPercent);
  const resetMs = new Date(limit?.resetsAt || "").getTime();
  const windowMs = Number(limit?.windowMinutes) * 60 * 1000;
  if (!Number.isFinite(usedPercent) || limit?.usedPercent == null ||
      !Number.isFinite(resetMs) || !Number.isFinite(windowMs) || windowMs <= 0 || resetMs <= nowMs) {
    return null;
  }
  const elapsedMs = Math.max(0, Math.min(windowMs, nowMs - (resetMs - windowMs)));
  if (usedPercent === 0) return 100;
  if (elapsedMs === 0) return null;
  // Keep negative projections for the meter's status thresholds.
  return 100 - clampPercent(usedPercent) / elapsedMs * windowMs;
}

export function rateLimitMeterStatus(projectedRemaining) {
  if (projectedRemaining === null || !Number.isFinite(projectedRemaining)) return "unknown";
  if (projectedRemaining > 0) return "green";
  if (projectedRemaining >= -20) return "yellow";
  if (projectedRemaining >= -50) return "orange";
  return "red";
}

export function rateLimitSegmentCount(windowMinutes) {
  if (Number(windowMinutes) === 300) return 5;
  if (Number(windowMinutes) === 7 * 24 * 60) return 7;
  return 10;
}

export function createChartModel({ t, formatCompact, formatCurrency, formatNumber, localeForLanguage }) {
  function buildTokenBars(stats, daily = dailyUsage(stats)) {
    const { series, days, total, peak } = daily;
    const account = stats?.accountUsage;
    const priced = costMetricsAvailable(stats);
    const summary = [t(account ? "accountTokenSummary" : "localTokenSummary", { value: formatCompact(total) })];
    if (days.length < series.length) {
      summary.push(t("usageMissingDays", { available: days.length, days: series.length }));
    }
    if (account?.dataThrough) summary.push(t("usageDataThrough", { date: account.dataThrough }));
    return {
      items: series.map(({ label, date, tokens, cost }, index) => ({
        label: label || date,
        value: tokens,
        missing: tokens === null,
        displayValue: tokens === null ? t("usageMissingBucket") : `${formatCompact(tokens)} ${t("tokens")}`,
        secondaryValue: tokens === null ? "-"
          : priced && Number.isFinite(cost) ? formatCurrency(cost) : `${formatNumber(tokens)} token`,
        showLabel: series.length <= 14 || index % Math.ceil(series.length / 7) === 0
      })),
      maxValue: Math.max(peak?.tokens || 0, 1),
      formatAxis: formatCompact,
      referenceValue: null,
      interpretation: account && !account.dataThrough ? t(missingUsageLabel(account)) : summary.join(" · "),
      sourceLabel: t(account ? "accountTokenActivity" : "localTokenActivity"),
      legend: [{ label: t(account ? "actualConsumption" : "localEstimate"), estimated: false }]
    };
  }

  function buildRateLimitBars(stats, minutes, nowMs) {
    const { items, pending, maxValue, referenceValue, visibleActual, officialUsed } = quotaBuckets(stats, minutes, nowMs);
    const locale = localeForLanguage();
    const labels = new Intl.DateTimeFormat(locale,
      minutes === 300 ? { hour: "2-digit", minute: "2-digit" } : { weekday: "short" });
    const legend = [{ label: t("actualConsumption"), estimated: false }];
    if (items.some(item => item.estimated)) legend.push({ label: t("estimatedConsumption"), estimated: true });
    return {
      items: items.map(({ timestamp, value, estimated }, index) => ({
        label: labels.format(timestamp), value, estimated,
        displayValue: pending ? "-" : `${value.toFixed(value >= 10 ? 0 : 1).replace(/\.0$/, "")}%`,
        secondaryValue: t(pending ? "chartNoHistory" : estimated ? "estimatedConsumption" : "actualConsumption"),
        showLabel: minutes !== 300 || index % 2 === 0
      })),
      maxValue,
      formatAxis: value => `${Math.round(value)}%`,
      referenceValue,
      referenceLabel: pending ? "" : t(minutes === 300 ? "paceHalfHour" : "paceDaily", { value: Math.round(referenceValue) }),
      interpretation: pending ? t("chartNoHistory")
        : t("visibleSnapshotConsumption", { percent: Math.round(visibleActual), official: Math.round(officialUsed) }),
      sourceLabel: t("quotaSnapshot"),
      legend
    };
  }

  return { buildTokenBars, buildRateLimitBars };
}
