export function clampPercent(value) {
  return Math.max(0, Math.min(100, Number(value) || 0));
}

export function availableRateLimitWindows(rateLimits) {
  if (!Array.isArray(rateLimits?.windows)) return [];
  return rateLimits.windows.filter((window) => {
    const usedPercent = Number(window?.usedPercent);
    const remainingPercent = Number(window?.remainingPercent);
    const windowMinutes = Number(window?.windowMinutes);
    return (
      window?.usedPercent != null && window.remainingPercent != null &&
      Number.isFinite(usedPercent) &&
      Number.isFinite(remainingPercent) &&
      Number.isFinite(windowMinutes) &&
      windowMinutes > 0
    );
  });
}

export function primaryRateLimit(stats) {
  const windows = availableRateLimitWindows(stats.rateLimits);
  return windows.find(window => window.id === "primary") || windows[0] || null;
}

export function availableActivityWindows(activity) {
  if (!Array.isArray(activity?.windows)) return [];
  return activity.windows.filter((window) => {
    const count = Number(window?.count);
    const windowMinutes = Number(window?.windowMinutes);
    return window?.count != null && Number.isFinite(count) && count >= 0 && Number.isFinite(windowMinutes) && windowMinutes > 0;
  });
}

export function primaryActivityWindow(stats) {
  return availableActivityWindows(stats.activity)[0] || null;
}

export function statsRatioPercent(value, total) {
  const numerator = Number(value);
  const denominator = Number(total);
  if (!Number.isFinite(numerator) || !Number.isFinite(denominator) || denominator <= 0) {
    return 0;
  }
  return (numerator / denominator) * 100;
}

export function missingUsageLabel(account) {
  return account?.error === "accountPaused" ? "accountPaused" : "usageUnavailable";
}

export function costMetricsAvailable(stats) {
  return !stats?.accountUsage && stats?.featured?.costAvailable === true;
}

export function usageDayMetrics(days, today = new Date()) {
  const todayKey = `${today.getFullYear()}-${String(today.getMonth() + 1).padStart(2, "0")}-${String(today.getDate()).padStart(2, "0")}`;
  const active = days.filter(day => Number.isFinite(Number(day.tokens)) && Number(day.tokens) > 0);
  const completed = active.filter(day => day.date < todayKey).map(day => Number(day.tokens)).sort((a, b) => a - b);
  const middle = Math.floor(completed.length / 2);
  const median = completed.length === 0 ? null
    : completed.length % 2 ? completed[middle] : (completed[middle - 1] + completed[middle]) / 2;
  return { activeDays: active.length, days: days.length, median };
}

export function workspaceTokenShares(stats, otherLabel) {
  const total = Number(stats?.accountUsage ? stats.accountUsage.localTotalTokens : stats?.totals?.totalTokens);
  if (!Number.isFinite(total) || total <= 0) return [];
  const colors = ["#36a3b8", "#f0a35b", "#df6d82", "#839bd1", "#a3b86c", "#c499c5"];
  const workspaces = (Array.isArray(stats?.workspaces) ? stats.workspaces : [])
    .filter(item => Number.isFinite(Number(item.value)) && Number(item.value) > 0)
    .sort((a, b) => Number(b.value) - Number(a.value)).slice(0, 6);
  let remaining = total;
  const shares = workspaces.map((item, index) => {
    const value = Math.min(remaining, Number(item.value));
    remaining -= value;
    return { name: item.name, value, percent: value / total * 100, color: colors[index] };
  }).filter(item => item.value > 0);
  if (remaining > 0) {
    shares.push({ name: otherLabel, other: true, value: remaining, percent: remaining / total * 100, color: "#7b8995" });
  }
  return shares;
}

// Account dates refer to server calendar buckets. A missing bucket has no value,
// whereas a reported zero is a known day and belongs in the average.
export function dailyUsage(stats) {
  const source = Array.isArray(stats?.dailySeries) ? stats.dailySeries : [];
  const account = stats?.accountUsage;
  const unavailable = account && !account.dataThrough;
  const missing = new Set(account?.missingDates || []);
  const days = [];
  let total = 0;
  let peak = null;
  const series = source.map(day => {
    const tokens = Number(day.tokens);
    if (unavailable || missing.has(day.date) || day.tokens == null || !Number.isFinite(tokens) || tokens < 0) {
      return { ...day, tokens: null };
    }
    const row = { ...day, tokens };
    days.push(row);
    total += tokens;
    if (tokens > (peak?.tokens || 0)) peak = row;
    return row;
  });
  return { series, days, total, peak };
}

export function usageInsights({ series, days, total, peak }, today) {
  const recentValues = series.slice(-14).map(day => day.tokens);
  const complete = recentValues.length === 14 && !recentValues.includes(null);
  const sum = (a, b) => a + b;
  const previous = complete ? recentValues.slice(0, 7).reduce(sum, 0) : null;
  const recent = complete ? recentValues.slice(-7).reduce(sum, 0) : null;
  return {
    metrics: usageDayMetrics(days, today),
    recentValues,
    zeroBaseline: previous === 0,
    trendPercent: previous > 0 ? (recent - previous) / previous * 100 : null,
    peakDay: peak,
    peakRatio: total > 0 ? peak.tokens * days.length / total : 0
  };
}

export function providerMode(provider) {
  if (provider === "chatgpt") return "activity";
  if (provider === "codex") return "quota";
  if (provider === "claude") return "rolling";
  return "tokens";
}
