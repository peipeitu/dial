// Measure the production chart and insight models without Tauri, storage or DOM work.
import assert from "node:assert/strict";
import { performance } from "node:perf_hooks";
import { createChartModel } from "../src/renderer/chart-model.js";
import { createFormatters } from "../src/renderer/formatters.js";
import { dailyUsage, usageInsights, workspaceTokenShares } from "../src/renderer/usage-model.js";

const today = new Date(2026, 5, 30, 12);
const now = today.getTime();
const size = 90;
const dates = Array.from({ length: size }, (_, i) => {
  const d = new Date(Date.UTC(2026, 5, 30 - size + 1 + i));
  return d.toISOString().slice(0, 10);
});
const windows = [300, 10080].map((windowMinutes, i) => ({
  id: i ? "secondary" : "primary", windowMinutes, usedPercent: 35, remainingPercent: 65,
  resetsAt: new Date(now + windowMinutes * 30_000).toISOString()
}));
const rateLimitHistory = windows.map(({ id, windowMinutes }) => ({
  id, windowMinutes,
  points: Array.from({ length: 512 }, (_, i) => ({
    timestamp: new Date(now - windowMinutes * 30_000 * (511 - i) / 511).toISOString(),
    usedPercent: 35 * i / 511
  }))
}));
const samples = ["codex", "claude", "copilot", "cursor", "chatgpt"].map((provider, n) => ({
  provider,
  dailySeries: dates.map((date, i) => ({ date, tokens: i % 8 ? (n + 1) * (i + 1) * 2500 : 0 })),
  totals: { totalTokens: 200_000_000 },
  workspaces: Array.from({ length: 6 }, (_, i) => ({ name: "project-" + i, value: 1_000_000 * (i + 1) })),
  ...(n === 0 ? {
    accountUsage: { dataThrough: dates.at(-1), missingDates: [dates[40], dates[55]], localTotalTokens: 100_800_000 },
    rateLimits: { windows }, rateLimitHistory
  } : {})
}));

const formats = createFormatters(() => "zh");
const charts = createChartModel(formats);
function cycle() {
  let checksum = 0;
  for (const sample of samples) {
    const daily = dailyUsage(sample);
    const bars = charts.buildTokenBars(sample, daily);
    const insights = usageInsights(daily, today);
    const shares = workspaceTokenShares(sample, formats.t("workspaceShareOther"));
    checksum += daily.total + bars.items.length + insights.metrics.activeDays + shares.length;
    for (const window of sample.rateLimits?.windows ?? []) {
      const quota = charts.buildRateLimitBars(sample, window.windowMinutes, now);
      checksum += quota.items.length + Math.round(quota.items.reduce((total, item) => total + item.value, 0));
    }
  }
  return checksum;
}

// Expected values come from the fixture, independent of model code.
let expected = 0;
for (const { dailySeries, accountUsage } of samples) {
  const known = dailySeries.filter(day => !accountUsage?.missingDates.includes(day.date));
  expected += known.reduce((sum, day) => sum + day.tokens, 0);
  expected += size + known.filter(day => day.tokens > 0).length + 7;
}
expected += 10 + 7 + 70 * 2;
for (let i = 0; i < 20; i++) assert.equal(cycle(), expected);
const timings = [];
for (let i = 0; i < 200; i++) {
  const start = performance.now();
  const checksum = cycle();
  timings.push(performance.now() - start);
  assert.equal(checksum, expected);
}
timings.sort((a, b) => a - b);
console.log(`frontend cycles=${timings.length} providers=5 days=${size} quota_points=1024 checksum=${expected} median_ms=${timings[99].toFixed(3)} p95_ms=${timings[189].toFixed(3)}`);
