export const MIN_CHART_DAYS = 7;
const DEFAULT_CHART_DAYS = 30;
export const MAX_CHART_DAYS = 90;
const DEFAULT_AUTO_REFRESH_ENABLED = false;
const DEFAULT_AUTO_REFRESH_MINUTES = 30;
export const MAX_AUTO_REFRESH_MINUTES = 1440;

export function normalizeChartDays(value, fallback = DEFAULT_CHART_DAYS) {
  const days = Number(value);
  if (!Number.isFinite(days)) {
    return fallback;
  }
  return Math.min(MAX_CHART_DAYS, Math.max(MIN_CHART_DAYS, Math.round(days)));
}

export function normalizeAutoRefreshMinutes(value, fallback = DEFAULT_AUTO_REFRESH_MINUTES) {
  const minutes = Number(value);
  if (!Number.isFinite(minutes)) {
    return fallback;
  }
  return Math.min(MAX_AUTO_REFRESH_MINUTES, Math.max(1, Math.round(minutes)));
}

export function createDashboardState(providerIds) {
  const settings = {
    activeProvider: "codex",
    enabledProviders: [...providerIds],
    codexHome: "",
    claudeHome: "",
    copilotHome: "",
    cursorHome: "",
    chatgptHome: "",
    language: "auto",
    theme: "system",
    accentColor: "blue",
    chartDays: DEFAULT_CHART_DAYS,
    autoRefreshEnabled: DEFAULT_AUTO_REFRESH_ENABLED,
    autoRefreshMinutes: DEFAULT_AUTO_REFRESH_MINUTES
  };
  const state = {
    view: "home", homeSection: "summary", settingsSection: "settingsGeneralSection",
    choosingHome: false,
    get loading() { return Boolean(this.activeScan?.showLoading || this.choosingHome); },
    settings, stats: null, loadFailed: false, chartMode: "tokens",
    activeScan: null, diagnostics: [], rebuildResult: null, providerSelectionId: 0
  };
  let settingsWrites = Promise.resolve();

  function enabledProviders(settings = state.settings) {
    const enabled = Array.isArray(settings.enabledProviders) ? settings.enabledProviders : providerIds;
    const normalized = enabled.filter((provider) => providerIds.includes(provider));
    return normalized.length ? normalized : [...providerIds];
  }

  function isProviderEnabled(providerId, settings = state.settings) {
    return enabledProviders(settings).includes(providerId);
  }

  function providerHome(providerId, settings = state.settings) {
    return settings[providerId + "Home"] || "";
  }

  function scanKey(providerId = state.settings.activeProvider, settings = state.settings) {
    return [providerId, settings.chartDays || 30, providerHome(providerId, settings)].join("\u001f");
  }

  function invalidateProviderStats(providerId) {
    state.diagnostics = state.diagnostics.filter(entry => entry.provider !== providerId);
    if (state.rebuildResult?.provider === providerId) state.rebuildResult = null;
  }

  function discardResults() {
    state.activeScan = null;
    state.stats = null;
    state.loadFailed = true;
    state.rebuildResult = null;
    state.diagnostics = [];
    state.chartMode = "tokens";
  }

  function beginScan({ force, rebuild, showLoading }) {
    const provider = state.settings.activeProvider;
    const request = { provider, key: scanKey(), rebuild, showLoading: showLoading || Boolean(state.activeScan?.showLoading) };
    state.activeScan = request;
    state.rebuildResult = null;
    if (force || rebuild) invalidateProviderStats(provider);
    // A directory and chart period cannot identify the current login.
    // Only the backend can decide which persisted data is safe to reuse.
    state.stats = null;
    state.loadFailed = false;
    return request;
  }

  function isCurrentScan(request) {
    return request === state.activeScan && request.key === scanKey();
  }

  function acceptStats(request, stats) {
    if (!isCurrentScan(request)) return false;
    if (stats.error) invalidateProviderStats(request.provider);
    state.stats = stats;
    return true;
  }

  function failScan(request) {
    if (!isCurrentScan(request)) return false;
    invalidateProviderStats(request.provider);
    state.stats = null;
    state.loadFailed = true;
    return true;
  }

  function finishScan(request) {
    if (request !== state.activeScan) return false;
    state.activeScan = null;
    return true;
  }

  function confirmSettings(settings) {
    const base = state.settings;
    const enabled = enabledProviders(settings);
    state.settings = {
      ...settings,
      language: settings.language || "auto",
      enabledProviders: enabled,
      activeProvider: enabled.includes(settings.activeProvider) ? settings.activeProvider : enabled[0],
      chartDays: normalizeChartDays(settings.chartDays),
      autoRefreshEnabled: Boolean(settings.autoRefreshEnabled),
      autoRefreshMinutes: normalizeAutoRefreshMinutes(settings.autoRefreshMinutes)
    };
    for (const provider of providerIds) {
      if (providerHome(provider, base) !== providerHome(provider) || !isProviderEnabled(provider)) {
        invalidateProviderStats(provider);
      }
    }
    const contextChanged = scanKey(base.activeProvider, base) !== scanKey();
    if (contextChanged) {
      state.stats = null;
      state.loadFailed = false;
      if (base.activeProvider !== state.settings.activeProvider) state.chartMode = "tokens";
    }
    return {
      contextChanged,
      languageChanged: base.language !== state.settings.language,
      intervalChanged: base.autoRefreshEnabled !== state.settings.autoRefreshEnabled ||
        base.autoRefreshMinutes !== state.settings.autoRefreshMinutes
    };
  }

  function settingsPatch(nextSettings) {
    const patch = { ...nextSettings };
    if (Object.hasOwn(patch, "chartDays")) {
      patch.chartDays = normalizeChartDays(
        patch.chartDays,
        normalizeChartDays(state.settings.chartDays)
      );
    }
    if (Object.hasOwn(patch, "autoRefreshMinutes")) {
      patch.autoRefreshMinutes = normalizeAutoRefreshMinutes(
        patch.autoRefreshMinutes,
        normalizeAutoRefreshMinutes(state.settings.autoRefreshMinutes)
      );
    }
    if (Object.hasOwn(patch, "autoRefreshEnabled")) {
      patch.autoRefreshEnabled = Boolean(patch.autoRefreshEnabled);
    }
    return patch;
  }

  // The queue covers settings reads and confirmed writes. Scans are returned
  // separately so a slow provider never blocks subsequent edits.
  function enqueueSettings(operation) {
    const write = settingsWrites.then(operation);
    settingsWrites = write.catch(() => {});
    return write;
  }

  return Object.assign(state, {
    discardResults, beginScan, isCurrentScan, acceptStats, failScan, finishScan,
    isProviderEnabled, confirmSettings, settingsPatch, enqueueSettings
  });
}
