import { createHistoryView } from "./history-view.js";
import { createFormatters, I18N } from "./formatters.js";
import { createChartView } from "./chart-view.js";
import {
  createChartModel, chartModeWindowMinutes, availableChartModes,
  projectedRateLimitRemaining, rateLimitMeterStatus, rateLimitSegmentCount
} from "./chart-model.js";
import {
  availableActivityWindows, availableRateLimitWindows, clampPercent, costMetricsAvailable,
  dailyUsage, missingUsageLabel, primaryActivityWindow, primaryRateLimit, providerMode, statsRatioPercent,
  usageInsights, workspaceTokenShares
} from "./usage-model.js";
import {
  createDashboardState, normalizeChartDays, normalizeAutoRefreshMinutes,
  MIN_CHART_DAYS, MAX_CHART_DAYS, MAX_AUTO_REFRESH_MINUTES
} from "./dashboard-state.js";

const tauriCore = window.__TAURI__?.core;
const tauriWindow = window.__TAURI__?.window;
const REPOSITORY_URL = "https://github.com/peipeitu/dial";
const ISSUE_URL = "https://github.com/peipeitu/dial/issues";

function detectPlatform() {
  const platform = navigator.userAgentData?.platform || navigator.platform || "";
  const normalized = platform.toLowerCase();
  if (normalized.includes("mac")) return "darwin";
  if (normalized.includes("win")) return "windows";
  if (normalized.includes("linux")) return "linux";
  return normalized || "unknown";
}

const aiUsage = window.aiUsage || {
  platform: detectPlatform(),
  getStats: (provider) => tauriCore.invoke("get_stats", { provider }),
  rebuildStatsCache: (provider) => tauriCore.invoke("rebuild_stats_cache", { provider }),
  getScanDiagnostics: () => tauriCore.invoke("get_scan_diagnostics"),
  chooseHome: (provider) => tauriCore.invoke("choose_home", { provider }),
  readHistoryInventory: includeLocal => tauriCore.invoke("read_history_inventory", { includeLocal }),
  diagnoseHistory: () => tauriCore.invoke("diagnose_history"),
  recoverHistory: revision => tauriCore.invoke("recover_history", { revision }),
  previewAccountHistory: action => tauriCore.invoke("preview_account_history", { action }),
  applyAccountHistory: revision => tauriCore.invoke("apply_account_history", { revision }),
  switchHistoryStorage: (target, revision) => tauriCore.invoke("switch_history_storage", { target, revision }),
  checkContext: () => tauriCore.invoke("check_context"),
  getSettings: () => tauriCore.invoke("get_settings"),
  updateSettings: (settings, base) => tauriCore.invoke("update_settings", { settings, base }),
  syncTrayLanguage: (language) => tauriCore.invoke("sync_tray_language", { language }),
  checkUpdate: () => tauriCore.invoke("check_update"),
  installUpdate: () => tauriCore.invoke("install_update"),
  openExternal: (url) => tauriCore.invoke("open_external", { url }),
  startWindowDrag: async () => {
    const currentWindow = tauriWindow?.getCurrentWindow?.();
    if (currentWindow?.startDragging) {
      try {
        await currentWindow.startDragging();
        return;
      } catch {
        // Fall through to the local Rust command when the JS window API is unavailable or denied.
      }
    }
    return tauriCore.invoke("start_window_drag");
  }
};

document.body.dataset.platform = aiUsage.platform || "unknown";

let updateInfo = { supported: false, available: false, currentVersion: null, version: null };
let updateInstalling = false;
let updateCheckInProgress = false;
let updateCheckError = "";
let rateLimitCountdownTimer = null;
let settingsSavedAt = new Date();
let autoRefreshTimer = null;
let autoRefreshCountdownTimer = null;
let autoRefreshDueAt = null;
function defaultCopilotHome() {
  if (aiUsage.platform === "windows" || aiUsage.platform === "win32") {
    return "%APPDATA%/Code/User/globalStorage/github.copilot-chat";
  }
  if (aiUsage.platform === "linux") {
    return "~/.config/Code/User/globalStorage/github.copilot-chat";
  }
  return "~/Library/Application Support/Code/User/globalStorage/github.copilot-chat";
}

function defaultCursorHome() {
  if (aiUsage.platform === "windows" || aiUsage.platform === "win32") {
    return "%APPDATA%/Cursor/User/globalStorage";
  }
  if (aiUsage.platform === "linux") {
    return "~/.config/Cursor/User/globalStorage";
  }
  return "~/Library/Application Support/Cursor/User/globalStorage";
}

function defaultChatgptHome() {
  if (aiUsage.platform === "windows" || aiUsage.platform === "win32") {
    return "%APPDATA%/com.openai.chat";
  }
  if (aiUsage.platform === "linux") {
    return "~/.config/com.openai.chat";
  }
  return "~/Library/Application Support/com.openai.chat";
}

const providerAssets = window.__AI_USAGE_ASSETS__ || {};
const PROVIDERS = {
  codex: {
    label: "Codex",
    initials: "CD",
    icon: providerAssets.codexLight || providerAssets.codex || "./assets/provider-codex-light.svg",
    darkIcon: providerAssets.codexDark || "./assets/provider-codex-dark.svg",
    defaultHome: "~/.codex"
  },
  claude: {
    label: "Claude Code",
    initials: "CC",
    icon: providerAssets.claude || "./assets/provider-claude.svg",
    defaultHome: "~/.claude"
  },
  copilot: {
    label: "GitHub Copilot",
    initials: "GH",
    icon: providerAssets.copilot || "./assets/provider-copilot.svg",
    defaultHome: defaultCopilotHome()
  },
  cursor: {
    label: "Cursor",
    initials: "CU",
    icon: providerAssets.cursor || "./assets/provider-cursor.svg",
    defaultHome: defaultCursorHome()
  },
  chatgpt: {
    label: "ChatGPT",
    initials: "CG",
    icon: providerAssets.chatgpt || "./assets/provider-chatgpt.svg",
    defaultHome: defaultChatgptHome()
  }
};
const PROVIDER_IDS = Object.keys(PROVIDERS);
const dashboard = createDashboardState(PROVIDER_IDS);
const { isProviderEnabled, isCurrentScan } = dashboard;

function providerIconUrl(providerId, theme = document.body.dataset.theme) {
  const provider = PROVIDERS[providerId] || PROVIDERS.codex;
  return theme === "dark" && provider.darkIcon ? provider.darkIcon : provider.icon;
}

function setProviderImage(element, providerId) {
  element.dataset.providerLogo = providerId;
  element.src = providerIconUrl(providerId);
}

function syncProviderLogoTheme() {
  for (const image of document.querySelectorAll("img[data-provider-logo]")) {
    image.src = providerIconUrl(image.dataset.providerLogo);
  }
}

const elements = {
  documentTitle: document.querySelector("title"),
  brandSubtitle: document.getElementById("brandSubtitle"),
  primaryNav: document.getElementById("primaryNav"),
  homeView: document.getElementById("homeView"),
  settingsView: document.getElementById("settingsView"),
  homeButton: document.getElementById("homeButton"),
  trendButton: document.getElementById("trendButton"),
  activityButton: document.getElementById("activityButton"),
  settingsButton: document.getElementById("settingsButton"),
  sourceShortcutButton: document.getElementById("sourceShortcutButton"),
  providerMenuButton: document.getElementById("providerMenuButton"),
  headerProviderLogo: document.getElementById("headerProviderLogo"),
  headerProviderLabel: document.getElementById("headerProviderLabel"),
  settingsBackButton: document.getElementById("settingsBackButton"),
  settingsBackLabel: document.getElementById("settingsBackLabel"),
  settingsWindowTitle: document.getElementById("settingsWindowTitle"),
  settingsSearchInput: document.getElementById("settingsSearchInput"),
  settingsProvidersTab: document.getElementById("settingsProvidersTab"),
  settingsProviderTabs: document.getElementById("settingsProviderTabs"),
  settingsSectionDescription: document.getElementById("settingsSectionDescription"),
  settingsNoResults: document.getElementById("settingsNoResults"),
  settingsNoResultsTitle: document.getElementById("settingsNoResultsTitle"),
  settingsPersonalLabel: document.getElementById("settingsPersonalLabel"),
  settingsProvidersLabel: document.getElementById("settingsProvidersLabel"),
  settingsGeneralNavLabel: document.getElementById("settingsGeneralNavLabel"),
  settingsAppearanceNavLabel: document.getElementById("settingsAppearanceNavLabel"),
  settingsChartNavLabel: document.getElementById("settingsChartNavLabel"),
  settingsDataNavLabel: document.getElementById("settingsDataNavLabel"),
  settingsUpdateNavLabel: document.getElementById("settingsUpdateNavLabel"),
  settingsCodexNavLabel: document.getElementById("settingsCodexNavLabel"),
  settingsClaudeNavLabel: document.getElementById("settingsClaudeNavLabel"),
  settingsCopilotNavLabel: document.getElementById("settingsCopilotNavLabel"),
  settingsCursorNavLabel: document.getElementById("settingsCursorNavLabel"),
  settingsChatgptNavLabel: document.getElementById("settingsChatgptNavLabel"),
  repositoryLink: document.getElementById("repositoryLink"),
  issueLink: document.getElementById("issueLink"),
  sidebarProviderSection: document.getElementById("sidebarProviderSection"),
  sidebarProviderLabel: document.getElementById("sidebarProviderLabel"),
  providerOptions: document.getElementById("providerOptions"),
  sidebarUsageSection: document.getElementById("sidebarUsageSection"),
  sidebarUsageLabel: document.getElementById("sidebarUsageLabel"),
  overviewSourceLabel: document.getElementById("overviewSourceLabel"),
  overviewEstimateLabel: document.getElementById("overviewEstimateLabel"),
  overviewPeriod: document.getElementById("overviewPeriod"),
  overviewPeriodLabel: document.getElementById("overviewPeriodLabel"),
  overviewProviderLogo: document.getElementById("overviewProviderLogo"),
  overviewAccountName: document.getElementById("overviewAccountName"),
  overviewAccountPlan: document.getElementById("overviewAccountPlan"),
  sidebarRemainingUsage: document.getElementById("sidebarRemainingUsage"),
  sidebarPeriodMeta: document.getElementById("sidebarPeriodMeta"),
  viewEyebrow: document.getElementById("viewEyebrow"),
  viewTitle: document.getElementById("viewTitle"),
  overviewProvider: document.getElementById("overviewProvider"),
  accountInitials: document.getElementById("accountInitials"),
  accountName: document.getElementById("accountName"),
  accountPlan: document.getElementById("accountPlan"),
  errorPanel: document.getElementById("errorPanel"),
  localUsageSummary: document.getElementById("localUsageSummary"),
  codexUsageSummary: document.getElementById("codexUsageSummary"),
  codexUsageTitle: document.getElementById("codexUsageTitle"),
  codexUsageThrough: document.getElementById("codexUsageThrough"),
  codexUsageStatus: document.getElementById("codexUsageStatus"),
  codexDayLabel: document.getElementById("codexDayLabel"),
  codexDayTokens: document.getElementById("codexDayTokens"),
  codexDayRange: document.getElementById("codexDayRange"),
  codexWeekLabel: document.getElementById("codexWeekLabel"),
  codexWeekTokens: document.getElementById("codexWeekTokens"),
  codexWeekRange: document.getElementById("codexWeekRange"),
  codexMonthLabel: document.getElementById("codexMonthLabel"),
  codexMonthTokens: document.getElementById("codexMonthTokens"),
  codexMonthRange: document.getElementById("codexMonthRange"),
  todaySummaryTitle: document.getElementById("todaySummaryTitle"),
  todayTokensMeta: document.getElementById("todayTokensMeta"),
  todayCostMeta: document.getElementById("todayCostMeta"),
  todayCost: document.getElementById("todayCost"),
  periodCost: document.getElementById("periodCost"),
  periodUsageMeta: document.getElementById("periodUsageMeta"),
  periodTokens: document.getElementById("periodTokens"),
  periodTokensContext: document.getElementById("periodTokensContext"),
  todayTokens: document.getElementById("todayTokens"),
  todayTokensMeter: document.getElementById("todayTokensMeter"),
  todayCostLabel: document.getElementById("todayCostLabel"),
  periodCostLabel: document.getElementById("periodCostLabel"),
  periodTokensLabel: document.getElementById("periodTokensLabel"),
  todayTokensLabel: document.getElementById("todayTokensLabel"),
  activityTitle: document.getElementById("activityTitle"),
  threadsTotalLabel: document.getElementById("threadsTotalLabel"),
  threadsTotalMeta: document.getElementById("threadsTotalMeta"),
  threadsActiveLabel: document.getElementById("threadsActiveLabel"),
  tokensTotalLabel: document.getElementById("tokensTotalLabel"),
  updatedThisWeekLabel: document.getElementById("updatedThisWeekLabel"),
  threadsTotal: document.getElementById("threadsTotal"),
  threadsActive: document.getElementById("threadsActive"),
  tokensTotal: document.getElementById("tokensTotal"),
  updatedThisWeek: document.getElementById("updatedThisWeek"),
  lastUpdated: document.getElementById("lastUpdated"),
  rateLimitUpdated: document.getElementById("rateLimitUpdated"),
  rateLimitTitle: document.getElementById("rateLimitTitle"),
  statusHeading: document.getElementById("statusHeading"),
  quotaSourceBadge: document.getElementById("quotaSourceBadge"),
  chartSourceLabel: document.getElementById("chartSourceLabel"),
  chartHelpButton: document.getElementById("chartHelpButton"),
  chartHelpPopover: document.getElementById("chartHelpPopover"),
  chartHelpTitle: document.getElementById("chartHelpTitle"),
  chartHelpText: document.getElementById("chartHelpText"),
  chartLegend: document.getElementById("chartLegend"),
  chartInterpretation: document.getElementById("chartInterpretation"),
  chartModeButtons: Array.from(document.querySelectorAll("[data-chart-mode]")),
  usageInsightsTitle: document.getElementById("usageInsightsTitle"),
  usageInsightsMeta: document.getElementById("usageInsightsMeta"),
  workspaceShareTitle: document.getElementById("workspaceShareTitle"),
  workspaceShareScope: document.getElementById("workspaceShareScope"),
  workspaceSharePie: document.getElementById("workspaceSharePie"),
  workspaceShareTooltip: document.getElementById("workspaceShareTooltip"),
  insightTrendLabel: document.getElementById("insightTrendLabel"),
  insightTrendValue: document.getElementById("insightTrendValue"),
  insightTrendNote: document.getElementById("insightTrendNote"),
  insightSparkline: document.getElementById("insightSparkline"),
  insightPeakLabel: document.getElementById("insightPeakLabel"),
  insightPeakValue: document.getElementById("insightPeakValue"),
  insightPeakNote: document.getElementById("insightPeakNote"),
  insightActiveDaysLabel: document.getElementById("insightActiveDaysLabel"),
  insightActiveDaysValue: document.getElementById("insightActiveDaysValue"),
  insightActiveDaysNote: document.getElementById("insightActiveDaysNote"),
  insightMedianLabel: document.getElementById("insightMedianLabel"),
  insightMedianValue: document.getElementById("insightMedianValue"),
  insightMedianNote: document.getElementById("insightMedianNote"),
  insightWorkspaceLabel: document.getElementById("insightWorkspaceLabel"),
  insightWorkspaceValue: document.getElementById("insightWorkspaceValue"),
  insightWorkspaceNote: document.getElementById("insightWorkspaceNote"),
  activityMeta: document.getElementById("activityMeta"),
  modelTitle: document.getElementById("modelTitle"),
  sourceTitle: document.getElementById("sourceTitle"),
  workspaceTitle: document.getElementById("workspaceTitle"),
  recentThreadsTitle: document.getElementById("recentThreadsTitle"),
  dailyChart: document.getElementById("dailyChart"),
  chartTooltip: document.getElementById("chartTooltip"),
  quotaPanel: document.getElementById("quotaPanel"),
  rateLimitList: document.getElementById("rateLimitList"),
  modelList: document.getElementById("modelList"),
  sourceList: document.getElementById("sourceList"),
  workspaceList: document.getElementById("workspaceList"),
  recentThreads: document.getElementById("recentThreads"),
  updateButton: document.getElementById("updateButton"),
  refreshButton: document.getElementById("refreshButton"),
  autoRefreshCountdown: document.getElementById("autoRefreshCountdown"),
  chooseCodexHomeButton: document.getElementById("chooseCodexHomeButton"),
  chooseClaudeHomeButton: document.getElementById("chooseClaudeHomeButton"),
  chooseCopilotHomeButton: document.getElementById("chooseCopilotHomeButton"),
  chooseCursorHomeButton: document.getElementById("chooseCursorHomeButton"),
  chooseChatgptHomeButton: document.getElementById("chooseChatgptHomeButton"),
  codexHomeValue: document.getElementById("codexHomeValue"),
  claudeHomeValue: document.getElementById("claudeHomeValue"),
  copilotHomeValue: document.getElementById("copilotHomeValue"),
  cursorHomeValue: document.getElementById("cursorHomeValue"),
  chatgptHomeValue: document.getElementById("chatgptHomeValue"),
  settingsPanelTitle: document.getElementById("settingsPanelTitle"),
  settingsGeneralTitle: document.getElementById("settingsGeneralTitle"),
  settingsProvidersContentTitle: document.getElementById("settingsProvidersContentTitle"),
  settingsCodexProviderTitle: document.getElementById("settingsCodexProviderTitle"),
  settingsClaudeProviderTitle: document.getElementById("settingsClaudeProviderTitle"),
  settingsCopilotProviderTitle: document.getElementById("settingsCopilotProviderTitle"),
  settingsCursorProviderTitle: document.getElementById("settingsCursorProviderTitle"),
  settingsChatgptProviderTitle: document.getElementById("settingsChatgptProviderTitle"),
  settingsAppearanceTitle: document.getElementById("settingsAppearanceTitle"),
  settingsChartTitle: document.getElementById("settingsChartTitle"),
  settingsDataTitle: document.getElementById("settingsDataTitle"),
  settingsUpdateTitle: document.getElementById("settingsUpdateTitle"),
  scanProviderLabel: document.getElementById("scanProviderLabel"),
  scanProviderValue: document.getElementById("scanProviderValue"),
  latestScanLabel: document.getElementById("latestScanLabel"),
  scanDiagnosticsSummary: document.getElementById("scanDiagnosticsSummary"),
  scanDiagnosticsMeta: document.getElementById("scanDiagnosticsMeta"),
  cacheManagementLabel: document.getElementById("cacheManagementLabel"),
  rebuildCacheStatus: document.getElementById("rebuildCacheStatus"),
  rebuildCacheButton: document.getElementById("rebuildCacheButton"),
  providerEnabledLabels: Array.from(document.querySelectorAll("[data-provider-enabled-label]")),
  providerToggleLabels: Array.from(document.querySelectorAll("[data-provider-toggle-label]")),
  codexHomeLabel: document.getElementById("codexHomeLabel"),
  claudeHomeLabel: document.getElementById("claudeHomeLabel"),
  copilotHomeLabel: document.getElementById("copilotHomeLabel"),
  cursorHomeLabel: document.getElementById("cursorHomeLabel"),
  chatgptHomeLabel: document.getElementById("chatgptHomeLabel"),
  languageLabel: document.getElementById("languageLabel"),
  languageSelect: document.getElementById("languageSelect"),
  languageAutoOption: document.getElementById("languageAutoOption"),
  languageZhOption: document.getElementById("languageZhOption"),
  languageEnOption: document.getElementById("languageEnOption"),
  autoRefreshLabel: document.getElementById("autoRefreshLabel"),
  autoRefreshEnabledInput: document.getElementById("autoRefreshEnabledInput"),
  autoRefreshEnabledLabel: document.getElementById("autoRefreshEnabledLabel"),
  autoRefreshInput: document.getElementById("autoRefreshInput"),
  autoRefreshSuffix: document.getElementById("autoRefreshSuffix"),
  themeLabel: document.getElementById("themeLabel"),
  themeSystemOption: document.getElementById("themeSystemOption"),
  themeLightOption: document.getElementById("themeLightOption"),
  themeDarkOption: document.getElementById("themeDarkOption"),
  accentLabel: document.getElementById("accentLabel"),
  accentOptions: document.getElementById("accentOptions"),
  chartPeriodLabel: document.getElementById("chartPeriodLabel"),
  periodPresets: document.getElementById("periodPresets"),
  period7Button: document.getElementById("period7Button"),
  period30Button: document.getElementById("period30Button"),
  period90Button: document.getElementById("period90Button"),
  daysSuffix: document.getElementById("daysSuffix"),
  currentVersionLabel: document.getElementById("currentVersionLabel"),
  currentVersionValue: document.getElementById("currentVersionValue"),
  latestVersionLabel: document.getElementById("latestVersionLabel"),
  latestVersionValue: document.getElementById("latestVersionValue"),
  settingsUpdateStatus: document.getElementById("settingsUpdateStatus"),
  checkUpdateButton: document.getElementById("checkUpdateButton"),
  settingsInstallUpdateButton: document.getElementById("settingsInstallUpdateButton"),
  updateDialog: document.getElementById("updateDialog"),
  updateDialogEyebrow: document.getElementById("updateDialogEyebrow"),
  updateDialogTitle: document.getElementById("updateDialogTitle"),
  updateDialogSubtitle: document.getElementById("updateDialogSubtitle"),
  closeUpdateDialogButton: document.getElementById("closeUpdateDialogButton"),
  dialogCurrentVersionLabel: document.getElementById("dialogCurrentVersionLabel"),
  dialogCurrentVersion: document.getElementById("dialogCurrentVersion"),
  dialogLatestVersionLabel: document.getElementById("dialogLatestVersionLabel"),
  dialogLatestVersion: document.getElementById("dialogLatestVersion"),
  dialogPublishedAtLabel: document.getElementById("dialogPublishedAtLabel"),
  dialogPublishedAt: document.getElementById("dialogPublishedAt"),
  updateNotesTitle: document.getElementById("updateNotesTitle"),
  updateNotes: document.getElementById("updateNotes"),
  postponeUpdateButton: document.getElementById("postponeUpdateButton"),
  installUpdateButton: document.getElementById("installUpdateButton"),
  providerButtons: Array.from(document.querySelectorAll(".sidebar-provider [data-provider]")),
  settingsProviderNavButtons: Array.from(document.querySelectorAll("[data-settings-provider]")),
  enabledProviderInputs: Array.from(document.querySelectorAll("[data-enabled-provider]")),
  settingsNavButtons: Array.from(document.querySelectorAll("[data-settings-section]")),
  settingsSections: Array.from(document.querySelectorAll(".settings-list > .settings-section")),
  themeSelect: document.getElementById("themeSelect"),
  accentButtons: Array.from(document.querySelectorAll("[data-accent]")),
  periodButtons: Array.from(document.querySelectorAll("[data-days]")),
  chartDaysInput: document.getElementById("chartDaysInput"),
  settingsStatus: document.getElementById("settingsStatus"),
  settingsContent: document.querySelector(".settings-content")
};

const formatters = createFormatters(currentLanguage);
const { t, localeForLanguage, formatNumber, formatCurrency, formatCompact } = formatters;
const { buildTokenBars, buildRateLimitBars } = createChartModel(formatters);
const historyView = createHistoryView({
  document, t, formatNumber,
  readInventory: includeLocal => aiUsage.readHistoryInventory(includeLocal),
  diagnoseHistory: () => aiUsage.diagnoseHistory(),
  recoverHistory: revision => aiUsage.recoverHistory(revision),
  previewAccount: action => aiUsage.previewAccountHistory(action),
  applyAccount: revision => aiUsage.applyAccountHistory(revision),
  switchStorage: (target, revision) => aiUsage.switchHistoryStorage(target, revision)
});
let mainHidden = false;
let windowGeneration = 0;
const charts = createChartView({ document, window, elements, t, formatNumber, localeForLanguage });
const { renderChartLegend, renderUsageBarChart, hideChartTooltip } = charts;

function systemLanguage() {
  const language = [navigator.language, ...(navigator.languages || [])].filter(Boolean).find(Boolean) || "en";
  return language.toLowerCase().startsWith("zh") ? "zh" : "en";
}

function currentLanguage() {
  return dashboard.settings.language === "zh" || dashboard.settings.language === "en"
    ? dashboard.settings.language
    : systemLanguage();
}

function applyProviderEstimateText(providerId = dashboard.settings.activeProvider) {
  const mode = providerMode(providerId);
  elements.quotaPanel.hidden = mode === "tokens";
  const isChatgpt = mode === "activity";
  elements.overviewEstimateLabel.textContent = providerId === "codex" ? t("accountTokenActivity") : isChatgpt ? t("localActivityEstimate") : t("localEstimate");
  elements.overviewEstimateLabel.setAttribute(
    "title",
    providerId === "codex" ? t("accountChartHelp") : isChatgpt ? t("localActivityEstimateHint") : t("localEstimate")
  );
  elements.rateLimitTitle.textContent = isChatgpt ? t("recentActivity") : t("quotaWindows");
  elements.rateLimitTitle.setAttribute("title", isChatgpt ? t("localActivityEstimateHint") : t("quotaWindows"));
}

function formatPercent(value) {
  return `${Math.round(Number(value) || 0)}%`;
}

function formatResetTime(limit) {
  if (!limit?.resetsAt) return "-";
  const resetDate = new Date(limit.resetsAt);
  if (Number.isNaN(resetDate.getTime())) return "-";

  if (Number(limit.windowMinutes) <= 24 * 60) {
    return new Intl.DateTimeFormat(localeForLanguage(), {
      hour: "2-digit",
      minute: "2-digit"
    }).format(resetDate);
  }

  return new Intl.DateTimeFormat(localeForLanguage(), {
    month: "short",
    day: "numeric"
  }).format(resetDate);
}

function formatCountdown(value) {
  if (!value) return "-";
  const resetDate = new Date(value);
  if (Number.isNaN(resetDate.getTime())) return "-";

  let remainingSeconds = Math.max(0, Math.ceil((resetDate.getTime() - Date.now()) / 1000));
  if (remainingSeconds <= 0) return t("updatingSoon");

  const days = Math.floor(remainingSeconds / 86400);
  remainingSeconds -= days * 86400;
  const hours = Math.floor(remainingSeconds / 3600);
  remainingSeconds -= hours * 3600;
  const minutes = Math.floor(remainingSeconds / 60);
  const seconds = remainingSeconds - minutes * 60;

  if (currentLanguage() === "zh") {
    if (days > 0) return `${days}天 ${hours}小时`;
    if (hours > 0) return `${hours}小时 ${minutes}分`;
    if (minutes > 0) return `${minutes}分 ${seconds}秒`;
    return `${seconds}秒`;
  }

  if (days > 0) return `${days}d ${hours}h`;
  if (hours > 0) return `${hours}h ${minutes}m`;
  if (minutes > 0) return `${minutes}m ${seconds}s`;
  return `${seconds}s`;
}

function formatUpdateCountdown(value) {
  const countdown = formatCountdown(value);
  return countdown === "-" || countdown === t("updatingSoon") ? countdown : t("updatesIn", { time: countdown });
}

function updateRateLimitCountdowns() {
  const nodes = document.querySelectorAll("[data-reset-countdown]");
  for (const node of nodes) {
    node.textContent = formatUpdateCountdown(node.dataset.resetCountdown);
  }
  if (dashboard.view !== "home" || nodes.length === 0) {
    stopRateLimitCountdownTimer();
  }
}

function startRateLimitCountdownTimer() {
  if (rateLimitCountdownTimer !== null) return;
  rateLimitCountdownTimer = window.setInterval(updateRateLimitCountdowns, 1000);
}

function stopRateLimitCountdownTimer() {
  if (rateLimitCountdownTimer === null) return;
  window.clearInterval(rateLimitCountdownTimer);
  rateLimitCountdownTimer = null;
}

function syncRateLimitCountdownTimer() {
  if (dashboard.view === "home" && document.querySelector("[data-reset-countdown]")) {
    startRateLimitCountdownTimer();
  } else {
    stopRateLimitCountdownTimer();
  }
}

function stopAutoRefreshTimer() {
  if (autoRefreshTimer !== null) {
    window.clearTimeout(autoRefreshTimer);
  }
  autoRefreshTimer = null;
  autoRefreshDueAt = null;
  stopAutoRefreshCountdownTimer();
  renderAutoRefreshCountdown();
}

function stopAutoRefreshCountdownTimer() {
  if (autoRefreshCountdownTimer === null) return;
  window.clearInterval(autoRefreshCountdownTimer);
  autoRefreshCountdownTimer = null;
}

function renderAutoRefreshCountdown() {
  const shouldShow = Boolean(dashboard.view === "home" && dashboard.settings.autoRefreshEnabled && autoRefreshDueAt);
  elements.autoRefreshCountdown.hidden = !shouldShow;
  if (!shouldShow) return;

  const text = t("autoRefreshCountdown", { time: formatCountdown(autoRefreshDueAt) });
  elements.autoRefreshCountdown.textContent = text;
  elements.autoRefreshCountdown.setAttribute("title", text);
}

function startAutoRefreshCountdownTimer() {
  stopAutoRefreshCountdownTimer();
  renderAutoRefreshCountdown();
  if (!autoRefreshDueAt || !dashboard.settings.autoRefreshEnabled) return;
  autoRefreshCountdownTimer = window.setInterval(renderAutoRefreshCountdown, 1000);
}

function autoRefreshDelayMs() {
  if (mainHidden || !dashboard.settings.autoRefreshEnabled) {
    return 0;
  }
  const minutes = normalizeAutoRefreshMinutes(dashboard.settings.autoRefreshMinutes);
  return minutes * 60 * 1000;
}

function scheduleAutoRefreshTimer() {
  stopAutoRefreshTimer();
  const delay = autoRefreshDelayMs();
  if (delay <= 0) return;
  autoRefreshDueAt = new Date(Date.now() + delay);
  startAutoRefreshCountdownTimer();
  autoRefreshTimer = window.setTimeout(async () => {
    autoRefreshTimer = null;
    autoRefreshDueAt = null;
    stopAutoRefreshCountdownTimer();
    renderAutoRefreshCountdown();
    if (dashboard.loading) {
      scheduleAutoRefreshTimer();
      return;
    }
    await refreshStats({ force: true, showLoading: false });
  }, delay);
}

function resetAutoRefreshTimer() {
  scheduleAutoRefreshTimer();
}

function formatLimitLabel(limit) {
  const minutes = Number(limit?.windowMinutes) || 0;
  if (minutes === 300) return currentLanguage() === "zh" ? "5 小时" : "5 hours";
  if (minutes === 10080) return currentLanguage() === "zh" ? "每周" : "Weekly";
  if (minutes >= 10080 && minutes % 10080 === 0) {
    const weeks = minutes / 10080;
    return currentLanguage() === "zh" ? `${weeks} 周` : `${weeks} weeks`;
  }
  if (minutes >= 1440 && minutes % 1440 === 0) {
    const days = minutes / 1440;
    return currentLanguage() === "zh" ? `${days} 天` : `${days} days`;
  }
  if (minutes >= 60 && minutes % 60 === 0) {
    const hours = minutes / 60;
    return currentLanguage() === "zh" ? `${hours} 小时` : `${hours} hours`;
  }
  return currentLanguage() === "zh" ? `${minutes} 分钟` : `${minutes} minutes`;
}

function formatLimitMeta(limit, rolling) {
  const label = formatLimitLabel(limit);
  return limit?.resetsAt ? t(rolling ? "rollingUpdate" : "resetAt", { label, time: formatResetTime(limit) }) : label;
}

function displaySourceName(name) {
  if (name === "子任务" || name === "Subtask") return t("subtask");
  if (!name || name === "Unknown") return t("unknown");
  return name;
}

function parseDateValue(value) {
  if (!value) return null;
  const date = new Date(value);
  if (!Number.isNaN(date.getTime())) return date;
  if (typeof value !== "string") return null;

  const tauriDate = value
    .trim()
    .match(/^(\d{4}-\d{2}-\d{2}) (\d{2}:\d{2}:\d{2}(?:\.\d+)?) ([+-]\d{2}:\d{2}):00$/);
  if (!tauriDate) return null;

  const normalized = new Date(`${tauriDate[1]}T${tauriDate[2]}${tauriDate[3]}`);
  return Number.isNaN(normalized.getTime()) ? null : normalized;
}

function formatDate(value) {
  const date = parseDateValue(value);
  if (!date) return "-";
  return new Intl.DateTimeFormat(localeForLanguage(), {
    month: "short",
    day: "numeric",
    hour: "2-digit",
    minute: "2-digit"
  }).format(date);
}

function formatTime(value) {
  const date = parseDateValue(value);
  if (!date) return "-";
  return new Intl.DateTimeFormat(localeForLanguage(), {
    hour: "2-digit",
    minute: "2-digit"
  }).format(date);
}

function renderSettingsStatus() {
  elements.settingsStatus.textContent = t("settingsSavedAt", { time: formatTime(settingsSavedAt) });
}

function scanDiagnosticsForProvider(providerId) {
  return dashboard.diagnostics.find((diagnostics) => diagnostics.provider === providerId) || null;
}

function activeScanDiagnostics() {
  return scanDiagnosticsForProvider(dashboard.settings.activeProvider);
}

function scanDiagnosticsProblem(diagnostics) {
  if (!diagnostics) {
    return { kind: "unverified", failedFiles: 0 };
  }
  const failedFiles = Number(diagnostics.failedFiles) || 0;
  if (diagnostics.cacheWriteSkipped) {
    return { kind: "write-skipped", failedFiles };
  }
  if (diagnostics.cacheWriteSucceeded === false) {
    if (diagnostics.cacheStatus === "busy") return { kind: "busy", failedFiles };
    if (diagnostics.cacheStatus === "unavailable") return { kind: "unavailable", failedFiles };
    return { kind: "write-failed", failedFiles };
  }
  if (failedFiles > 0) {
    return { kind: "scan-failed", failedFiles };
  }
  return null;
}

function scanDiagnosticsProblemText(problem, isRebuildResult = false) {
  if (!problem) return "";
  if (problem.kind === "write-skipped") {
    return t("cacheWriteSkipped", { count: formatNumber(problem.failedFiles) });
  }
  if (problem.kind === "busy") return t("cacheBusy");
  if (problem.kind === "unavailable") return t("cacheUnavailable");
  if (problem.kind === "write-failed") {
    return t("cacheWriteFailed");
  }
  if (problem.kind === "scan-failed") {
    return t("scanCompletedWithFailures", { count: formatNumber(problem.failedFiles) });
  }
  return isRebuildResult ? t("cacheRebuildUnverified") : "";
}

function renderScanDiagnostics() {
  const provider = PROVIDERS[dashboard.settings.activeProvider] || PROVIDERS.codex;
  const diagnostics = activeScanDiagnostics();
  const rebuildResult =
    dashboard.rebuildResult?.provider === dashboard.settings.activeProvider ? dashboard.rebuildResult : null;

  elements.scanProviderValue.textContent = provider.label;
  if (diagnostics) {
    elements.scanDiagnosticsSummary.textContent = t("scanSummary", {
      elapsed: formatNumber(diagnostics.elapsedMs),
      hits: formatNumber(diagnostics.cacheHits),
      files: formatNumber(diagnostics.totalFiles),
      rate: Math.round(Number(diagnostics.cacheHitRate) || 0)
    });
    elements.scanDiagnosticsMeta.textContent = t("scanMeta", {
      parsed: formatNumber(diagnostics.parsedFiles),
      deleted: formatNumber(diagnostics.deletedFiles),
      failed: formatNumber(diagnostics.failedFiles)
    });
    if (diagnostics.missingFiles > 0) {
      elements.scanDiagnosticsMeta.textContent += " · " + t("scanMissingLogs", {
        count: formatNumber(diagnostics.missingFiles)
      });
    }
  } else {
    elements.scanDiagnosticsSummary.textContent = t("noScanDiagnostics");
    elements.scanDiagnosticsMeta.textContent = "-";
  }

  const diagnosticsProblem =
    rebuildResult?.problem || (diagnostics ? scanDiagnosticsProblem(diagnostics) : null);
  if (dashboard.activeScan?.rebuild) {
    elements.rebuildCacheStatus.textContent = t("rebuildingCache");
  } else if (rebuildResult?.error) {
    elements.rebuildCacheStatus.textContent = rebuildResult.error;
  } else if (diagnosticsProblem) {
    elements.rebuildCacheStatus.textContent = scanDiagnosticsProblemText(
      diagnosticsProblem,
      Boolean(rebuildResult)
    );
  } else if (rebuildResult) {
    elements.rebuildCacheStatus.textContent = t("cacheRebuildComplete");
  } else {
    elements.rebuildCacheStatus.textContent = diagnostics ? t("scanCacheReady") : "-";
  }

  elements.rebuildCacheButton.disabled = dashboard.loading;
  elements.rebuildCacheButton.textContent = dashboard.activeScan?.rebuild ? t("rebuildingCache") : t("rebuildCache");
}

async function refreshScanDiagnostics(request) {
  try {
    const diagnostics = await aiUsage.getScanDiagnostics();
    if (!isCurrentScan(request)) return false;
    dashboard.diagnostics = Array.isArray(diagnostics) ? diagnostics : [];
    renderScanDiagnostics();
    return true;
  } catch {
    if (!isCurrentScan(request)) return false;
    dashboard.diagnostics = [];
    renderScanDiagnostics();
    return false;
  }
}

function updateTodayTokensMeter(percent) {
  const normalized = Number.isFinite(percent) ? Math.min(100, Math.max(0, percent)) : 0;
  const visiblePercent = normalized > 0 ? Math.max(3, normalized) : 0;
  const rounded = Math.round(normalized);
  const label = t("todayTokenUsageShare", { percent: rounded });
  elements.todayTokensMeter.style.setProperty("--today-token-progress", `${visiblePercent}%`);
  elements.todayTokensMeter.setAttribute("aria-valuenow", String(rounded));
  elements.todayTokensMeter.setAttribute("aria-label", label);
  elements.todayTokensMeter.setAttribute("title", label);
}

function renderCodexAccountUsage(stats, providerId = dashboard.settings.activeProvider) {
  const isCodex = providerId === "codex";
  elements.codexUsageSummary.hidden = !isCodex;
  elements.localUsageSummary.hidden = isCodex;
  const usage = isCodex ? stats?.accountUsage : null;
  const missing = t(missingUsageLabel(usage));
  elements.codexUsageTitle.textContent = t("accountTokens");
  elements.codexUsageThrough.textContent = t("usageDataThrough", { date: usage?.dataThrough || "-" });
  elements.codexUsageThrough.setAttribute("title", usage?.fetchedAt ? t("updatedAt", { date: formatDate(usage.fetchedAt) }) : "");
  for (const [name, days] of [["Day", 1], ["Week", 7], ["Month", 30]]) {
    const period = usage?.windows?.find(window => window.days === days);
    elements[`codex${name}Label`].textContent = t("periodTokens", { days });
    elements[`codex${name}Tokens`].textContent = period ? formatCompact(period.tokens) : "-";
    elements[`codex${name}Tokens`].setAttribute("title", period ? `${formatNumber(period.tokens)} token` : missing);
    const range = period ? (days === 1 ? period.endDate : `${period.startDate} – ${period.endDate}`) : "-";
    const coverage = period && period.availableDays < days
      ? t("usageMissingDays", { available: period.availableDays, days }) : "";
    elements[`codex${name}Range`].textContent = coverage || range;
    elements[`codex${name}Range`].setAttribute("title", coverage ? `${range} · ${coverage}` : range);
  }
  elements.codexUsageStatus.textContent = !stats && !dashboard.loadFailed ? t("usageLoading")
    : !usage?.dataThrough ? missing
    : usage.liveOnly ? t("usageLiveOnly")
    : usage.cached ? t(usage.error ? "usageCached" : "usageNewer")
    : usage.identityAvailable === false ? t("usageTransient") : t("usageCalendarDays");
  elements.codexUsageStatus.setAttribute("title", usage?.dataThrough ? t("usageCalendarDays") : elements.codexUsageStatus.textContent);
}

function renderCostMetricLabels(chartDays) {
  elements.todayCostLabel.textContent = t("todayCost");
  elements.periodCostLabel.textContent = t("periodCost", { days: chartDays });
  elements.todayCostLabel.removeAttribute("title");
  elements.periodCostLabel.removeAttribute("title");
  elements.todayCost.removeAttribute("title");
  elements.periodCost.removeAttribute("title");
}

function renderCostMetricValues(stats) {
  if (costMetricsAvailable(stats)) {
    elements.todayCost.textContent = formatCurrency(stats.featured.todayCost);
    elements.periodCost.textContent = formatCurrency(stats.featured.periodCost);
    elements.todayCost.removeAttribute("title");
    elements.periodCost.removeAttribute("title");
  } else {
    elements.todayCost.textContent = t("notAvailable");
    elements.periodCost.textContent = t("notAvailable");
    elements.todayCostLabel.setAttribute("title", t("costUnavailable"));
    elements.periodCostLabel.setAttribute("title", t("costUnavailable"));
    elements.todayCost.setAttribute("title", t("costUnavailable"));
    elements.periodCost.setAttribute("title", t("costUnavailable"));
  }
}

let renderedLanguage;

function applyLanguage() {
  historyView.renderLanguage();
  const lang = currentLanguage();
  renderedLanguage = lang;
  const chartDays = dashboard.settings.chartDays || 30;

  document.documentElement.lang = lang === "zh" ? "zh-CN" : "en";
  elements.documentTitle.textContent = "Dial";
  elements.brandSubtitle.textContent = t("brandSubtitle");
  elements.primaryNav.setAttribute("aria-label", t("primaryNavigation"));
  elements.homeButton.textContent = t("summary");
  elements.trendButton.textContent = t("trend");
  elements.activityButton.textContent = t("activityTab");
  elements.sourceShortcutButton.textContent = t("switchDataSource");
  elements.settingsButton.setAttribute("aria-label", t("settings"));
  elements.settingsButton.setAttribute("title", t("settings"));
  elements.settingsBackLabel.textContent = t("backToApp");
  elements.settingsWindowTitle.textContent = t("settings");
  elements.settingsSearchInput.placeholder = t("settingsSearch");
  elements.settingsSearchInput.setAttribute("aria-label", t("settingsSearch"));
  elements.settingsNoResultsTitle.textContent = t("settingsNoResults");
  elements.settingsPersonalLabel.textContent = t("personal");
  elements.settingsProvidersLabel.textContent = t("providers");
  elements.settingsGeneralNavLabel.textContent = t("general");
  elements.settingsAppearanceNavLabel.textContent = t("appearance");
  elements.settingsChartNavLabel.textContent = t("chart");
  elements.settingsDataNavLabel.textContent = t("dataAndCache");
  elements.settingsUpdateNavLabel.textContent = t("updates");
  elements.settingsCodexNavLabel.textContent = PROVIDERS.codex.label;
  elements.settingsClaudeNavLabel.textContent = PROVIDERS.claude.label;
  elements.settingsCopilotNavLabel.textContent = PROVIDERS.copilot.label;
  elements.settingsCursorNavLabel.textContent = PROVIDERS.cursor.label;
  elements.settingsChatgptNavLabel.textContent = PROVIDERS.chatgpt.label;
  elements.repositoryLink.setAttribute("aria-label", t("repository"));
  elements.repositoryLink.setAttribute("title", t("repository"));
  elements.issueLink.setAttribute("aria-label", t("feedback"));
  elements.issueLink.setAttribute("title", t("feedback"));
  elements.sidebarProviderSection.setAttribute("aria-label", t("aiService"));
  elements.sidebarProviderLabel.textContent = t("aiService");
  elements.providerOptions.setAttribute("aria-label", t("aiService"));
  elements.sidebarUsageSection.setAttribute("aria-label", t("periodUsage"));
  elements.sidebarUsageLabel.textContent = t("remainingUsage");
  elements.updateButton.setAttribute("aria-label", t("updateAvailable", { version: updateInfo.version || "" }).trim());
  elements.updateButton.setAttribute("title", t("updateAvailable", { version: updateInfo.version || "" }).trim());
  elements.refreshButton.setAttribute("aria-label", t("refresh"));
  elements.refreshButton.setAttribute("title", t("refresh"));
  renderAutoRefreshCountdown();
  elements.overviewSourceLabel.textContent = t("dataSource");
  applyProviderEstimateText();
  renderCostMetricLabels(chartDays);
  elements.periodTokensLabel.textContent = t("periodTokens", { days: chartDays });
  elements.periodUsageMeta.dataset.periodLabel = t("periodAccumulated", { days: chartDays });
  elements.periodUsageMeta.textContent = dashboard.stats?.accountUsage ? t("accountTokenActivity") : t("localRecordsOnly");
  if (dashboard.stats) {
    elements.periodTokensContext.textContent = t("periodTokenContext", {
      total: formatCompact(dashboard.stats.totals.totalTokens),
      latest: formatCompact(dashboard.stats.featured.latestTokenUsage)
    });
  }
  elements.todaySummaryTitle.textContent = t("todaySummary");
  elements.todayTokensLabel.textContent = t("todayTokens");
  elements.todayTokensMeta.textContent = t("localEstimate");
  elements.todayCostMeta.textContent = t("todayCostMeta");
  updateTodayTokensMeter(
    dashboard.stats ? statsRatioPercent(dashboard.stats.featured.todayTokens, dashboard.stats.featured.periodTokens) : 0
  );
  elements.threadsTotalLabel.textContent = t("threadsTotal");
  elements.threadsTotalLabel.setAttribute("title", t("threadsTotalHint"));
  elements.threadsTotal.setAttribute("title", t("threadsTotalHint"));
  elements.threadsTotalMeta.textContent = t("allLocalRecords");
  elements.threadsTotalMeta.setAttribute("title", t("threadsTotalHint"));
  elements.threadsActiveLabel.textContent = t("threadsActive");
  elements.tokensTotalLabel.textContent = t("tokensTotal");
  elements.updatedThisWeekLabel.textContent = t("updatedThisWeek");
  elements.activityTitle.textContent = dashboard.chartMode === "tokens"
    ? t("activityTrend", { days: chartDays }) : t("quotaConsumption");
  for (const button of elements.chartModeButtons) {
    if (button.dataset.chartMode === "five-hour") {
      button.textContent = formatLimitLabel({ windowMinutes: 300 });
    } else if (button.dataset.chartMode === "weekly") {
      button.textContent = formatLimitLabel({ windowMinutes: 10080 });
    } else {
      button.textContent = "Token";
    }
  }
  renderChartHelp();
  elements.modelTitle.textContent = t("models");
  elements.sourceTitle.textContent = t("sources");
  elements.workspaceTitle.textContent = t("workspaces");
  elements.recentThreadsTitle.textContent = t("recentThreads");
  elements.usageInsightsTitle.textContent = t("usageInsights");
  elements.usageInsightsMeta.textContent = t(dashboard.stats?.accountUsage ? "accountInsightsMeta" : "usageInsightsMeta");
  renderCodexAccountUsage(dashboard.stats);
  elements.settingsPanelTitle.textContent = t("settingsGeneralTitle");
  elements.settingsGeneralTitle.textContent = t("settingsAppGroup");
  elements.settingsProvidersContentTitle.textContent = t("providers");
  elements.settingsCodexProviderTitle.textContent = PROVIDERS.codex.label;
  elements.settingsClaudeProviderTitle.textContent = PROVIDERS.claude.label;
  elements.settingsCopilotProviderTitle.textContent = PROVIDERS.copilot.label;
  elements.settingsCursorProviderTitle.textContent = PROVIDERS.cursor.label;
  elements.settingsChatgptProviderTitle.textContent = PROVIDERS.chatgpt.label;
  elements.settingsAppearanceTitle.textContent = t("appearance");
  elements.settingsChartTitle.textContent = t("settingsExperienceGroup");
  elements.settingsDataTitle.textContent = t("dataAndCache");
  elements.settingsUpdateTitle.textContent = t("updates");
  elements.scanProviderLabel.textContent = t("scanProvider");
  elements.latestScanLabel.textContent = t("latestScan");
  elements.cacheManagementLabel.textContent = t("scanCache");
  elements.rebuildCacheButton.textContent = dashboard.activeScan?.rebuild ? t("rebuildingCache") : t("rebuildCache");
  for (const label of elements.providerEnabledLabels) {
    label.textContent = t("providerEnabled");
  }
  for (const label of elements.providerToggleLabels) {
    label.textContent = t("providerEnabled");
  }
  elements.codexHomeLabel.textContent = t("dataFolder");
  elements.claudeHomeLabel.textContent = t("dataFolder");
  elements.copilotHomeLabel.textContent = t("dataFolder");
  elements.cursorHomeLabel.textContent = t("dataFolder");
  elements.chatgptHomeLabel.textContent = t("dataFolder");
  elements.chooseCodexHomeButton.textContent = t("chooseFolder");
  elements.chooseClaudeHomeButton.textContent = t("chooseFolder");
  elements.chooseCopilotHomeButton.textContent = t("chooseFolder");
  elements.chooseCursorHomeButton.textContent = t("chooseFolder");
  elements.chooseChatgptHomeButton.textContent = t("chooseFolder");
  elements.languageLabel.textContent = t("language");
  elements.languageAutoOption.textContent = t("followSystem");
  elements.languageZhOption.textContent = t("chinese");
  elements.languageEnOption.textContent = t("english");
  elements.autoRefreshLabel.textContent = t("autoRefresh");
  elements.autoRefreshEnabledLabel.textContent = t("autoRefreshEnabled");
  elements.autoRefreshSuffix.textContent = t("autoRefreshSuffix");
  elements.themeLabel.textContent = t("theme");
  elements.themeSystemOption.textContent = t("followSystem");
  elements.themeLightOption.textContent = t("light");
  elements.themeDarkOption.textContent = t("dark");
  elements.accentLabel.textContent = t("accentColor");
  elements.accentOptions.setAttribute("aria-label", t("accentColor"));
  elements.chartPeriodLabel.textContent = t("chartPeriod");
  elements.periodPresets.setAttribute("aria-label", t("chartPeriodPresets"));
  elements.period7Button.textContent = t("oneWeek");
  elements.period30Button.textContent = t("oneMonth");
  elements.period90Button.textContent = t("threeMonths");
  elements.daysSuffix.textContent = t("daysSuffix");
  elements.currentVersionLabel.textContent = t("currentVersion");
  elements.latestVersionLabel.textContent = t("latestVersion");
  elements.checkUpdateButton.textContent = updateCheckInProgress ? t("checkingUpdate") : t("checkForUpdates");
  elements.settingsInstallUpdateButton.textContent = updateInstalling ? t("installingUpdate") : t("installNow");
  elements.updateDialogEyebrow.textContent = t("updateDialogEyebrow");
  elements.updateDialogTitle.textContent = t("updateDialogTitle");
  elements.updateDialogSubtitle.textContent = t("updateDialogSubtitle");
  elements.closeUpdateDialogButton.setAttribute("aria-label", t("close"));
  elements.closeUpdateDialogButton.setAttribute("title", t("close"));
  elements.dialogCurrentVersionLabel.textContent = t("currentVersion");
  elements.dialogLatestVersionLabel.textContent = t("latestVersion");
  elements.dialogPublishedAtLabel.textContent = t("publishedAt");
  elements.updateNotesTitle.textContent = t("releaseNotes");
  elements.postponeUpdateButton.textContent = t("later");
  elements.installUpdateButton.textContent = updateInstalling ? t("installingUpdate") : t("installNow");
  renderProviderVisibility();
  renderScanDiagnostics();
  renderUpdateSurfaces();
  activateSettingsNav(dashboard.settingsSection);
  setView(dashboard.view);
}

function applyTheme(theme, redraw = true) {
  const resolvedTheme =
    theme === "system" && window.matchMedia("(prefers-color-scheme: dark)").matches ? "dark" : theme;

  document.body.dataset.theme = resolvedTheme === "dark" ? "dark" : "light";
  syncProviderLogoTheme();
  if (dashboard.stats && redraw) {
    const { recentValues } = usageInsights(dailyUsage(dashboard.stats));
    charts.renderInsightSparkline(recentValues);
  }
}

function applyAccent(accentColor) {
  const resolvedAccent = accentColor || "blue";
  document.body.dataset.accent = resolvedAccent;
  for (const button of elements.accentButtons) {
    button.classList.toggle("active", button.dataset.accent === resolvedAccent);
  }
}

function updateStatusText() {
  if (updateInstalling) {
    return t("installingUpdate");
  }
  if (updateCheckInProgress) {
    return t("checkingUpdate");
  }
  if (updateCheckError) {
    return updateCheckError;
  }
  if (!updateInfo.supported) {
    return t("updateUnsupported");
  }
  if (updateInfo.available) {
    return t("updateAvailableStatus", { version: updateInfo.version || "" });
  }
  return t("noUpdateAvailable");
}

function renderUpdateDialog() {
  const version = updateInfo.version || "-";
  const currentVersion = updateInfo.currentVersion || "-";
  elements.dialogCurrentVersion.textContent = currentVersion;
  elements.dialogLatestVersion.textContent = version;
  elements.dialogPublishedAt.textContent = updateInfo.publishedAt ? formatDate(updateInfo.publishedAt) : "-";
  elements.updateNotes.textContent = updateInfo.notes?.trim() || t("noReleaseNotes");
  elements.installUpdateButton.disabled = updateInstalling;
  elements.installUpdateButton.textContent = updateInstalling ? t("installingUpdate") : t("installNow");
}

function openUpdateDialog() {
  if (!updateInfo.supported || !updateInfo.available) {
    return;
  }
  renderUpdateDialog();
  elements.updateDialog.hidden = false;
  elements.installUpdateButton.focus();
}

function closeUpdateDialog() {
  elements.updateDialog.hidden = true;
}

function renderUpdateButton() {
  const version = updateInfo.version || "";
  const isSettings = dashboard.view === "settings";
  const shouldShow = Boolean(updateInfo.supported && updateInfo.available && !isSettings);

  elements.updateButton.hidden = !shouldShow;
  elements.updateButton.disabled = dashboard.loading || updateInstalling;
  elements.updateButton.textContent = updateInstalling ? t("installingUpdate") : t("updateAvailable", { version });
  elements.updateButton.setAttribute("aria-label", t("updateAvailable", { version }));
  elements.updateButton.setAttribute("title", t("updateAvailable", { version }));
}

function renderUpdateSurfaces() {
  renderUpdateButton();
  elements.currentVersionValue.textContent = updateInfo.currentVersion || "-";
  elements.latestVersionValue.textContent = updateInfo.version || "-";
  elements.settingsUpdateStatus.textContent = updateStatusText();
  elements.checkUpdateButton.disabled = dashboard.loading || updateCheckInProgress || updateInstalling;
  elements.checkUpdateButton.textContent = updateCheckInProgress ? t("checkingUpdate") : t("checkForUpdates");
  elements.settingsInstallUpdateButton.hidden = !Boolean(updateInfo.supported && updateInfo.available);
  elements.settingsInstallUpdateButton.disabled = dashboard.loading || updateInstalling;
  elements.settingsInstallUpdateButton.textContent = updateInstalling
    ? t("installingUpdate")
    : t("updateAvailable", { version: updateInfo.version || "" });
  if (!elements.updateDialog.hidden) {
    renderUpdateDialog();
  }
}

function setView(view) {
  dashboard.view = view;
  document.body.dataset.view = view;
  const isSettings = view === "settings";
  if (!isSettings) historyView.reset();
  const provider = PROVIDERS[dashboard.settings.activeProvider] || PROVIDERS.codex;
  elements.homeView.hidden = isSettings;
  elements.settingsView.hidden = !isSettings;
  elements.refreshButton.hidden = isSettings;
  elements.settingsButton.classList.toggle("active", isSettings);
  elements.viewEyebrow.textContent = isSettings ? t("preferences") : `${provider.label} ${t("usage")}`;
  elements.viewTitle.textContent = isSettings ? t("settings") : t("overview");
  if (isSettings) {
    setProviderMenuOpen(false);
  }
  updateHomeSectionNav();
  renderUpdateSurfaces();
  renderAutoRefreshCountdown();
  syncRateLimitCountdownTimer();
}

function settingsPanelGroupTitle(sectionId) {
  return [
    "settingsGeneralSection",
    "settingsAppearanceSection",
    "settingsChartSection",
    "settingsDataSection",
    "settingsUpdateSection"
  ].includes(sectionId)
    ? t("personal")
    : t("providers");
}

function updateHomeSectionNav() {
  const sectionButtons = {
    summary: elements.homeButton,
    trend: elements.trendButton,
    activity: elements.activityButton
  };
  for (const [section, button] of Object.entries(sectionButtons)) {
    button.classList.toggle("active", dashboard.view === "home" && dashboard.homeSection === section);
  }
}

function setHomeSection(section, options = {}) {
  dashboard.homeSection = section;
  setView("home");
  const target =
    section === "trend"
      ? document.getElementById("usageChartPanel")
      : section === "activity"
        ? document.getElementById("activitySection")
        : elements.homeView;
  if (options.scroll !== false) {
    if (section === "summary") {
      window.scrollTo({ top: 0, behavior: "smooth" });
    } else {
      target?.scrollIntoView({ behavior: "smooth", block: "center" });
    }
  }
}

function setProviderMenuOpen(open) {
  const shouldOpen = Boolean(open && dashboard.view === "home");
  elements.sidebarProviderSection.hidden = !shouldOpen;
  elements.providerMenuButton.setAttribute("aria-expanded", String(shouldOpen));
}

const PERSONAL_SETTINGS_SECTION_IDS = [
  "settingsGeneralSection",
  "settingsAppearanceSection",
  "settingsChartSection",
  "settingsDataSection",
  "settingsUpdateSection"
];

function isProviderSettingsSection(sectionId) {
  return !PERSONAL_SETTINGS_SECTION_IDS.includes(sectionId);
}

function providerForSettingsSection(sectionId) {
  const button = elements.settingsProviderNavButtons.find(
    (candidate) => candidate.dataset.settingsSection === sectionId
  );
  return button?.dataset.settingsProvider || null;
}

function settingsPanelTitle(sectionId) {
  if (sectionId === "settingsGeneralSection") return t("settingsGeneralTitle");
  if (sectionId === "settingsAppearanceSection") return t("appearance");
  if (sectionId === "settingsChartSection") return t("chart");
  if (sectionId === "settingsDataSection") return t("dataAndCache");
  if (sectionId === "settingsUpdateSection") return t("updates");
  const providerId = providerForSettingsSection(sectionId);
  return providerId ? PROVIDERS[providerId]?.label || t("providers") : t("providers");
}

function settingsPanelDescription(sectionId) {
  if (sectionId === "settingsGeneralSection") return t("settingsGeneralDescription");
  if (sectionId === "settingsAppearanceSection") return t("settingsAppearanceDescription");
  if (sectionId === "settingsChartSection") return t("settingsChartDescription");
  if (sectionId === "settingsDataSection") return t("settingsDataDescription");
  if (sectionId === "settingsUpdateSection") return t("settingsUpdateDescription");
  return t("settingsProvidersDescription");
}

function updateSettingsSectionHeadings() {
  elements.settingsGeneralTitle.textContent = t("settingsAppGroup");
  elements.settingsAppearanceTitle.textContent = t("appearance");
  elements.settingsChartTitle.textContent =
    dashboard.settingsSection === "settingsGeneralSection" ? t("settingsExperienceGroup") : t("chart");
  elements.settingsDataTitle.textContent = t("dataAndCache");
  elements.settingsUpdateTitle.textContent = t("updates");
}

function updateSettingsSectionVisibility() {
  const query = elements.settingsSearchInput.value.trim();
  const normalizedQuery = query.toLocaleLowerCase();
  const isSearching = Boolean(normalizedQuery);
  const isProviderSection = isProviderSettingsSection(dashboard.settingsSection);
  let visibleCount = 0;

  for (const section of elements.settingsSections) {
    let visible;
    if (isSearching) {
      visible = section.textContent.toLocaleLowerCase().includes(normalizedQuery);
    } else if (dashboard.settingsSection === "settingsGeneralSection") {
      visible = ["settingsGeneralSection", "settingsChartSection"].includes(section.id);
    } else {
      visible = section.id === dashboard.settingsSection;
    }
    if (section.id === "settingsDataSection" && !visible) historyView.reset();
    section.hidden = !visible;
    if (visible) visibleCount += 1;
  }

  elements.settingsProviderTabs.hidden = isSearching || !isProviderSection;
  elements.settingsNoResults.hidden = !isSearching || visibleCount > 0;
  if (isSearching) {
    elements.settingsPanelTitle.textContent = t("settingsSearchResults");
    elements.settingsSectionDescription.textContent = t("settingsSearchDescription", { query });
  } else {
    elements.settingsPanelTitle.textContent = settingsPanelTitle(dashboard.settingsSection);
    elements.settingsSectionDescription.textContent = settingsPanelDescription(dashboard.settingsSection);
  }
  updateSettingsSectionHeadings();
}

function clearSettingsSearch() {
  if (!elements.settingsSearchInput.value) return;
  elements.settingsSearchInput.value = "";
}

function activateSettingsNav(sectionId, options = {}) {
  dashboard.settingsSection = sectionId;
  const isProviderSection = isProviderSettingsSection(sectionId);
  for (const button of elements.settingsNavButtons) {
    const isActive = button.dataset.settingsSection === sectionId;
    button.classList.toggle("active", isActive);
    button.setAttribute("aria-current", isActive ? "page" : "false");
  }
  elements.settingsProvidersTab.classList.toggle("active", isProviderSection);
  elements.settingsProvidersTab.setAttribute("aria-current", isProviderSection ? "page" : "false");
  updateSettingsSectionVisibility();
  if (options.scroll) {
    elements.settingsContent.scrollTo({ top: 0, behavior: "smooth" });
  }
}

function renderProviderVisibility() {
  for (const button of elements.providerButtons) {
    const isEnabled = isProviderEnabled(button.dataset.provider);
    button.hidden = !isEnabled;
    button.setAttribute("aria-hidden", String(!isEnabled));
    const isActive = button.dataset.provider === dashboard.settings.activeProvider;
    button.classList.toggle("active", isActive);
    button.setAttribute("aria-checked", String(isActive));
  }

  for (const button of elements.settingsProviderNavButtons) {
    const isEnabled = isProviderEnabled(button.dataset.settingsProvider);
    button.classList.toggle("inactive-provider", !isEnabled);
  }
}

function syncLoading() {
  const isLoading = dashboard.loading;
  elements.refreshButton.disabled = isLoading;
  elements.updateButton.disabled = isLoading || updateInstalling;
  elements.checkUpdateButton.disabled = isLoading || updateCheckInProgress || updateInstalling;
  elements.settingsInstallUpdateButton.disabled = isLoading || updateInstalling;
  elements.installUpdateButton.disabled = updateInstalling;
  elements.chooseCodexHomeButton.disabled = isLoading || !isProviderEnabled("codex");
  elements.chooseClaudeHomeButton.disabled = isLoading || !isProviderEnabled("claude");
  elements.chooseCopilotHomeButton.disabled = isLoading || !isProviderEnabled("copilot");
  elements.chooseCursorHomeButton.disabled = isLoading || !isProviderEnabled("cursor");
  elements.chooseChatgptHomeButton.disabled = isLoading || !isProviderEnabled("chatgpt");
  elements.rebuildCacheButton.disabled = isLoading;
  elements.refreshButton.classList.toggle("loading", isLoading);
}

function renderError(message) {
  elements.errorPanel.hidden = !message;
  elements.errorPanel.textContent = message || "";
}

function clearSkeletons() {
  for (const node of document.querySelectorAll(".skeleton-line, .skeleton-block")) {
    node.classList.remove("skeleton-line", "skeleton-block");
    node.style.removeProperty("--skeleton-width");
  }
}

function markSkeleton(element, width = "72%") {
  element.textContent = "";
  element.classList.add("skeleton-line");
  element.style.setProperty("--skeleton-width", width);
}

function appendSkeletonRows(container, count, kind = "rank") {
  container.replaceChildren();
  for (let index = 0; index < count; index += 1) {
    const row = document.createElement("div");
    row.className = kind === "thread" ? "thread-row" : "rank-row";

    if (kind === "thread") {
      const main = document.createElement("div");
      const title = document.createElement("strong");
      const meta = document.createElement("span");
      markSkeleton(title, `${68 - index * 4}%`);
      markSkeleton(meta, `${52 - index * 3}%`);
      main.append(title, meta);
      const value = document.createElement("span");
      markSkeleton(value, "42px");
      row.append(main, value);
    } else {
      const label = document.createElement("span");
      label.className = "rank-label";
      const value = document.createElement("span");
      value.className = "rank-value";
      markSkeleton(label, `${64 - index * 5}%`);
      markSkeleton(value, "38px");
      row.append(label, value);
    }

    container.append(row);
  }
}

function renderChartSkeleton(daysCount) {
  const count = Math.min(12, Math.max(7, daysCount));
  renderUsageBarChart({
    items: Array.from({ length: count }, (_, index) => ({
      label: "",
      value: 18 + ((index * 17) % 54),
      displayValue: "",
      secondaryValue: "",
      showLabel: false
    })),
    maxValue: 100,
    formatAxis: () => "",
    referenceValue: null,
    referenceLabel: ""
  });
  for (const bar of elements.dailyChart.querySelectorAll(".chart-bar")) {
    bar.disabled = true;
    bar.classList.add("loading-bar");
  }
}

function renderStatsSkeleton(providerId = dashboard.settings.activeProvider) {
  clearSkeletons();
  renderError(null);
  hideChartTooltip();
  elements.statusHeading.textContent = t("usageLoading");
  elements.quotaSourceBadge.textContent = "-";
  elements.activityMeta.textContent = "-";
  elements.chartSourceLabel.textContent = "-";

  const provider = PROVIDERS[providerId] || PROVIDERS.codex;
  renderChartHelp();
  renderCodexAccountUsage(null, providerId);
  const chartDays = dashboard.settings.chartDays || 30;
  elements.overviewProvider.textContent = provider.label;
  setProviderImage(elements.overviewProviderLogo, providerId);
  setProviderImage(elements.headerProviderLogo, providerId);
  elements.headerProviderLabel.textContent = provider.label;
  elements.overviewAccountName.textContent = provider.label;
  elements.overviewAccountPlan.textContent = provider.label;
  applyProviderEstimateText(providerId);
  renderCostMetricLabels(chartDays);
  elements.periodTokensLabel.textContent = t("periodTokens", { days: chartDays });
  elements.periodUsageMeta.dataset.periodLabel = t("periodAccumulated", { days: chartDays });
  elements.activityTitle.textContent = t("activityTrend", { days: chartDays });
  elements.overviewPeriodLabel.textContent = t("daysPeriod", { days: chartDays });
  updateTodayTokensMeter(0);
  elements.accountInitials.textContent = provider.initials;
  elements.accountName.textContent = provider.label;
  markSkeleton(elements.accountPlan, "64px");
  markSkeleton(elements.todayCost, "86px");
  markSkeleton(elements.periodCost, "86px");
  markSkeleton(elements.periodUsageMeta, "110px");
  markSkeleton(elements.periodTokens, "78px");
  markSkeleton(elements.periodTokensContext, "172px");
  markSkeleton(elements.todayTokens, "72px");
  markSkeleton(elements.threadsTotal, "48px");
  markSkeleton(elements.threadsActive, "48px");
  markSkeleton(elements.tokensTotal, "64px");
  markSkeleton(elements.updatedThisWeek, "48px");
  markSkeleton(elements.sidebarRemainingUsage, "46px");
  markSkeleton(elements.sidebarPeriodMeta, "116px");
  markSkeleton(elements.lastUpdated, "118px");
  markSkeleton(elements.rateLimitUpdated, "94px");

  elements.chartLegend.replaceChildren();
  elements.chartInterpretation.textContent = "-";
  renderChartSkeleton(10);
  renderRateLimits(null);
  renderUsageInsights(null, chartDays);
  appendSkeletonRows(elements.modelList, 3);
  appendSkeletonRows(elements.sourceList, 3);
  appendSkeletonRows(elements.workspaceList, 4);
  appendSkeletonRows(elements.recentThreads, 4, "thread");
}

function renderSettings() {
  elements.codexHomeValue.textContent = dashboard.settings.codexHome || PROVIDERS.codex.defaultHome;
  elements.claudeHomeValue.textContent = dashboard.settings.claudeHome || PROVIDERS.claude.defaultHome;
  elements.copilotHomeValue.textContent = dashboard.settings.copilotHome || PROVIDERS.copilot.defaultHome;
  elements.cursorHomeValue.textContent = dashboard.settings.cursorHome || PROVIDERS.cursor.defaultHome;
  elements.chatgptHomeValue.textContent = dashboard.settings.chatgptHome || PROVIDERS.chatgpt.defaultHome;
  for (const input of elements.enabledProviderInputs) {
    input.checked = isProviderEnabled(input.dataset.enabledProvider);
  }
  renderProviderVisibility();
  elements.languageSelect.value = dashboard.settings.language;
  elements.autoRefreshEnabledInput.checked = dashboard.settings.autoRefreshEnabled;
  elements.autoRefreshInput.disabled = !dashboard.settings.autoRefreshEnabled;
  elements.autoRefreshInput.min = "1";
  elements.autoRefreshInput.max = String(MAX_AUTO_REFRESH_MINUTES);
  elements.autoRefreshInput.value = dashboard.settings.autoRefreshMinutes;
  elements.themeSelect.value = dashboard.settings.theme;
  const previousAccent = document.body.dataset.accent;
  const previousTheme = document.body.dataset.theme;
  applyAccent(dashboard.settings.accentColor);
  elements.chartDaysInput.min = String(MIN_CHART_DAYS);
  elements.chartDaysInput.max = String(MAX_CHART_DAYS);
  elements.chartDaysInput.value = dashboard.settings.chartDays;
  elements.overviewPeriodLabel.textContent = t("daysPeriod", { days: dashboard.settings.chartDays });
  if (!dashboard.stats) elements.sidebarPeriodMeta.textContent = t("daysPeriod", { days: dashboard.settings.chartDays });
  for (const button of elements.periodButtons) {
    button.classList.toggle("active", Number(button.dataset.days) === Number(dashboard.settings.chartDays));
  }
  renderSettingsStatus();
  renderScanDiagnostics();
  applyTheme(dashboard.settings.theme, false);
  if (renderedLanguage !== currentLanguage()) {
    applyLanguage();
  } else {
    setView(dashboard.view);
    activateSettingsNav(dashboard.settingsSection);
    if (dashboard.stats && (previousTheme !== document.body.dataset.theme || previousAccent !== document.body.dataset.accent)) {
      charts.renderInsightSparkline(usageInsights(dailyUsage(dashboard.stats)).recentValues);
    }
  }
  syncLoading();
}

function renderRankList(container, items, options = {}) {
  container.replaceChildren();

  if (!items.length) {
    const empty = document.createElement("p");
    empty.className = "empty";
    empty.textContent = t("emptyData");
    container.append(empty);
    return;
  }

  const max = Math.max(...items.map((item) => item.value), 1);

  for (const item of items) {
    const row = document.createElement("div");
    row.className = "rank-row";

    const label = document.createElement("span");
    label.className = "rank-label";
    label.textContent = options.formatName ? options.formatName(item.name) : item.name;

    const value = document.createElement("span");
    value.className = "rank-value";
    value.textContent = options.compact ? formatCompact(item.value) : formatNumber(item.value);

    const bar = document.createElement("span");
    bar.className = "rank-bar";
    bar.style.setProperty("--value", `${Math.max(4, (item.value / max) * 100)}%`);

    row.append(label, value, bar);
    container.append(row);
  }
}

function renderRateLimits(rateLimits) {
  elements.rateLimitList.replaceChildren();
  const windows = availableRateLimitWindows(rateLimits).sort((a, b) => a.windowMinutes - b.windowMinutes);

  elements.rateLimitUpdated.textContent = rateLimits?.updatedAt
    ? t("updatedAt", { date: formatDate(rateLimits.updatedAt) })
    : t("waitingLimitData");

  for (const limit of windows) {
    const minutes = Number(limit.windowMinutes);
    const remainingPercent = clampPercent(limit.remainingPercent);
    const row = document.createElement("div");
    row.className = "limit-row";

    const icon = document.createElement("span");
    icon.className = `ui-icon limit-icon ${minutes === 300 ? "icon-clock" : "icon-calendar"}`;
    icon.setAttribute("aria-hidden", "true");

    const label = document.createElement("strong");
    label.textContent = formatLimitLabel({ windowMinutes: minutes });

    const value = document.createElement("span");
    value.className = "limit-value";
    const valueNumber = document.createElement("b");
    valueNumber.textContent = formatPercent(remainingPercent);
    value.append(valueNumber, document.createTextNode(currentLanguage() === "zh" ? " 剩余" : " remaining"));

    const meter = document.createElement("div");
    meter.className = "limit-meter";
    // A rolling estimate announces the next observation to expire, not a full reset.
    meter.dataset.status = rateLimits.planType === "local_estimate"
      ? "unknown" : rateLimitMeterStatus(projectedRateLimitRemaining(limit, Date.now()));
    meter.setAttribute("role", "progressbar");
    meter.setAttribute("aria-valuemin", "0");
    meter.setAttribute("aria-valuemax", "100");
    meter.setAttribute("aria-valuenow", String(Math.round(remainingPercent)));
    meter.setAttribute("aria-label", `${label.textContent} ${value.textContent}`);
    appendSegmentedMeter(meter, remainingPercent, rateLimitSegmentCount(minutes));

    const meta = document.createElement("div");
    meta.className = "limit-meta";
    const countdown = document.createElement("strong");
    countdown.dataset.resetCountdown = limit.resetsAt || "";
    countdown.textContent = formatUpdateCountdown(limit.resetsAt);
    meta.append(countdown);
    row.append(icon, label, value, meter, meta);
    elements.rateLimitList.append(row);
  }

  updateRateLimitCountdowns();
  syncRateLimitCountdownTimer();
}

function appendSegmentedMeter(meter, percent, segmentCount = 10) {
  const remaining = clampPercent(percent);
  const segmentSize = 100 / segmentCount;
  meter.style.setProperty("--limit-segment-count", String(segmentCount));
  for (let index = 0; index < segmentCount; index += 1) {
    const segment = document.createElement("span");
    segment.className = "limit-segment";
    const fill = document.createElement("i");
    fill.style.width = `${Math.max(0, Math.min(1, (remaining - index * segmentSize) / segmentSize)) * 100}%`;
    segment.append(fill);
    meter.append(segment);
  }
}

function renderActivity(activity) {
  elements.rateLimitList.replaceChildren();
  const windows = availableActivityWindows(activity);

  if (!windows.length) {
    const empty = document.createElement("p");
    empty.className = "empty";
    empty.textContent = t("emptyData");
    elements.rateLimitList.append(empty);
    elements.rateLimitUpdated.textContent = "-";
    syncRateLimitCountdownTimer();
    return;
  }

  elements.rateLimitUpdated.textContent = activity.updatedAt
    ? t("updatedAt", { date: formatDate(activity.updatedAt) })
    : "-";

  for (const window of windows) {
    const row = document.createElement("div");
    row.className = "limit-row activity-row";

    const icon = document.createElement("span");
    icon.className = `ui-icon limit-icon ${Number(window.windowMinutes) < 10080 ? "icon-clock" : "icon-calendar"}`;
    icon.setAttribute("aria-hidden", "true");

    const label = document.createElement("strong");
    label.textContent = formatLimitLabel(window);

    const count = document.createElement("span");
    count.className = "limit-value";
    const countNumber = document.createElement("b");
    countNumber.textContent = formatNumber(window.count);
    count.append(countNumber, document.createTextNode(currentLanguage() === "zh" ? " 次活动" : " activities"));

    const meter = document.createElement("div");
    meter.className = "limit-meter";
    appendSegmentedMeter(meter, 0);

    const meta = document.createElement("div");
    meta.className = "limit-meta";
    const rolling = document.createElement("strong");
    rolling.textContent = t("rollingWindow");
    const source = document.createElement("span");
    source.textContent = t("localRecordsOnly");
    meta.append(rolling, source);

    row.append(icon, label, count, meter, meta);
    elements.rateLimitList.append(row);
  }

  syncRateLimitCountdownTimer();
}

function syncChartMode(stats) {
  const modes = availableChartModes(stats);
  if (!modes.includes(dashboard.chartMode)) dashboard.chartMode = "tokens";
  for (const button of elements.chartModeButtons) {
    const unavailable = !modes.includes(button.dataset.chartMode);
    button.hidden = unavailable;
    button.disabled = unavailable;
    const isSelected = button.dataset.chartMode === dashboard.chartMode;
    button.setAttribute("aria-selected", String(isSelected));
    button.tabIndex = isSelected ? 0 : -1;
  }
}

function renderUsageChart(stats, daily) {
  syncChartMode(stats);
  const config = dashboard.chartMode === "tokens"
    ? buildTokenBars(stats, daily)
    : buildRateLimitBars(stats, chartModeWindowMinutes(dashboard.chartMode), Date.now());

  elements.activityTitle.textContent = dashboard.chartMode === "tokens" ? t("activityTrend", { days: stats.settings?.chartDays || dashboard.settings.chartDays }) : t("quotaConsumption");
  elements.chartSourceLabel.textContent = config.sourceLabel;
  renderChartHelp();
  elements.chartInterpretation.textContent = config.interpretation;
  renderChartLegend(config.legend);
  renderUsageBarChart(config);
}

function renderChartHelp() {
  const descriptionKey = dashboard.chartMode === "tokens"
    ? dashboard.settings.activeProvider === "codex" ? "accountChartHelp" : "chartHelpTokens"
    : dashboard.chartMode === "five-hour"
      ? "chartHelpFiveHour"
      : "chartHelpWeekly";
  elements.chartHelpButton.setAttribute("aria-label", t("chartHelp"));
  elements.chartHelpButton.setAttribute("title", t("chartHelp"));
  elements.chartHelpTitle.textContent = t("chartHelpTitle");
  elements.chartHelpText.textContent = `${t(descriptionKey)} ${t("chartHelpColor")}`;
}

function setChartHelpOpen(open) {
  const shouldOpen = Boolean(open);
  elements.chartHelpPopover.hidden = !shouldOpen;
  elements.chartHelpButton.setAttribute("aria-expanded", String(shouldOpen));
}

function renderRecentThreads(threads) {
  elements.recentThreads.replaceChildren();

  if (!threads.length) {
    const empty = document.createElement("p");
    empty.className = "empty";
    empty.textContent = t("emptyRecentThreads");
    elements.recentThreads.append(empty);
    return;
  }

  for (const thread of threads) {
    const row = document.createElement("div");
    row.className = "thread-row";

    const time = document.createElement("span");
    time.className = "thread-time";
    time.textContent = formatTime(thread.updatedAt);

    const title = document.createElement("strong");
    title.className = "thread-title";
    title.textContent = thread.title || t("untitled");

    const workspace = document.createElement("span");
    workspace.className = "thread-workspace";
    const normalizedCwd = String(thread.cwd || "").replace(/[\\/]+$/, "");
    workspace.textContent = normalizedCwd.split(/[\\/]/).pop() || displaySourceName(thread.source);

    const model = document.createElement("span");
    model.className = "thread-model";
    model.textContent = thread.model || t("unknown");

    const tokens = document.createElement("span");
    tokens.className = "thread-token";
    tokens.textContent = formatCompact(thread.tokensUsed);

    row.append(time, title, workspace, model, tokens);
    elements.recentThreads.append(row);
  }
}

function formatInsightDay(value) {
  if (!value) return "-";
  const date = new Date(`${value}T12:00:00`);
  if (Number.isNaN(date.getTime())) return value;
  return new Intl.DateTimeFormat(localeForLanguage(), {
    month: currentLanguage() === "zh" ? "long" : "short",
    day: "numeric"
  }).format(date);
}

function localWorkspaceShares(stats) {
  return workspaceTokenShares(stats, t("workspaceShareOther"));
}

function renderWorkspaceTokenShare(stats, shares = localWorkspaceShares(stats)) {
  charts.renderWorkspaceTokenShare(shares, Boolean(stats?.accountUsage));
}

function renderUsageDayMetrics(metrics) {
  elements.insightActiveDaysLabel.textContent = t("insightActiveDaysLabel");
  elements.insightActiveDaysValue.textContent = metrics.days
    ? t("insightActiveDaysValue", { active: metrics.activeDays, days: metrics.days }) : "-";
  elements.insightActiveDaysNote.textContent = t("insightActiveDaysNote");
  elements.insightMedianLabel.textContent = t("insightMedianLabel");
  elements.insightMedianValue.textContent = metrics.median === null ? "-" : formatCompact(metrics.median);
  elements.insightMedianNote.textContent = t(metrics.median === null ? "insightMedianUnavailable" : "insightMedianNote");
  for (const name of ["ActiveDays", "Median"]) {
    for (const part of ["Label", "Value", "Note"]) {
      elements[`insight${name}${part}`].setAttribute("title", t(`insight${name}Hint`));
    }
  }
}

function renderUsageInsights(stats, fallbackDays = dashboard.settings.chartDays || 30, daily = dailyUsage(stats)) {
  const shares = localWorkspaceShares(stats);
  renderWorkspaceTokenShare(stats, shares);
  const { metrics, recentValues, trendPercent, zeroBaseline, peakDay, peakRatio } = usageInsights(daily);
  renderUsageDayMetrics(metrics);
  const chartDays = stats?.settings?.chartDays || fallbackDays;

  elements.usageInsightsTitle.textContent = t("usageInsights");
  const account = stats?.accountUsage || (!stats && dashboard.settings.activeProvider === "codex");
  elements.usageInsightsMeta.textContent = t(account?.localHistoryHidden ? "accountTokenActivity" : account ? "accountInsightsMeta" : "usageInsightsMeta");
  if (account?.localHistoryHidden) {
    elements.workspaceSharePie.textContent = t("recordsHidden");
    elements.workspaceShareScope.textContent = "-";
  }
  elements.insightTrendLabel.textContent = t("insightTrendLabel");
  elements.insightTrendValue.textContent = trendPercent === null
    ? "-"
    : `${trendPercent >= 0 ? "+" : ""}${Math.round(trendPercent)}%`;
  elements.insightTrendValue.classList.toggle("negative", Number(trendPercent) < 0);
  elements.insightTrendNote.classList.remove("attention", "positive");
  if (trendPercent === null) {
    elements.insightTrendNote.textContent = t(zeroBaseline ? "insightZeroBaseline" : "insightTrendUnavailable");
  } else if (trendPercent >= 8) {
    elements.insightTrendNote.textContent = t("insightTrendUp");
    elements.insightTrendNote.classList.add("attention");
  } else if (trendPercent <= -8) {
    elements.insightTrendNote.textContent = t("insightTrendDown");
    elements.insightTrendNote.classList.add("positive");
  } else {
    elements.insightTrendNote.textContent = t("insightTrendSteady");
  }
  charts.renderInsightSparkline(recentValues);

  elements.insightPeakLabel.textContent = t("insightPeakLabel", { days: chartDays });
  elements.insightPeakValue.textContent = peakDay && Number(peakDay.tokens) > 0
    ? `${formatInsightDay(peakDay.date)} · ${formatCompact(peakDay.tokens)}`
    : "-";
  elements.insightPeakNote.textContent = peakRatio > 0
    ? t("insightPeakNote", { ratio: peakRatio.toFixed(1).replace(/\.0$/, "") })
    : !stats ? "-"
    : t(!account ? "insightNoData" : stats.accountUsage.dataThrough ? "accountNoUsage" : missingUsageLabel(account));

  const topWorkspace = shares.find(item => !item.other);
  const workspaceShare = topWorkspace?.percent || 0;
  elements.insightWorkspaceLabel.textContent = t("insightWorkspaceLabel");
  elements.insightWorkspaceValue.textContent = topWorkspace
    ? `${topWorkspace.name} · ${Math.round(workspaceShare)}%`
    : "-";
  elements.insightWorkspaceNote.textContent = topWorkspace
    ? t(workspaceShare >= 50 ? "insightWorkspaceConcentrated" : "insightWorkspaceBalanced")
    : t(account?.localHistoryHidden ? "recordsHidden" : "insightNoData");
  elements.insightWorkspaceValue.setAttribute("title", t("insightWorkspaceHint"));
  elements.insightWorkspaceNote.setAttribute("title", t("insightWorkspaceHint"));
}

function timeGreeting(date = new Date()) {
  const hour = date.getHours();
  if (currentLanguage() === "zh") {
    if (hour >= 5 && hour < 9) return "早上好";
    if (hour >= 9 && hour < 12) return "上午好";
    if (hour >= 12 && hour < 14) return "中午好";
    if (hour >= 14 && hour < 18) return "下午好";
    if (hour >= 18 && hour < 23) return "晚上好";
    return "夜深了";
  }
  if (hour >= 5 && hour < 12) return "Good morning";
  if (hour >= 12 && hour < 18) return "Good afternoon";
  if (hour >= 18 && hour < 23) return "Good evening";
  return "It's getting late";
}

function friendlyStatus(message) {
  return `${timeGreeting()}${currentLanguage() === "zh" ? "，" : ". "}${message}`;
}

function renderBriefMeta(stats, mode) {
  const provider = PROVIDERS[dashboard.settings.activeProvider] || PROVIDERS.codex;
  const windows = availableRateLimitWindows(stats?.rateLimits);
  const localSnapshot = mode === "quota" && stats?.rateLimits?.planType !== "local_estimate";
  const allSafe = windows.length > 0 && windows.every((window) => Number(window.remainingPercent) >= 30);

  setProviderImage(elements.headerProviderLogo, dashboard.settings.activeProvider);
  elements.headerProviderLabel.textContent = provider.label;
  elements.quotaSourceBadge.textContent = localSnapshot ? t("quotaSnapshot") : t("localEstimate");
  elements.activityMeta.textContent = `${formatNumber(stats?.latestThreads?.length || 0)} ${currentLanguage() === "zh" ? "条本地记录" : "local records"}`;

  if (stats?.accountUsage?.localHistoryHidden) {
    elements.statusHeading.textContent = t("localHidden");
    elements.quotaSourceBadge.textContent = t("recordsHidden");
    elements.rateLimitUpdated.textContent = "-";
    elements.activityMeta.textContent = t("recordsHidden");
    elements.sidebarPeriodMeta.textContent = t("recordsHidden");
    return;
  }
  if (mode === "tokens") {
    elements.statusHeading.textContent = friendlyStatus(t("localStatus"));
    elements.rateLimitUpdated.textContent = stats.generatedAt ? t("updatedAt", { date: formatDate(stats.generatedAt) }) : "-";
  } else if (mode === "activity") {
    elements.statusHeading.textContent = friendlyStatus(t(primaryActivityWindow(stats) ? "activityStatus" : "activityUnavailable"));
    elements.quotaSourceBadge.textContent = t("localActivityEstimate");
  } else if (!windows.length) {
    elements.statusHeading.textContent = friendlyStatus(t("emptyRateLimits"));
  } else if (allSafe) {
    elements.statusHeading.textContent = friendlyStatus(
      currentLanguage() === "zh"
        ? windows.length > 1
          ? "当前两个额度窗口均安全"
          : "当前额度窗口状态安全"
        : windows.length > 1
          ? "Both quota windows are in good shape"
          : "The current quota window is in good shape"
    );
  } else {
    elements.statusHeading.textContent = friendlyStatus(
      currentLanguage() === "zh" ? "有额度窗口需要关注" : "A quota window needs attention"
    );
  }
}

function renderStats(stats) {
  clearSkeletons();
  const chartDays = stats.settings?.chartDays || dashboard.settings.chartDays;
  const mainLimit = primaryRateLimit(stats);
  const mainActivity = primaryActivityWindow(stats);
  const mode = providerMode(dashboard.settings.activeProvider);
  const provider = PROVIDERS[dashboard.settings.activeProvider] || PROVIDERS.codex;
  renderError(stats.error && Object.hasOwn(I18N.en, stats.error) ? t(stats.error) : stats.error);
  renderCodexAccountUsage(stats);

  elements.overviewProvider.textContent = provider.label;
  setProviderImage(elements.overviewProviderLogo, dashboard.settings.activeProvider);
  setProviderImage(elements.headerProviderLogo, dashboard.settings.activeProvider);
  elements.headerProviderLabel.textContent = provider.label;
  elements.overviewAccountName.textContent = stats.account?.displayName || provider.label;
  const plan = stats.account?.planLabel || provider.label;
  const planLabel = stats.accountUsage && stats.account?.planType ? t("localPlan", { plan }) : plan;
  elements.overviewAccountPlan.textContent = planLabel;
  applyProviderEstimateText(dashboard.settings.activeProvider);
  elements.periodTokensLabel.textContent = t("periodTokens", { days: chartDays });
  elements.periodUsageMeta.dataset.periodLabel = t("periodAccumulated", { days: chartDays });
  elements.activityTitle.textContent = t("activityTrend", { days: chartDays });
  elements.overviewPeriodLabel.textContent = t("daysPeriod", { days: chartDays });
  renderCostMetricLabels(chartDays);
  renderCostMetricValues(stats);
  elements.periodTokensContext.textContent = t("periodTokenContext", {
    total: formatCompact(stats.totals.totalTokens),
    latest: formatCompact(stats.featured.latestTokenUsage)
  });
  elements.periodUsageMeta.textContent = stats.accountUsage ? t("accountTokenActivity") : t("localRecordsOnly");
  if (mode === "tokens") {
    elements.sidebarUsageLabel.textContent = t("todayTokens");
    elements.sidebarRemainingUsage.textContent = formatCompact(stats.featured.todayTokens);
    elements.sidebarPeriodMeta.textContent = t("localEstimate");
  } else if (mode === "activity") {
    elements.sidebarUsageLabel.textContent = t("recentActivity");
    elements.sidebarRemainingUsage.textContent = mainActivity ? t("activityCount", { count: formatNumber(mainActivity.count) }) : "-";
    elements.sidebarPeriodMeta.textContent = mainActivity ? formatLimitLabel(mainActivity) : t("activityUnavailable");
  } else {
    elements.sidebarUsageLabel.textContent = t("remainingUsage");
    elements.sidebarRemainingUsage.textContent = mainLimit ? formatPercent(mainLimit.remainingPercent) : "-";
    elements.sidebarPeriodMeta.textContent = mainLimit ? formatLimitMeta(mainLimit, mode === "rolling") : t("emptyRateLimits");
  }
  elements.periodTokens.textContent = formatCompact(stats.featured.periodTokens);
  elements.todayTokens.textContent = formatCompact(stats.featured.todayTokens);
  updateTodayTokensMeter(statsRatioPercent(stats.featured.todayTokens, stats.featured.periodTokens));

  elements.threadsTotal.textContent = formatCompact(stats.totals.threads);
  elements.threadsActive.textContent = formatCompact(stats.totals.activeThreads);
  elements.tokensTotal.textContent = formatCompact(stats.totals.totalTokens);
  elements.updatedThisWeek.textContent = formatCompact(stats.totals.updatedThisWeek);
  elements.lastUpdated.textContent = t("updatedAt", { date: formatDate(stats.generatedAt) });
  elements.accountInitials.textContent = stats.account?.initials || provider.initials;
  elements.accountName.textContent = stats.account?.displayName || provider.label;
  elements.accountPlan.textContent = planLabel;

  if (mode === "activity") {
    renderActivity(stats.activity);
  } else {
    renderRateLimits(stats.rateLimits);
  }
  const daily = dailyUsage(stats);
  renderUsageChart(stats, daily);
  renderBriefMeta(stats, mode);
  renderUsageInsights(stats, chartDays, daily);
  renderRankList(elements.modelList, stats.models, { compact: true });
  renderRankList(elements.sourceList, stats.sources, { formatName: displaySourceName });
  renderRankList(elements.workspaceList, stats.workspaces, { compact: true });
  renderRecentThreads(stats.latestThreads);
}

function clearScanPlaceholders() {
  clearSkeletons();
  syncChartMode(null);
  renderChartHelp();
  for (const node of [elements.dailyChart, elements.modelList, elements.sourceList, elements.workspaceList, elements.recentThreads]) {
    node.replaceChildren();
  }
  elements.rateLimitUpdated.textContent = "-";
}

function renderScanFailure(providerId, error) {
  const provider = PROVIDERS[providerId] || PROVIDERS.codex;
  const code = error?.message || error;
  const historyError = code === "historyChanged" || code === "historyReadFailed";
  const message = historyError ? t(code) : t("readStatsError", { provider: provider.label });
  clearScanPlaceholders();
  elements.statusHeading.textContent = message;
  renderCodexAccountUsage(null, providerId);
  const detail = historyError ? message : error?.message;
  renderError(detail || message);
  return detail;
}

async function refreshStats({ force = false, showLoading = true, rebuild = false } = {}) {
  if (mainHidden) return;
  const request = dashboard.beginScan({ force, rebuild, showLoading });
  const providerId = request.provider;
  stopAutoRefreshTimer();
  syncLoading();
  renderScanDiagnostics();
  try {
    renderStatsSkeleton(providerId);

    const stats = rebuild
      ? await aiUsage.rebuildStatsCache(providerId)
      : await aiUsage.getStats(providerId);
    if (!dashboard.acceptStats(request, stats)) return;
    renderStats(stats);
    const diagnosticsLoaded = await refreshScanDiagnostics(request);
    if (rebuild && isCurrentScan(request)) {
      const diagnostics = diagnosticsLoaded ? scanDiagnosticsForProvider(providerId) : null;
      dashboard.rebuildResult = { provider: providerId, error: "", problem: scanDiagnosticsProblem(diagnostics) };
    }
  } catch (error) {
    if (!dashboard.failScan(request)) return;
    const detail = renderScanFailure(providerId, error);
    if (rebuild) {
      dashboard.rebuildResult = { provider: providerId, error: detail || t("cacheRebuildError") };
    }
  } finally {
    if (dashboard.finishScan(request)) {
      syncLoading();
      renderScanDiagnostics();
      resetAutoRefreshTimer();
    }
  }
}

function rebuildCurrentProviderCache() {
  if (!dashboard.activeScan?.rebuild) return refreshStats({ rebuild: true });
}

async function checkForUpdates(options = {}) {
  if (updateCheckInProgress) {
    return;
  }

  const { manual = false } = options;
  updateCheckInProgress = true;
  updateCheckError = "";
  renderUpdateSurfaces();

  try {
    updateInfo = await aiUsage.checkUpdate();
    if (manual && updateInfo.supported && updateInfo.available) {
      openUpdateDialog();
    }
  } catch (error) {
    if (manual) {
      updateInfo = { ...updateInfo, available: false, version: null };
      updateCheckError = error.message || t("updateCheckFailed");
    } else {
      updateInfo = { supported: false, available: false, currentVersion: null, version: null };
    }
  } finally {
    updateCheckInProgress = false;
    renderUpdateSurfaces();
  }
}

async function installAvailableUpdate() {
  if (!updateInfo.supported || !updateInfo.available || updateInstalling) {
    return;
  }

  updateInstalling = true;
  renderUpdateSurfaces();
  syncLoading();

  try {
    await aiUsage.installUpdate();
  } catch (error) {
    renderError(error.message || t("installUpdateError"));
    updateInstalling = false;
    renderUpdateSurfaces();
    syncLoading();
  }
}

function saveSettings(nextSettings, shouldRefresh = true) {
  if (Object.hasOwn(nextSettings, "activeProvider")) dashboard.providerSelectionId++;
  const write = dashboard.enqueueSettings(() => persistSettings(nextSettings, shouldRefresh));
  return write.then(result => result?.refresh);
}

async function persistSettings(nextSettings, shouldRefresh) {
  const base = dashboard.settings;
  const patch = dashboard.settingsPatch(nextSettings);
  let confirmed;
  const saveError = t("settingsSaveError");
  try {
    confirmed = await aiUsage.updateSettings({ ...base, ...patch }, base);
  } catch {
    // Tauri may reject with a string. Restore the confirmed controls and
    // report a localized failure without exposing backend paths.
    renderSettings();
    elements.settingsStatus.textContent = saveError;
    renderError(saveError);
    return;
  }
  if (elements.errorPanel.textContent === saveError) renderError(null);
  if (confirmed.codexHome !== base.codexHome || !confirmed.enabledProviders.includes("codex")) historyView.reset();
  const { contextChanged, languageChanged, intervalChanged } = dashboard.confirmSettings(confirmed);
  settingsSavedAt = new Date();
  renderSettings();
  if (languageChanged && dashboard.stats) renderStats(dashboard.stats);

  const refresh = shouldRefresh || contextChanged
    ? refreshStats({ showLoading: shouldRefresh })
    : null;
  if (!dashboard.activeScan && intervalChanged) resetAutoRefreshTimer();
  if (languageChanged) syncTrayLanguage();
  return { refresh };
}

async function chooseHome(providerId) {
  if (dashboard.choosingHome) return;
  const selectionId = dashboard.providerSelectionId;
  const previousProvider = dashboard.settings.activeProvider;
  dashboard.choosingHome = true;
  syncLoading();
  let folder;
  try {
    folder = await aiUsage.chooseHome(providerId);
  } catch (error) {
    const provider = PROVIDERS[providerId] || PROVIDERS.codex;
    renderError(error?.message || t("switchHomeError", { provider: provider.label }));
  } finally {
    dashboard.choosingHome = false;
    syncLoading();
  }
  if (!folder) return;
  const patch = { [providerId + "Home"]: folder };
  const activate = selectionId === dashboard.providerSelectionId &&
    dashboard.settings.activeProvider === previousProvider && isProviderEnabled(providerId);
  if (activate) patch.activeProvider = providerId;
  await saveSettings(patch, activate);
}

function shouldStartWindowDrag(event) {
  if (event.button !== 0) return false;
  const target = event.target instanceof Element ? event.target : event.target?.parentElement;
  if (!target?.closest("[data-tauri-drag-region]")) return false;
  return !target.closest("button, input, select, textarea, a, [role='button']");
}

function startWindowDrag(event) {
  if (!shouldStartWindowDrag(event)) return;
  event.preventDefault();
  aiUsage.startWindowDrag().catch(() => {});
}

function openProjectLink(event, url) {
  event.preventDefault();
  aiUsage.openExternal(url).catch(() => {
    window.open(url, "_blank", "noopener,noreferrer");
  });
}

async function focusProviderByDirection(currentProvider, direction) {
  const visibleButtons = elements.providerButtons.filter((button) => !button.hidden && isProviderEnabled(button.dataset.provider));
  if (!visibleButtons.length) return;

  const currentIndex = Math.max(
    0,
    visibleButtons.findIndex((button) => button.dataset.provider === currentProvider)
  );
  const nextIndex = (currentIndex + direction + visibleButtons.length) % visibleButtons.length;
  const nextButton = visibleButtons[nextIndex];
  nextButton.focus();
  if (nextButton.dataset.provider !== dashboard.settings.activeProvider) {
    await saveSettings({ activeProvider: nextButton.dataset.provider });
  }
}

document.addEventListener("pointerdown", startWindowDrag, true);
elements.updateButton.addEventListener("click", openUpdateDialog);
elements.checkUpdateButton.addEventListener("click", () => checkForUpdates({ manual: true }));
elements.settingsInstallUpdateButton.addEventListener("click", openUpdateDialog);
elements.closeUpdateDialogButton.addEventListener("click", closeUpdateDialog);
elements.postponeUpdateButton.addEventListener("click", closeUpdateDialog);
elements.installUpdateButton.addEventListener("click", installAvailableUpdate);
elements.updateDialog.addEventListener("click", (event) => {
  if (event.target === elements.updateDialog) {
    closeUpdateDialog();
  }
});
elements.refreshButton.addEventListener("click", () => refreshStats({ force: true }));
elements.providerMenuButton.addEventListener("click", () => {
  setProviderMenuOpen(elements.sidebarProviderSection.hidden);
});
elements.chartHelpButton.addEventListener("click", (event) => {
  event.stopPropagation();
  setChartHelpOpen(elements.chartHelpPopover.hidden);
});
elements.chartHelpPopover.addEventListener("click", (event) => event.stopPropagation());
document.addEventListener("click", () => setChartHelpOpen(false));
elements.settingsButton.addEventListener("click", () => setView("settings"));
elements.homeButton.addEventListener("click", () => setHomeSection("summary"));
elements.trendButton.addEventListener("click", () => setHomeSection("trend"));
elements.activityButton.addEventListener("click", () => setHomeSection("activity"));
elements.settingsBackButton.addEventListener("click", () => setHomeSection("summary"));
elements.overviewPeriod.addEventListener("click", async () => {
  const presets = [7, 30, 90];
  const currentIndex = presets.indexOf(Number(dashboard.settings.chartDays));
  const nextDays = presets[(currentIndex + 1 + presets.length) % presets.length];
  await saveSettings({ chartDays: nextDays });
});
elements.repositoryLink.addEventListener("click", (event) => openProjectLink(event, REPOSITORY_URL));
elements.issueLink.addEventListener("click", (event) => openProjectLink(event, ISSUE_URL));
elements.rebuildCacheButton.addEventListener("click", rebuildCurrentProviderCache);
elements.chooseCodexHomeButton.addEventListener("click", () => chooseHome("codex"));
elements.chooseClaudeHomeButton.addEventListener("click", () => chooseHome("claude"));
elements.chooseCopilotHomeButton.addEventListener("click", () => chooseHome("copilot"));
elements.chooseCursorHomeButton.addEventListener("click", () => chooseHome("cursor"));
elements.chooseChatgptHomeButton.addEventListener("click", () => chooseHome("chatgpt"));
for (const button of elements.providerButtons) {
  button.addEventListener("click", async () => {
    if (!isProviderEnabled(button.dataset.provider)) return;
    setProviderMenuOpen(false);
    await saveSettings({ activeProvider: button.dataset.provider });
  });
  button.addEventListener("keydown", async (event) => {
    const directionByKey = {
      ArrowDown: 1,
      ArrowRight: 1,
      ArrowUp: -1,
      ArrowLeft: -1
    };
    const direction = directionByKey[event.key];
    if (!direction) return;
    event.preventDefault();
    await focusProviderByDirection(button.dataset.provider, direction);
  });
}
for (const button of elements.chartModeButtons) {
  button.addEventListener("click", () => {
    if (button.disabled || !dashboard.stats) return;
    dashboard.chartMode = button.dataset.chartMode;
    renderUsageChart(dashboard.stats);
  });
  button.addEventListener("keydown", (event) => {
    if (!dashboard.stats || !["ArrowLeft", "ArrowRight"].includes(event.key)) return;
    event.preventDefault();
    const enabled = elements.chartModeButtons.filter((candidate) => !candidate.disabled);
    const currentIndex = enabled.indexOf(button);
    const direction = event.key === "ArrowRight" ? 1 : -1;
    const next = enabled[(currentIndex + direction + enabled.length) % enabled.length];
    next.focus();
    next.click();
  });
}
document.addEventListener("click", (event) => {
  const target = event.target instanceof Element ? event.target : event.target?.parentElement;
  if (!target?.closest(".provider-switcher")) {
    setProviderMenuOpen(false);
  }
});
for (const input of elements.enabledProviderInputs) {
  input.addEventListener("change", async () => {
    const nextEnabledProviders = elements.enabledProviderInputs
      .filter((providerInput) => providerInput.checked)
      .map((providerInput) => providerInput.dataset.enabledProvider);

    if (!nextEnabledProviders.length) {
      input.checked = true;
      elements.settingsStatus.textContent = t("atLeastOneProvider");
      return;
    }

    const nextSettings = { enabledProviders: nextEnabledProviders };
    if (!nextEnabledProviders.includes(dashboard.settings.activeProvider)) {
      nextSettings.activeProvider = nextEnabledProviders[0];
    }
    await saveSettings(nextSettings, false);
  });
}
for (const button of elements.settingsNavButtons) {
  button.addEventListener("click", () => {
    const sectionId = button.dataset.settingsSection;
    const section = document.getElementById(sectionId);
    if (!section) return;
    clearSettingsSearch();
    activateSettingsNav(sectionId, { scroll: true });
  });
}
elements.settingsProvidersTab.addEventListener("click", () => {
  const preferredProvider = elements.settingsProviderNavButtons.find(
    (button) => button.dataset.settingsProvider === dashboard.settings.activeProvider
  );
  const fallbackProvider = elements.settingsProviderNavButtons[0];
  const sectionId = preferredProvider?.dataset.settingsSection || fallbackProvider?.dataset.settingsSection;
  if (!sectionId) return;
  clearSettingsSearch();
  activateSettingsNav(sectionId, { scroll: true });
});
elements.settingsSearchInput.addEventListener("input", updateSettingsSectionVisibility);
elements.themeSelect.addEventListener("change", async () => {
  await saveSettings({ theme: elements.themeSelect.value }, false);
});
elements.languageSelect.addEventListener("change", async () => {
  await saveSettings({ language: elements.languageSelect.value }, false);
});
elements.autoRefreshEnabledInput.addEventListener("change", async () => {
  await saveSettings({ autoRefreshEnabled: elements.autoRefreshEnabledInput.checked }, false);
});
elements.autoRefreshInput.addEventListener("change", async () => {
  const autoRefreshMinutes = normalizeAutoRefreshMinutes(
    elements.autoRefreshInput.value,
    normalizeAutoRefreshMinutes(dashboard.settings.autoRefreshMinutes)
  );
  elements.autoRefreshInput.value = autoRefreshMinutes;
  await saveSettings({ autoRefreshMinutes }, false);
});
for (const button of elements.accentButtons) {
  button.addEventListener("click", async () => {
    await saveSettings({ accentColor: button.dataset.accent }, false);
  });
}
for (const button of elements.periodButtons) {
  button.addEventListener("click", async () => {
    await saveSettings({ chartDays: Number(button.dataset.days) });
  });
}
elements.chartDaysInput.addEventListener("change", async () => {
  const chartDays = normalizeChartDays(elements.chartDaysInput.value, normalizeChartDays(dashboard.settings.chartDays));
  elements.chartDaysInput.value = chartDays;
  await saveSettings({ chartDays });
});
window.matchMedia("(prefers-color-scheme: dark)").addEventListener("change", () => {
  applyTheme(dashboard.settings.theme);
});
function syncTrayLanguage() {
  Promise.resolve(aiUsage.syncTrayLanguage?.(currentLanguage())).catch(() => {});
}

window.addEventListener("languagechange", () => {
  if (dashboard.settings.language !== "auto") return;
  syncTrayLanguage();
  renderSettings();
  if (dashboard.stats) {
    renderStats(dashboard.stats);
  }
});
window.addEventListener("keydown", (event) => {
  if ((event.metaKey || event.ctrlKey) && event.key.toLowerCase() === "f" && dashboard.view === "settings") {
    event.preventDefault();
    elements.settingsSearchInput.focus();
    elements.settingsSearchInput.select();
    return;
  }
  if ((event.metaKey || event.ctrlKey) && event.key.toLowerCase() === "k" && dashboard.view === "home") {
    event.preventDefault();
    setProviderMenuOpen(elements.sidebarProviderSection.hidden);
    if (!elements.sidebarProviderSection.hidden) {
      elements.providerButtons.find((button) => !button.hidden)?.focus();
    }
    return;
  }
  if (event.key === "Escape" && dashboard.view === "settings" && elements.settingsSearchInput.value) {
    clearSettingsSearch();
    updateSettingsSectionVisibility();
    elements.settingsSearchInput.focus();
  } else if (event.key === "Escape" && !elements.chartHelpPopover.hidden) {
    setChartHelpOpen(false);
    elements.chartHelpButton.focus();
  } else if (event.key === "Escape" && !elements.updateDialog.hidden) {
    closeUpdateDialog();
  } else if (event.key === "Escape" && !elements.sidebarProviderSection.hidden) {
    setProviderMenuOpen(false);
    elements.providerMenuButton.focus();
  }
});

function discardDisplayedUsage() {
  dashboard.discardResults();
  stopAutoRefreshTimer();
  syncLoading();
  renderStatsSkeleton();
  clearScanPlaceholders();
  elements.statusHeading.textContent = t("contextChanged");
  renderScanDiagnostics();
}

function suspendMain() {
  mainHidden = true;
  windowGeneration++;
  historyView.reset();
  discardDisplayedUsage();
}

// Serialize external settings reads with the user's own edits. Only an
// explicit reopen starts a new scan. Passive invalidation never calls the CLI.
async function applyContextChange(change, reopen = false) {
  if (!reopen && !change?.settings && !change?.codex && !change?.history) return;
  if (change?.history && !reopen && !change.settings) historyView.invalidatePreview();
  else historyView.reset();
  const affected = reopen || change.active || (change.codex && dashboard.settings.activeProvider === "codex");
  if (affected && !reopen) discardDisplayedUsage();
  const generation = windowGeneration;
  if (change.settings || reopen) {
    await dashboard.enqueueSettings(async () => {
      const settings = await aiUsage.getSettings();
      if (generation !== windowGeneration) return;
      const { contextChanged, languageChanged, intervalChanged } = dashboard.confirmSettings(settings);
      if (contextChanged) discardDisplayedUsage();
      renderSettings();
      if (languageChanged) {
        syncTrayLanguage();
        if (dashboard.stats) renderStats(dashboard.stats);
      }
      if (intervalChanged && !dashboard.activeScan) resetAutoRefreshTimer();
    });
  }
  if (mainHidden || generation !== windowGeneration) return;
  if (reopen) await refreshStats({ force: true });
  else if (affected && !dashboard.activeScan) resetAutoRefreshTimer();
}

async function checkWindowContext(reopen = false) {
  if (reopen) {
    mainHidden = false;
    windowGeneration++;
    historyView.reset();
    discardDisplayedUsage();
  }
  if (mainHidden || !aiUsage.checkContext) return;
  const generation = windowGeneration;
  try {
    const change = await aiUsage.checkContext();
    if (generation === windowGeneration) await applyContextChange(change, reopen);
  } catch {
    if (generation === windowGeneration) {
      historyView.reset();
      discardDisplayedUsage();
      resetAutoRefreshTimer();
    }
  }
}

window.addEventListener("blur", historyView.blur);
document.addEventListener("visibilitychange", () => {
  if (document.hidden) historyView.blur();
});
// Focus and the native restore notification may arrive in either order.
// The first one consumes mainHidden synchronously, before waiting for IPC.
function resumeOrCheck() {
  return checkWindowContext(mainHidden);
}

window.addEventListener("focus", resumeOrCheck);

async function listenForContextChanges() {
  const events = window.__TAURI__?.event;
  if (!events?.listen) return;
  await Promise.allSettled([
    events.listen("dial-main-hidden", suspendMain),
    events.listen("dial-main-restored", resumeOrCheck),
    events.listen("dial-context-changed", event => {
      applyContextChange(event.payload).catch(() => discardDisplayedUsage());
    })
  ]);
}

async function boot() {
  await dashboard.enqueueSettings(async () => {
    await listenForContextChanges();
    dashboard.confirmSettings(await aiUsage.getSettings());
    syncTrayLanguage();
    renderSettings();
    setView(dashboard.view);
  });
  await Promise.all([refreshStats(), checkForUpdates()]);
}

boot();
