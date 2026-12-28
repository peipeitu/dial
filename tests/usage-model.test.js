const { test } = require("node:test");
const assert = require("node:assert/strict");
const { createDashboardState } = require("../src/renderer/dashboard-state.js");
const { createFormatters, I18N } = require("../src/renderer/formatters.js");
const { availableChartModes, createChartModel, quotaBuckets } = require("../src/renderer/chart-model.js");
const {
  dailyUsage, primaryRateLimit, usageDayMetrics, usageInsights, workspaceTokenShares
} = require("../src/renderer/usage-model.js");

const start = Date.UTC(2026, 0, 1);
const at = minutes => new Date(start + minutes * 60_000).toISOString();
const window = { id: "primary", windowMinutes: 300, resetsAt: at(300), usedPercent: 10, remainingPercent: 90 };
const point = (minutes, usedPercent) => ({ timestamp: at(minutes), usedPercent });

test("current quota history matches window ID, duration and cutoff at an exact boundary", () => {
  const stats = {
    rateLimits: { windows: [window] },
    rateLimitHistory: [
      { id: "secondary", windowMinutes: 300, points: [point(1, 67), point(5, 70)] },
      { id: "primary", windowMinutes: 10080, points: [point(1, 81), point(10, 98)] },
      { id: "primary", windowMinutes: 300, points: [
        point(31, 40), point(30, 10), point(-1, 80), point(0, 2), point(12, null)
      ] }
    ]
  };
  const chart = quotaBuckets(stats, 300, Date.parse(at(30)));
  assert.equal(chart.visibleActual, 10);
  assert.equal(chart.items[0].value, 10);
  assert.equal(chart.items[0].estimated, false);
  assert.ok(chart.items.slice(1).every(item => item.estimated && item.value === 10));
  assert.equal(quotaBuckets(stats, 300, Date.parse(at(29))).pending, true);
  assert.equal(quotaBuckets(stats, 300, Date.parse(at(300))).pending, true);
  assert.equal(stats.rateLimitHistory[2].points[0].timestamp, at(31));
});

test("UI and tray use the primary quota, ignore invalid windows and exclude rolling estimates from projections", () => {
  const windows = [{ ...window, id: "secondary", windowMinutes: 10080 }, window];
  const stats = { rateLimits: { windows } };
  assert.equal(primaryRateLimit(stats), window);
  assert.deepEqual(availableChartModes(stats), ["tokens", "five-hour", "weekly"]);
  stats.rateLimits.planType = "local_estimate";
  assert.deepEqual(availableChartModes(stats), ["tokens"]);
  assert.equal(primaryRateLimit({rateLimits: {windows: [{...window, remainingPercent: null}]}}), null);
});

test("daily chart and insights agree on missing dates, known zeros, coverage, medians and totals", () => {
  const stats = {
    accountUsage: { dataThrough: "2026-01-04", missingDates: ["2026-01-02"] },
    dailySeries: [0, 4000, 12, 24].map((tokens, i) => ({ date: "2026-01-0" + (i + 1), tokens }))
  };
  const daily = dailyUsage(stats);
  const insights = usageInsights(daily, new Date(2026, 0, 4));
  const { buildTokenBars } = createChartModel(createFormatters(() => "en"));
  const bars = buildTokenBars(stats, daily);
  assert.deepEqual(bars.items.map(bar => bar.value), [0, null, 12, 24]);
  assert.deepEqual(insights.recentValues, [0, null, 12, 24]);
  assert.equal(daily.total, 36);
  assert.equal(bars.maxValue, 24);
  assert.equal(insights.peakRatio, 2);
  assert.deepEqual(insights.metrics, { activeDays: 2, days: 3, median: 12 });
  assert.equal(stats.dailySeries[1].tokens, 4000);
  assert.deepEqual(workspaceTokenShares({ ...stats, workspaces: [{name:"one",value:1}], totals:{totalTokens:10} }), []);
});

test("the state rejects stale scans and forgets identity-bearing snapshots on every refresh", () => {
  const dashboard = createDashboardState(["codex", "claude"]);
  const first = dashboard.beginScan({ showLoading: true });
  dashboard.confirmSettings({ ...dashboard.settings, activeProvider: "claude" });
  assert.equal(dashboard.isCurrentScan(first), false);
  const second = dashboard.beginScan({ showLoading: false });
  assert.equal(dashboard.finishScan(first), false);
  assert.equal(second.showLoading, true);
  assert.equal(dashboard.acceptStats(second, { account: { displayName: "A" } }), true);
  assert.equal(dashboard.finishScan(second), true);
  const third = dashboard.beginScan({ showLoading: false });
  assert.equal(dashboard.stats, null);
  assert.equal(dashboard.acceptStats(second, { account: { displayName: "A" } }), false);
  assert.equal(dashboard.failScan(third), true);
  assert.equal(dashboard.stats, null);
  assert.equal(dashboard.loadFailed, true);
});

test("both locales expose the same labels and formatting follows a runtime language switch", () => {
  assert.deepEqual(Object.keys(I18N.zh).sort(), Object.keys(I18N.en).sort());
  let lang = "en";
  const formatters = createFormatters(() => lang);
  const { buildTokenBars } = createChartModel(formatters);
  assert.equal(buildTokenBars({}).legend[0].label, "Local log estimate");
  lang = "zh";
  assert.equal(buildTokenBars({}).legend[0].label, "本地日志估算");
  assert.equal(formatters.formatCurrency(1234.5), "$1,234.50");
});

test("usage day metrics count activity and exclude today and zero days from the median", () => {
  const result = usageDayMetrics([
    { date: "2026-09-01", tokens: 100 }, { date: "2026-09-02", tokens: 200 },
    { date: "2026-09-03", tokens: 10000 }, { date: "2026-09-04", tokens: 0 },
    { date: "2026-09-05", tokens: 10 }
  ], new Date(2026, 8, 5));
  assert.deepEqual(result, { activeDays: 4, days: 5, median: 200 });
});

test("usage day metrics handle even samples and missing completed activity", () => {
  const result = [
    usageDayMetrics([{date: "2026-09-01", tokens: 100}, {date: "2026-09-02", tokens: 300}], new Date(2026, 8, 5)),
    usageDayMetrics([{date: "2026-09-05", tokens: 50}, {date: "2026-09-04", tokens: 0}], new Date(2026, 8, 5)),
    usageDayMetrics([], new Date(2026, 8, 5))
  ];
  assert.deepEqual(result, [
    { activeDays: 2, days: 2, median: 200 },
    { activeDays: 1, days: 2, median: null },
    { activeDays: 0, days: 0, median: null }
  ]);
});
