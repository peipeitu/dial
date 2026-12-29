const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const test = require("node:test");
const vm = require("node:vm");

const root = path.resolve(__dirname, "..");
const rendererRoot = path.join(root, "src", "renderer");
const componentSources = fs
  .readdirSync(path.join(rendererRoot, "components"))
  .filter((file) => file.endsWith(".vue"))
  .map((file) => fs.readFileSync(path.join(rendererRoot, "components", file), "utf8"));
const rendererMarkup = [
  fs.readFileSync(path.join(rendererRoot, "index.html"), "utf8"),
  fs.readFileSync(path.join(rendererRoot, "App.vue"), "utf8"),
  ...componentSources
].join("\n");
// Reuse the production ES modules while keeping the shell and its mocked DOM
// in a fresh VM per test. The project supports Node versions with require(esm).
const rendererModules = {};
const rendererSource = fs
  .readFileSync(path.join(root, "src", "renderer", "renderer.js"), "utf8")
  .replace(/^import (\{[^}]+\}) from "(\.\/[\w-]+\.js)";$/gm, (_, bindings, file) => {
    rendererModules[file] = require(path.join(rendererRoot, file));
    return `const ${bindings} = rendererModules["${file}"];`;
  })
  .replace(/\nboot\(\);\s*$/, "\n");
const stylesSource = fs.readFileSync(path.join(rendererRoot, "styles.css"), "utf8");

function createElement() {
  const attributes = new Map();
  const styleValues = new Map();
  const children = [];
  const listeners = {};
  return {
    append(...nodes) {
      children.push(...nodes);
    },
    appendChild(node) {
      children.push(node);
      return node;
    },
    addEventListener(name, callback) { listeners[name] = callback; },
    dispatchEvent(event) { listeners[event.type]?.(event); },
    classList: {
      add() {},
      remove() {},
      toggle() {}
    },
    closest() {
      return this;
    },
    dataset: {},
    disabled: false,
    children,
    focus() {},
    querySelectorAll() { return []; },
    getContext() { return { clearRect() {}, beginPath() {}, moveTo() {}, lineTo() {}, stroke() {} }; },
    getBoundingClientRect() {
      return { bottom: 0, height: 0, left: 0, top: 0, width: 720 };
    },
    hidden: true,
    removeAttribute(name) {
      attributes.delete(name);
    },
    replaceChildren(...nodes) {
      children.splice(0, children.length, ...nodes);
    },
    scrollIntoView() {},
    setAttribute(name, value) {
      attributes.set(name, String(value));
    },
    getAttribute(name) {
      return attributes.get(name) ?? null;
    },
    style: {
      removeProperty(name) {
        styleValues.delete(name);
      },
      setProperty(name, value) {
        styleValues.set(name, String(value));
      },
      getPropertyValue(name) {
        return styleValues.get(name) ?? "";
      }
    },
    textContent: "",
    value: ""
  };
}

function loadRenderer(browser) {
  const elements = new Map();
  const document = {
    body: createElement(),
    createElement,
    createElementNS(namespace, tag) { const node = createElement(); node.tagName = tag; return node; },
    createTextNode(text) {
      return { textContent: String(text) };
    },
    documentElement: { lang: "" },
    addEventListener() {},
    getElementById(id) {
      if (!elements.has(id)) elements.set(id, createElement());
      return elements.get(id);
    },
    querySelector(selector) {
      return selector === "title" ? this.getElementById("documentTitle") : null;
    },
    querySelectorAll() {
      return [];
    }
  };
  const mediaQuery = {
    addEventListener() {},
    matches: false
  };
  const context = vm.createContext({
    rendererModules,
    document,
    navigator: {
      language: "zh-CN",
      languages: ["zh-CN"],
      platform: "MacIntel",
      ...browser
    },
    window: {
      listeners: {},
      getComputedStyle: () => document.body.style,
      // Browser fixtures exercise the production detector without the mock bridge.
      aiUsage: browser ? undefined : { platform: "darwin" },
      addEventListener(name, listener) { this.listeners[name] = listener; },
      clearInterval() {},
      clearTimeout() {},
      matchMedia() {
        return mediaQuery;
      },
      open() {},
      setInterval() {
        return 1;
      },
      setTimeout() {
        return 1;
      }
    }
  });

  vm.runInContext(rendererSource, context, { filename: "renderer.js" });
  return { context, elements };
}

test("every renderer element id exists in the HTML shell", () => {
  const htmlIds = new Set(Array.from(rendererMarkup.matchAll(/\bid="([^"]+)"/g), (match) => match[1]));
  for (const match of rendererMarkup.matchAll(/\b(?:section|navLabelId|titleId|enableId|homeLabelId|homeValueId|chooseId):\s*"([^"]+)"/g)) {
    htmlIds.add(match[1]);
  }
  const rendererIds = new Set(
    Array.from(rendererSource.matchAll(/document\.getElementById\("([^"]+)"\)/g), (match) => match[1])
  );
  const missing = Array.from(rendererIds).filter((id) => !htmlIds.has(id));

  assert.deepEqual(missing, []);
});

test("quota charts wait for official history instead of using recent thread totals", () => {
  const { context } = loadRenderer();

  const result = JSON.parse(
    vm.runInContext(
      `JSON.stringify(buildRateLimitBars({
        rateLimits: {
          windows: [{ windowMinutes: 300, usedPercent: 42, resetsAt: new Date(Date.now() + 60_000).toISOString() }]
        },
        latestThreads: [{ updatedAt: new Date().toISOString(), tokensUsed: 999999 }]
      }, 300, Date.now()))`,
      context
    )
  );

  assert.ok(result.items.every((item) => item.value === 0));
  assert.equal(result.sourceLabel, "本地额度快照");
  assert.match(result.interpretation, /只有最新额度快照/);
  assert.equal(result.legend.length, 1);
});

test("rate limit meters use one segment per hour or day", () => {
  const { context } = loadRenderer();

  const result = JSON.parse(
    vm.runInContext(
      `JSON.stringify([300, 10080].map((windowMinutes) => {
        const meter = document.createElement("div");
        const segmentCount = rateLimitSegmentCount(windowMinutes);
        appendSegmentedMeter(meter, 50, segmentCount);
        return {
          segmentCount,
          renderedCount: meter.children.length,
          cssCount: meter.style.getPropertyValue("--limit-segment-count")
        };
      }))`,
      context
    )
  );

  assert.deepEqual(result, [
    { segmentCount: 5, renderedCount: 5, cssCount: "5" },
    { segmentCount: 7, renderedCount: 7, cssCount: "7" }
  ]);
});

test("quota meter projection preserves the original window-average calculation", () => {
  const { context } = loadRenderer();
  const result = JSON.parse(vm.runInContext(`JSON.stringify((() => {
    Date.now = () => 1_800_000_000_000;
    return [
      { windowMinutes: 10080, usedPercent: 15, remainingHours: 160 },
      { windowMinutes: 300, usedPercent: 50, remainingHours: 4 },
      { windowMinutes: 300, usedPercent: 0, remainingHours: 5 },
      { windowMinutes: 300, usedPercent: 20, remainingHours: 0 },
      { windowMinutes: 300, usedPercent: 20, remainingHours: 5 },
      { windowMinutes: 0, usedPercent: 20, remainingHours: 1 }
    ].map(({ remainingHours, ...limit }) => projectedRateLimitRemaining({
      ...limit, resetsAt: new Date(Date.now() + remainingHours * 3600000).toISOString()
    }, Date.now())).concat(projectedRateLimitRemaining({ windowMinutes: 300, usedPercent: 20, resetsAt: "invalid" }, Date.now()));
  })())`, context));
  assert.deepEqual(result, [-215, -150, 100, null, null, null, null]);
});

test("quota meter colors include the exact zero, minus 20 and minus 50 boundaries", () => {
  const { context } = loadRenderer();
  const result = JSON.parse(vm.runInContext(
    'JSON.stringify([100, 0.01, 0, -19.99, -20, -20.01, -49.99, -50, -50.01, -215, null, NaN].map(rateLimitMeterStatus))',
    context
  ));
  assert.deepEqual(result, ["green", "green", "yellow", "yellow", "yellow", "orange", "orange", "orange", "red", "red", "unknown", "unknown"]);
  for (const status of ["green", "yellow", "orange", "red", "unknown"]) {
    assert.ok(stylesSource.includes(`.limit-meter[data-status="${status}"]`));
  }
  assert.match(stylesSource, /background: var\(--limit-fill, #58d68d\)/);
});

test("quota rows only show actual remaining quota and reset countdown", () => {
  const { context } = loadRenderer();
  const result = JSON.parse(vm.runInContext(`JSON.stringify((() => {
    Date.now = () => 1_800_000_000_000;
    renderRateLimits({ windows: [{
      windowMinutes: 10080, usedPercent: 15, remainingPercent: 85,
      resetsAt: new Date(Date.now() + 160 * 3600000).toISOString()
    }] });
    const row = elements.rateLimitList.children[0];
    return {
      remaining: row.children[2].children[0].textContent,
      segments: row.children[3].children.length,
      status: row.children[3].dataset.status,
      filledSegments: row.children[3].children.map(segment => segment.children[0].style.width),
      metaText: row.children[4].children.map(node => node.textContent),
      resetAt: row.children[4].children[0].dataset.resetCountdown
    };
  })())`, context));
  assert.equal(result.remaining, "85%");
  assert.equal(result.segments, 7);
  assert.equal(result.status, "red");
  assert.equal(result.filledSegments.filter(width => width === "100%").length, 5);
  assert.equal(result.filledSegments[6], "0%");
  assert.deepEqual(result.metaText, ["更新 6天 16小时"]);
  assert.ok(result.resetAt);
  assert.doesNotMatch(rendererSource, /quotaAllowance|rateLimitAllowance|exhaustionCountdown|projectedEmpty/);
});

test("workspace pie uses all tokens as denominator and retains unlisted usage", () => {
  const { context } = loadRenderer();
  const result = JSON.parse(vm.runInContext(`JSON.stringify((() => {
    const stats = { totals: { totalTokens: 1000 }, workspaces: [{ name: "small", value: 100 }, { name: "large", value: 600 }] };
    return { shares: localWorkspaceShares(stats), originalFirst: stats.workspaces[0].name };
  })())`, context));
  assert.deepEqual(result.shares.map(({ name, value, percent }) => ({ name, value, percent })), [
    { name: "large", value: 600, percent: 60 },
    { name: "small", value: 100, percent: 10 },
    { name: "其他／未归属", value: 300, percent: 30 }
  ]);
  assert.equal(result.originalFirst, "small");
});

test("workspace pie labels top three and shows details while a slice is hovered or focused", () => {
  const { context } = loadRenderer();
  const result = JSON.parse(vm.runInContext(`JSON.stringify((() => {
    renderWorkspaceTokenShare({ totals: { totalTokens: 100 }, workspaces: [
      { name: "one", value: 40 }, { name: "two", value: 30 }, { name: "three", value: 20 }, { name: "four", value: 10 }
    ] });
    const nodes = elements.workspaceSharePie.children[0].children;
    const path = nodes[0];
    const sideLayers = path.children[0].children.length;
    path.dispatchEvent({ type: "mouseenter" });
    const hover = { text: elements.workspaceShareTooltip.textContent, hidden: elements.workspaceShareTooltip.hidden };
    path.dispatchEvent({ type: "mouseleave" });
    const hiddenAfterLeave = elements.workspaceShareTooltip.hidden;
    path.dispatchEvent({ type: "focus" });
    const focused = !elements.workspaceShareTooltip.hidden;
    path.dispatchEvent({ type: "blur" });
    const labels = nodes.filter(node => node.tagName === "text").map(node => node.textContent);
    renderWorkspaceTokenShare(null);
    return { sideLayers, hover, hiddenAfterLeave, focused, labels, emptyText: elements.workspaceSharePie.textContent, emptyCount: elements.workspaceSharePie.children.length, tooltipHidden: elements.workspaceShareTooltip.hidden };
  })())`, context));
  assert.equal(result.sideLayers, 10);
  assert.equal(result.hover.text, "one\n40 token · 40%");
  assert.equal(result.hover.hidden, false);
  assert.equal(result.hiddenAfterLeave, true);
  assert.equal(result.focused, true);
  assert.deepEqual(result.labels.sort(), ["one", "three", "two"]);
  assert.equal(result.emptyText, "暂无本地 token 记录");
  assert.equal(result.emptyCount, 0);
  assert.equal(result.tooltipHidden, true);
  assert.match(stylesSource, /translate\(var\(--slice-x\), var\(--slice-y\)\)/);
});

test("a single workspace renders a complete circle", () => {
  const { context } = loadRenderer();
  const result = vm.runInContext(`(() => {
    renderWorkspaceTokenShare({ totals: { totalTokens: 100 }, workspaces: [{ name: "only", value: 100 }] });
    return elements.workspaceSharePie.children[0].children[0].children[1].getAttribute("d");
  })()`, context);
  assert.equal((result.match(/ A /g) || []).length, 2);
});

test("new insight rows localize and clear stale values", () => {
  const { context } = loadRenderer();
  const result = JSON.parse(vm.runInContext(`JSON.stringify((() => {
    renderUsageInsights({dailySeries: [{date: "2020-01-01", tokens: 1200}, {date: "2020-01-02", tokens: 0}]});
    const populated = [elements.insightActiveDaysValue.textContent, elements.insightMedianValue.textContent];
    dashboard.settings.language = "en";
    renderUsageInsights({dailySeries: []});
    return { populated, active: elements.insightActiveDaysValue.textContent, median: elements.insightMedianValue.textContent, note: elements.insightMedianNote.textContent };
  })())`, context));
  assert.deepEqual(result.populated, ["1 / 2 天", "1.2K"]);
  assert.equal(result.active, "-");
  assert.equal(result.median, "-");
  assert.equal(result.note, "No completed active days");
});

test("today token metric uses today's total and period share", () => {
  const { context, elements } = loadRenderer();

  vm.runInContext(
    `
      elements.todayTokens.textContent = formatCompact(1500);
      updateTodayTokensMeter(statsRatioPercent(1500, 10000));
    `,
    context
  );

  assert.equal(elements.get("todayTokens").textContent, "1.5K");
  assert.equal(elements.get("todayTokensMeter").style.getPropertyValue("--today-token-progress"), "15%");
  assert.equal(elements.get("todayTokensMeter").getAttribute("aria-valuenow"), "15");
});

test("explicit dark theme is applied to the renderer body", () => {
  const { context } = loadRenderer();

  const theme = vm.runInContext(
    `applyTheme("dark"); document.body.dataset.theme`,
    context
  );

  assert.equal(theme, "dark");
});

test("Tauri updater timestamps render without invalidating the update dialog", () => {
  const { context, elements } = loadRenderer();

  const result = JSON.parse(
    vm.runInContext(
      `JSON.stringify({
        tauri: formatDate("2026-08-06 13:37:58.292 +00:00:00"),
        invalid: formatDate("not-a-date")
      })`,
      context
    )
  );

  assert.notEqual(result.tauri, "-");
  assert.equal(result.invalid, "-");

  vm.runInContext(
    `
      updateInfo = {
        supported: true,
        available: true,
        currentVersion: "0.1.7",
        version: "0.1.9",
        notes: "Dial 0.1.9",
        publishedAt: "2026-08-06 13:37:58.292 +00:00:00"
      };
      renderUpdateDialog();
    `,
    context
  );

  assert.equal(elements.get("dialogLatestVersion").textContent, "0.1.9");
  assert.notEqual(elements.get("dialogPublishedAt").textContent, "-");
});

for (const [platform, legacy, hint, conflicting, base] of [
  ["darwin", "MacIntel", "macOS", "Win32", "~/Library/Application Support"],
  ["windows", "Win32", "Windows", "Linux aarch64", "%APPDATA%"],
  ["linux", "Linux x86_64", "Linux", "Win32", "~/.config"]
]) {
  test(`${platform} provider defaults use browser platform hints before legacy platform`, () => {
    for (const browser of [
      { platform: legacy },
      { platform: conflicting, userAgentData: { platform: hint } }
    ]) {
      const { context } = loadRenderer(browser);
      assert.equal(context.document.body.dataset.platform, platform);
      assert.equal(vm.runInContext("defaultCopilotHome()", context), `${base}/Code/User/globalStorage/github.copilot-chat`);
      assert.equal(vm.runInContext("defaultCursorHome()", context), `${base}/Cursor/User/globalStorage`);
      assert.equal(vm.runInContext("defaultChatgptHome()", context), `${base}/com.openai.chat`);
    }
  });
}

test("unpriced providers show an explicit unavailable cost state", () => {
  const { context, elements } = loadRenderer();

  vm.runInContext(
    `
      dashboard.settings.language = "zh";
      renderCostMetricLabels(30);
      renderCostMetricValues({
        featured: {
          costAvailable: false,
          todayCost: 0,
          periodCost: 0
        }
      });
    `,
    context
  );

  assert.equal(elements.get("todayCost").textContent, "不可用");
  assert.equal(elements.get("periodCost").textContent, "不可用");
  assert.equal(elements.get("todayCost").getAttribute("title"), "暂无可靠定价");
});

test("scan diagnostics render the active provider cache result", () => {
  const { context, elements } = loadRenderer();

  vm.runInContext(
    `
      dashboard.settings.language = "zh";
      dashboard.settings.activeProvider = "codex";
      dashboard.diagnostics = [{
        provider: "codex",
        elapsedMs: 42,
        totalFiles: 10,
        cacheHits: 8,
        parsedFiles: 2,
        deletedFiles: 1,
        failedFiles: 0,
        cacheHitRate: 80,
        cacheWriteSucceeded: true,
        cacheWriteSkipped: false
      }];
      renderScanDiagnostics();
    `,
    context
  );

  assert.equal(elements.get("scanProviderValue").textContent, "Codex");
  assert.equal(elements.get("scanDiagnosticsSummary").textContent, "42 ms · 命中 8/10（80%）");
  assert.equal(elements.get("scanDiagnosticsMeta").textContent, "重新解析 2 · 删除 1 · 失败 0");
  assert.equal(elements.get("rebuildCacheStatus").textContent, "缓存运行正常");
});

test("missing Codex logs are separate from failed reads and cache writes", () => {
  const { context, elements } = loadRenderer();
  vm.runInContext(`
    dashboard.settings.language = "zh";
    dashboard.settings.activeProvider = "codex";
    dashboard.diagnostics = [{ provider: "codex", missingFiles: 12, failedFiles: 0,
      cacheWriteSucceeded: true, cacheWriteSkipped: false }];
    renderScanDiagnostics();
  `, context);
  assert.match(elements.get("scanDiagnosticsMeta").textContent, /缺失日志 12/);
  assert.equal(elements.get("rebuildCacheStatus").textContent, "缓存运行正常");
  vm.runInContext(`
    dashboard.settings.language = "en";
    Object.assign(dashboard.diagnostics[0], { failedFiles: 1, cacheWriteSkipped: true });
    renderScanDiagnostics();
  `, context);
  assert.match(elements.get("scanDiagnosticsMeta").textContent, /12 missing logs/);
  assert.match(elements.get("rebuildCacheStatus").textContent, /cache write was skipped/);
});

test("cache rebuild does not report success when failed files skip the cache write", () => {
  const { context, elements } = loadRenderer();

  vm.runInContext(
    `
      dashboard.settings.language = "zh";
      dashboard.settings.activeProvider = "codex";
      dashboard.diagnostics = [{
        provider: "codex",
        elapsedMs: 42,
        totalFiles: 10,
        cacheHits: 0,
        parsedFiles: 9,
        deletedFiles: 0,
        failedFiles: 1,
        cacheHitRate: 0,
        cacheWriteSucceeded: true,
        cacheWriteSkipped: true
      }];
      dashboard.rebuildResult = {
        provider: "codex",
        error: "",
        problem: scanDiagnosticsProblem(dashboard.diagnostics[0])
      };
      renderScanDiagnostics();
    `,
    context
  );

  assert.equal(
    elements.get("rebuildCacheStatus").textContent,
    "扫描有 1 个失败文件，已跳过缓存写入"
  );
});

test("scan status distinguishes contention and an unavailable cache from a normal write failure", () => {
  const { context, elements } = loadRenderer();
  vm.runInContext('dashboard.diagnostics = [{provider:"codex",cacheStatus:"busy",cacheWriteSucceeded:false}]; renderScanDiagnostics()',context);
  assert.match(elements.get("rebuildCacheStatus").textContent, /其他实例/);
  vm.runInContext('dashboard.settings.language="en"; dashboard.diagnostics[0].cacheStatus="unavailable"; renderScanDiagnostics()',context);
  assert.match(elements.get("rebuildCacheStatus").textContent, /scanned directly/);
});

test("cache rebuild reports cache write and diagnostics verification failures", () => {
  const { context, elements } = loadRenderer();

  vm.runInContext(
    `
      dashboard.settings.language = "zh";
      dashboard.settings.activeProvider = "codex";
      dashboard.rebuildResult = {
        provider: "codex",
        error: "",
        problem: scanDiagnosticsProblem({
          provider: "codex",
          failedFiles: 0,
          cacheWriteSucceeded: false,
          cacheWriteSkipped: false
        })
      };
      renderScanDiagnostics();
    `,
    context
  );
  assert.equal(elements.get("rebuildCacheStatus").textContent, "扫描完成，但缓存写入失败");

  vm.runInContext(
    `
      dashboard.rebuildResult = {
        provider: "codex",
        error: "",
        problem: scanDiagnosticsProblem(null)
      };
      renderScanDiagnostics();
    `,
    context
  );
  assert.equal(
    elements.get("rebuildCacheStatus").textContent,
    "统计已刷新，但无法确认缓存重建结果"
  );
});

test("Codex account summary renders 1/7/30-day windows, coverage and the service cutoff", () => {
  const { context, elements } = loadRenderer();
  vm.runInContext(`
    dashboard.settings.language = "zh";
    renderCodexAccountUsage({accountUsage: {
      dataThrough: "2026-11-08", fetchedAt: "2026-11-09T00:00:00Z", cached: false,
      windows: [
        {days:1,startDate:"2026-11-08",endDate:"2026-11-08",tokens:50,availableDays:1},
        {days:7,startDate:"2026-11-02",endDate:"2026-11-08",tokens:250,availableDays:7},
        {days:30,startDate:"2026-10-10",endDate:"2026-11-08",tokens:1250,availableDays:29}
      ]
    }});
  `, context);
  assert.equal(elements.get("localUsageSummary").hidden, true);
  assert.equal(elements.get("codexUsageSummary").hidden, false);
  assert.equal(elements.get("codexUsageThrough").textContent, "数据截至 2026-11-08");
  assert.equal(elements.get("codexDayTokens").textContent, "50");
  assert.equal(elements.get("codexWeekTokens").textContent, "250");
  assert.equal(elements.get("codexMonthTokens").textContent, "1.3K");
  assert.match(elements.get("codexWeekRange").textContent, /2026-11-02.*2026-11-08/);
  assert.match(elements.get("codexMonthRange").textContent, /29\/30.*不完整/);
  assert.match(elements.get("codexUsageStatus").textContent, /非滚动 24 小时/);
});

test("Codex summary distinguishes unavailable, cached and genuine zero usage and switches providers", () => {
  const { context, elements } = loadRenderer();
  vm.runInContext(`renderCodexAccountUsage({featured:{todayTokens:999999},accountUsage:{error:"offline",windows:[]}})`, context);
  assert.equal(elements.get("codexDayTokens").textContent, "-");
  assert.match(elements.get("codexUsageStatus").textContent, /暂不可用/);
  vm.runInContext(`
    dashboard.settings.language = "en";
    renderCodexAccountUsage({accountUsage:{dataThrough:"2026-11-08",cached:true,error:"offline",
      windows:[{days:1,startDate:"2026-11-08",endDate:"2026-11-08",tokens:0,availableDays:1}]}});
  `, context);
  assert.equal(elements.get("codexDayTokens").textContent, "0");
  assert.match(elements.get("codexUsageThrough").textContent, /Data through 2026-11-08/);
  assert.match(elements.get("codexUsageStatus").textContent, /Refresh failed/);
  vm.runInContext(`renderCodexAccountUsage({}, "claude")`, context);
  assert.equal(elements.get("codexUsageSummary").hidden, true);
  assert.equal(elements.get("localUsageSummary").hidden, false);
});

test("account token chart marks unknown dates and never estimates costs or uses local totals", () => {
  const { context } = loadRenderer();
  const result = JSON.parse(vm.runInContext(`JSON.stringify(buildTokenBars({
    accountUsage:{dataThrough:"2026-11-08",missingDates:["2026-11-07"]},
    dailySeries:[{date:"2026-11-07",tokens:999999,cost:42},{date:"2026-11-08",tokens:50,cost:1}]
  }))`, context));
  assert.equal(result.items[0].value, null);
  assert.equal(result.items[0].missing, true);
  assert.match(result.items[0].displayValue, /未返回/);
  assert.equal(result.items[1].secondaryValue, "50 token");
  assert.match(result.sourceLabel, /服务端/);
  assert.match(result.interpretation, /50 token.*1\/2.*2026-11-08/);
  assert.doesNotMatch(result.interpretation, /999/);
});

test("local workspace shares do not use account lifetime tokens as their denominator", () => {
  const { context } = loadRenderer();
  const result = JSON.parse(vm.runInContext(`JSON.stringify(localWorkspaceShares({
    totals:{totalTokens:1000000},accountUsage:{localTotalTokens:100},workspaces:[{name:"local",value:50}]
  }))`, context));
  assert.equal(result[0].percent, 50);
});

test("language initialization also renders Codex account status without stale variables", () => {
  const { context, elements } = loadRenderer();
  vm.runInContext("applyLanguage()", context);
  assert.equal(elements.get("codexUsageTitle").textContent, "账号 token 用量");
  assert.equal(elements.get("codexDayTokens").textContent, "-");
});

test("refresh drops the previous local identity while loading and after rejection for every provider", async () => {
  for (const provider of ["claude", "copilot", "cursor", "chatgpt"]) {
    const { context, elements } = loadRefreshFixture();
    context.provider = provider;
    await vm.runInContext(`dashboard.settings.activeProvider = provider;
      aiUsage.getStats = async () => ({...sample, account:{ displayName:"Earlier" }});
      refreshStats();`, context);
    assert.equal(elements.get("accountName").textContent, "Earlier");
    const pending = vm.runInContext(`let rejectScan;
      aiUsage.getStats = () => new Promise((_, reject) => { rejectScan = reject; });
      refreshStats({showLoading:false});`, context);
    assert.notEqual(elements.get("accountName").textContent, "Earlier");
    vm.runInContext('rejectScan(new Error("offline"))', context);
    await pending;
    assert.equal(vm.runInContext("dashboard.stats", context), null);
    assert.notEqual(elements.get("accountName").textContent, "Earlier");
  }
});

test("a shared Codex folder explains hidden records without hiding the active account total", () => {
  const { context, elements } = loadRefreshFixture();
  vm.runInContext(`const shared = {...sample, accountUsage:{localHistoryHidden:true, identityAvailable:true,
    dataThrough:"2026-10-01", windows:[{days:1,tokens:42,availableDays:1}]}};
    renderStats(shared);`,context);
  assert.match(elements.get("statusHeading").textContent, /无法确认.*归属/);
  assert.match(elements.get("activityMeta").textContent, /已隐藏/);
  assert.equal(elements.get("codexDayTokens").textContent, "42");
  vm.runInContext('dashboard.settings.language="en"; renderStats(shared)',context);
  assert.match(elements.get("statusHeading").textContent, /hidden/);
  vm.runInContext('renderStats({...shared, accountUsage:{...shared.accountUsage, localHistoryHidden:false,identityAvailable:false}})',context);
  assert.match(elements.get("codexUsageStatus").textContent, /not saved/);
});

test("a newer matching snapshot is distinguished from offline fallback and the plan has local scope", () => {
  const { context, elements } = loadRefreshFixture();
  vm.runInContext(`renderStats({...sample,account:{planType:"pro", planLabel:"Pro"},
    accountUsage:{cached:true,dataThrough:"2026-10-01",windows:[]}})`, context);
  assert.match(elements.get("accountPlan").textContent, /本地记录 · Pro/);
  assert.match(elements.get("codexUsageStatus").textContent, /较新/);
  assert.doesNotMatch(elements.get("codexUsageStatus").textContent, /失败/);
});

test("a Codex refresh cannot reuse another login's snapshot, even if IPC fails", async () => {
  const { context, elements } = loadRenderer();
  const pending = vm.runInContext(`
    const old = {
      account: { displayName: "Example A" },
      accountUsage: { dataThrough: "2026-11-08", windows: [{days: 1, tokens: 42, availableDays: 1}] },
      featured: {}, totals: {}, models: [], workspaces: [], sources: [], latestThreads: []
    };
    renderStats(old);
    elements.chartTooltip.hidden = false;
    let rejectScan;
    aiUsage.getStats = () => new Promise((_, reject) => { rejectScan = reject; });
    refreshStats();
  `, context);
  assert.equal(elements.get("codexDayTokens").textContent, "-");
  assert.equal(elements.get("chartTooltip").hidden, true);
  assert.equal(vm.runInContext("dashboard.stats", context), null);
  vm.runInContext('rejectScan(new Error("offline"))', context);
  await pending;
  assert.match(elements.get("codexUsageStatus").textContent, /暂不可用/);
  assert.equal(elements.get("dailyChart").children.length, 0);
  assert.equal(elements.get("refreshButton").disabled, false);
  vm.runInContext('dashboard.settings.language = "en"; applyLanguage()', context);
  assert.match(elements.get("codexUsageStatus").textContent, /unavailable/);
});

test("switching providers during a foreground refresh releases loading and ignores stale results", async () => {
  const { context, elements } = loadRenderer();
  const first = vm.runInContext(`
    let finish;
    aiUsage.getStats = () => new Promise(resolve => { finish = resolve; });
    refreshStats({ force: true });
  `, context);
  assert.equal(elements.get("refreshButton").disabled, true);
  await vm.runInContext(`
    dashboard.settings.activeProvider = "claude";
    const latest = { featured: {}, totals: {}, models: [], workspaces: [], sources: [], latestThreads: [] };
    aiUsage.getStats = async () => latest;
    refreshStats({ showLoading: false });
  `, context);
  vm.runInContext("finish({})", context);
  await first;
  assert.equal(elements.get("refreshButton").disabled, false);
  assert.equal(vm.runInContext("dashboard.stats === latest", context), true);
  assert.equal(elements.get("errorPanel").hidden, true);
});

test("local Claude estimates never enable official quota snapshot charts", () => {
  const { context } = loadRenderer();
  const modes = vm.runInContext(`
    elements.chartModeButtons = ["five-hour", "weekly", "tokens"].map(chartMode => {
      const button = document.createElement("button");
      button.dataset.chartMode = chartMode;
      return button;
    });
    dashboard.chartMode = "weekly";
    const windows = [300, 10080].map(windowMinutes => ({windowMinutes, usedPercent: 10, remainingPercent: 90}));
    syncChartMode({rateLimits: {planType: "local_estimate", windows}});
    const local = elements.chartModeButtons.filter(b => !b.hidden).map(b => b.dataset.chartMode);
    syncChartMode({rateLimits: {planType: "pro", windows}});
    JSON.stringify([dashboard.chartMode, local, elements.chartModeButtons.filter(b => !b.hidden).length]);
  `, context);
  assert.deepEqual(JSON.parse(modes), ["tokens", ["tokens"], 3]);
});

test("context loss and scan failure clear obsolete quota tabs", async () => {
  for (const fail of [false, true]) {
    const { context } = loadRefreshFixture();
    const tabs = vm.runInContext(`
      elements.chartModeButtons = ["five-hour", "tokens"].map(chartMode => {
        const button = document.createElement("button");
        button.dataset.chartMode = chartMode;
        return button;
      });
      dashboard.chartMode = "five-hour";
      renderStats({...sample, rateLimits:{planType:"pro", windows:[{windowMinutes:300, usedPercent:10, remainingPercent:90}]}});
      elements.chartModeButtons
    `, context);
    assert.equal(tabs[0].getAttribute("aria-selected"), "true");
    await vm.runInContext(fail
      ? 'aiUsage.getStats = async () => { throw new Error("offline"); }; refreshStats()'
      : 'applyContextChange({codex:true})', context);
    assert.ok(tabs[0].hidden && tabs[0].disabled);
    assert.equal(tabs[0].getAttribute("aria-selected"), "false");
    assert.equal(tabs[1].getAttribute("aria-selected"), "true");
  }
});

test("a late cache rebuild cannot replace a newer refresh of the same provider", async () => {
  const { context, elements } = loadRenderer();
  const rebuilding = vm.runInContext(`
    let finishRebuild;
    aiUsage.rebuildStatsCache = () => new Promise(resolve => { finishRebuild = resolve; });
    rebuildCurrentProviderCache();
  `, context);
  const refreshing = vm.runInContext(`
    let finishRefresh;
    aiUsage.getStats = () => new Promise(resolve => { finishRefresh = resolve; });
    refreshStats({ force: true });
  `, context);
  vm.runInContext("finishRebuild({featured: {}, totals: {}, models: [], workspaces: [], sources: [], latestThreads: []})", context);
  await rebuilding;
  assert.equal(vm.runInContext("dashboard.stats", context), null);
  assert.equal(elements.get("refreshButton").disabled, true);
  vm.runInContext("finishRefresh({featured: {}, totals: {}, models: [], workspaces: [], sources: [], latestThreads: []})", context);
  await refreshing;
  assert.equal(elements.get("refreshButton").disabled, false);
});

test("selecting another home invalidates an earlier background scan", async () => {
  const { context } = loadRenderer();
  const pending = vm.runInContext(`
    let finishOld;
    aiUsage.getStats = () => new Promise(resolve => { finishOld = resolve; });
    refreshStats({ force: true, showLoading: false });
  `, context);
  await vm.runInContext(`
    const selected = {featured: {}, totals: {}, models: [], workspaces: [], sources: [], latestThreads: []};
    aiUsage.chooseHome = async () => "/example";
    aiUsage.updateSettings = async settings => settings;
    aiUsage.getStats = async () => selected;
    chooseHome("codex");
  `, context);
  vm.runInContext("finishOld({...selected})", context);
  await pending;
  assert.equal(vm.runInContext("dashboard.stats === selected", context), true);
});

test("missing service dates break the sparkline and never pull older days into a comparison", () => {
  const { context, elements } = loadRenderer();
  const points = vm.runInContext(`
    let sparkline;
    charts.renderInsightSparkline = values => { sparkline = values; };
    renderUsageInsights({
      dailySeries: Array.from({length: 16}, (_, i) => ({date: String(i), tokens: i})),
      accountUsage: {dataThrough: "15", missingDates: ["9"]}
    });
    JSON.stringify(sparkline);
  `, context);
  assert.deepEqual(JSON.parse(points), [2,3,4,5,6,7,8,null,10,11,12,13,14,15]);
  assert.equal(elements.get("insightTrendValue").textContent, "-");
});

test("the chart never quotes a price for unpriced local usage", () => {
  const { context } = loadRenderer();
  const secondary = vm.runInContext(`
    buildTokenBars({featured:{costAvailable:false},dailySeries:[{date:"2026-06-30", tokens:50,cost:0}]}).items[0].secondaryValue
  `, context);
  assert.equal(secondary, "50 token");
});

test("expired quota countdowns avoid duplicate update labels", () => {
  const { context } = loadRenderer();
  assert.equal(context.formatUpdateCountdown("2020-01-01T00:00:00Z"), "即将更新");
  vm.runInContext('dashboard.settings.language="en"', context);
  assert.equal(context.formatUpdateCountdown("2020-01-01T00:00:00Z"), "Updating soon");
});

function loadRefreshFixture() {
  const fixture = loadRenderer();
  vm.runInContext(`
    const sample = {featured: {}, totals: {}, models: [], workspaces: [], sources: [], latestThreads: []};
    aiUsage.updateSettings = async next => next;
    aiUsage.getStats = async () => sample;
    aiUsage.getScanDiagnostics = async () => [];
  `, fixture.context);
  return fixture;
}

test("settings writes use the last confirmed base while scans run independently", async () => {
  const { context } = loadRefreshFixture();
  const first = vm.runInContext(`
    const writes = [];
    let releaseWrite, finishScan;
    aiUsage.updateSettings = (next, base) => {
      writes.push({next, base});
      if (writes.length === 1) return new Promise(resolve => {
        releaseWrite = () => resolve({...next, accentColor: "red"});
      });
      return Promise.resolve(next);
    };
    aiUsage.getStats = () => new Promise(resolve => { finishScan = resolve; });
    saveSettings({activeProvider: "claude"});
  `, context);
  const second = vm.runInContext('saveSettings({theme: "dark"}, false)', context);
  await new Promise(setImmediate);
  assert.equal(vm.runInContext("writes.length", context), 1);
  vm.runInContext("releaseWrite()", context);
  await new Promise(setImmediate);
  assert.equal(vm.runInContext("writes.length", context), 2);
  assert.equal(vm.runInContext("writes[1].base.activeProvider", context), "claude");
  assert.equal(vm.runInContext("writes[1].next.accentColor", context), "red");
  assert.equal(vm.runInContext("dashboard.settings.theme", context), "dark");
  vm.runInContext("finishScan(sample)", context);
  await Promise.all([first, second]);
});

test("a failed settings write restores controls and allows the following save", async () => {
  const { context, elements } = loadRefreshFixture();
  await vm.runInContext(`
    elements.themeSelect.value = "dark";
    aiUsage.updateSettings = async () => { throw "busy"; };
    saveSettings({theme:"dark"}, false);
  `, context);
  assert.equal(elements.get("themeSelect").value, "system");
  assert.match(elements.get("settingsStatus").textContent, /保存失败/);
  assert.equal(elements.get("errorPanel").hidden, false);
  await vm.runInContext(`
    aiUsage.updateSettings = async next => next;
    saveSettings({accentColor:"green"}, false);
  `, context);
  assert.equal(vm.runInContext("dashboard.settings.accentColor", context), "green");
  assert.equal(elements.get("errorPanel").hidden, true);
});

test("a folder picker does not steal a newer provider selection even during a pending write", async () => {
  const { context } = loadRefreshFixture();
  const picker = vm.runInContext(`
    let select, release;
    const scans = [];
    aiUsage.getStats = async provider => { scans.push(provider); return sample; };
    aiUsage.chooseHome = () => new Promise(resolve => { select = resolve; });
    aiUsage.updateSettings = next => {
      if (next.activeProvider === "cursor" && !next.claudeHome) {
        return new Promise(resolve => { release = () => resolve(next); });
      }
      return Promise.resolve(next);
    };
    chooseHome("claude");
  `, context);
  const change = vm.runInContext('saveSettings({activeProvider:"cursor"})', context);
  vm.runInContext('select("/fixtures/claude")', context);
  await new Promise(setImmediate);
  vm.runInContext("release()", context);
  await Promise.all([change, picker]);
  assert.equal(vm.runInContext("dashboard.settings.claudeHome", context), "/fixtures/claude");
  assert.equal(vm.runInContext("dashboard.settings.activeProvider", context), "cursor");
  assert.equal(vm.runInContext("scans.join()", context), "cursor");
});

test("a folder change clears diagnostics and keeps the saved path on scan failure", async () => {
  const { context, elements } = loadRefreshFixture();
  await vm.runInContext(`
    dashboard.settings.activeProvider = "claude";
    dashboard.stats = sample;
    renderStats(sample);
    dashboard.diagnostics = [{provider:"claude", totalFiles: 123}];
    dashboard.rebuildResult = {provider:"claude", error:"old"};
    aiUsage.chooseHome = async () => "/fixtures/new";
    aiUsage.getStats = async () => { throw "scan failed"; };
    chooseHome("claude");
  `, context);
  assert.equal(elements.get("claudeHomeValue").textContent, "/fixtures/new");
  assert.equal(vm.runInContext("dashboard.stats", context), null);
  assert.equal(vm.runInContext("activeScanDiagnostics()", context), null);
  assert.equal(vm.runInContext("dashboard.rebuildResult", context), null);
  assert.equal(elements.get("refreshButton").disabled, false);
  assert.equal(elements.get("errorPanel").hidden, false);
});

test("late diagnostics cannot overwrite the next scan, rebuild result or timer", async () => {
  const { context, elements } = loadRefreshFixture();
  const rebuild = vm.runInContext(`
    let finishDiagnostics, resets = 0;
    resetAutoRefreshTimer = () => { resets++; };
    aiUsage.rebuildStatsCache = async () => sample;
    aiUsage.getScanDiagnostics = () => new Promise(resolve => { finishDiagnostics = resolve; });
    rebuildCurrentProviderCache();
  `, context);
  await new Promise(setImmediate);
  await vm.runInContext(`
    aiUsage.getScanDiagnostics = async () => [{provider:"codex",totalFiles:12}];
    refreshStats({force:true});
  `, context);
  assert.equal(elements.get("refreshButton").disabled, false);
  const resetCount = vm.runInContext("resets", context);
  vm.runInContext('finishDiagnostics([{provider:"codex",totalFiles:2}])', context);
  await rebuild;
  assert.equal(vm.runInContext("activeScanDiagnostics().totalFiles", context), 12);
  assert.equal(vm.runInContext("dashboard.rebuildResult", context), null);
  assert.equal(vm.runInContext("resets", context), resetCount);
});

test("early edits wait for the persisted settings, without waiting for the startup scan", async () => {
  const { context } = loadRefreshFixture();
  const startup = vm.runInContext(`
    let read, finishScan, submitted;
    aiUsage.getSettings = () => new Promise(resolve => { read = resolve; });
    aiUsage.getStats = () => new Promise(resolve => { finishScan = resolve; });
    aiUsage.checkUpdate = async () => ({supported:false});
    aiUsage.updateSettings = async (next,base) => { submitted=base; return next; };
    boot();
  `, context);
  const edit = vm.runInContext('saveSettings({theme:"dark"}, false)', context);
  await new Promise(setImmediate);
  assert.equal(vm.runInContext("submitted", context), undefined);
  vm.runInContext('read({...dashboard.settings,accentColor:"green"})', context);
  await new Promise(setImmediate);
  assert.equal(vm.runInContext("submitted.accentColor", context), "green");
  assert.equal(vm.runInContext("dashboard.settings.theme", context), "dark");
  vm.runInContext("finishScan(sample)", context);
  await Promise.all([startup, edit]);
});

test("a silent refresh owns a single countdown even when the interval changes mid-scan", async () => {
  const { context } = loadRefreshFixture();
  const background = vm.runInContext(`
    let finishScan;
    const delays = [];
    dashboard.settings.autoRefreshEnabled = true;
    window.setTimeout = (_,delay) => delays.push(delay);
    aiUsage.getStats = () => new Promise(resolve => { finishScan = resolve; });
    refreshStats({force:true, showLoading:false});
  `, context);
  await vm.runInContext('saveSettings({autoRefreshMinutes:7}, false)', context);
  assert.equal(vm.runInContext("delays.length", context), 0);
  vm.runInContext("finishScan(sample)", context);
  await background;
  assert.equal(vm.runInContext("delays.join()", context), "420000");
});

test("disabled providers and partial scan results never restore an obsolete snapshot", async () => {
  const { context } = loadRefreshFixture();
  await vm.runInContext(`
    dashboard.diagnostics = [{provider:"cursor"},{provider:"claude"}];
    saveSettings({enabledProviders:["codex","claude"]}, false);
  `, context);
  assert.equal(vm.runInContext("dashboard.diagnostics.length", context), 1);
  await vm.runInContext(`
    aiUsage.getStats = async () => ({...sample,error:"partial scan"});
    saveSettings({activeProvider:"claude"});
  `, context);
  assert.equal(vm.runInContext("dashboard.stats.error", context), "partial scan");
  assert.equal(vm.runInContext("dashboard.diagnostics.length", context), 0);
});

test("local-only providers report estimates without waiting for an unsupported quota", () => {
  const { context, elements } = loadRefreshFixture();
  for (const provider of ["cursor", "copilot"]) {
    vm.runInContext(`dashboard.settings.activeProvider = "${provider}"; renderStats(sample);`, context);
    assert.match(elements.get("statusHeading").textContent, /本地/);
    assert.equal(elements.get("quotaPanel").hidden, true);
    assert.match(elements.get("chartLegend").children[0].children[1].textContent, /估算/);
    assert.doesNotMatch(elements.get("rateLimitUpdated").textContent, /等待|同步/);
    assert.doesNotMatch(elements.get("threadsTotal").getAttribute("title") || "", /仍保留/);
  }
  vm.runInContext('dashboard.settings.activeProvider="chatgpt"; renderStats({...sample, error:"failed"})', context);
  assert.doesNotMatch(elements.get("statusHeading").textContent, /已经同步/);
  assert.equal(elements.get("quotaPanel").hidden, false);
});

test("insights distinguish zero baselines, missing days and unavailable account data", () => {
  const { context, elements } = loadRenderer();
  vm.runInContext(`
    const zero = Array.from({length:14}, (_, i) => ({date:String(i),tokens:0}));
    renderUsageInsights({dailySeries:zero,accountUsage:{dataThrough:"13"}});
  `, context);
  assert.match(elements.get("insightTrendNote").textContent, /为零/);
  assert.doesNotMatch(elements.get("insightPeakNote").textContent, /本地/);
  vm.runInContext('renderUsageInsights({dailySeries:zero,accountUsage:{dataThrough:null}})', context);
  assert.match(elements.get("insightPeakNote").textContent, /不可用/);
  assert.equal(elements.get("insightActiveDaysValue").textContent, "-");
});

test("a single snapshot in the current quota window cannot produce a forecast", () => {
  const { context } = loadRenderer();
  const result = vm.runInContext(`
    const now = Date.now();
    elements.chartModeButtons = [{dataset:{chartMode:"five-hour"},setAttribute(){}}];
    dashboard.chartMode = "five-hour";
    renderUsageChart({
      rateLimits: {windows:[{id:"primary",windowMinutes:300,usedPercent:10,remainingPercent:90,resetsAt:new Date(now+3600000)}]},
      rateLimitHistory:[{id:"primary",windowMinutes:300,points:[6,1].map(hours => ({timestamp:new Date(now-hours*3600000),usedPercent:5}))}]
    });
    elements.chartLegend.children.length
  `,context);
  assert.equal(result,1);
});

test("keyboard tooltips anchor to bars, missing days split paths and settings edits leave charts intact", async () => {
  const { context, elements } = loadRefreshFixture();
  await vm.runInContext(`
    const draws = [];
    elements.insightSparkline.getContext = () => ({
      clearRect() {}, beginPath() {}, moveTo() {draws.push("start");}, lineTo() {draws.push("line");}, stroke() {}
    });
    aiUsage.getStats = async () => ({
      ...sample,
      accountUsage: {dataThrough: "2026-06-04", missingDates: ["2026-06-03"]},
      dailySeries: [10, 20, 999, 40].map((tokens, i) => ({date:"2026-06-0" + (i + 1), tokens}))
    });
    renderSettings();
    refreshStats();
  `, context);
  const plot = elements.get("dailyChart").children[1];
  const bar = plot.children[3].children[0];
  bar.dispatchEvent({type:"focus", currentTarget:bar});
  const tooltip = elements.get("chartTooltip");
  assert.equal(tooltip.hidden, false);
  assert.match(tooltip.children[1].textContent, /未返回/);
  assert.equal(tooltip.style.left, "10px");
  bar.dispatchEvent({type:"blur"});
  assert.equal(tooltip.hidden, true);
  await vm.runInContext('saveSettings({autoRefreshMinutes:5}, false)', context);
  assert.equal(vm.runInContext('draws.join()', context), "start,line,start");
  assert.equal(elements.get("dailyChart").children[1], plot);
  assert.match(elements.get("activityTitle").textContent, /趋势/);
  assert.match(elements.get("usageInsightsMeta").textContent, /服务端/);
});

test("rolling estimates do not predict exhaustion or claim a fixed reset", () => {
  const { context, elements } = loadRefreshFixture();
  vm.runInContext(`
    dashboard.settings.activeProvider = "claude";
    renderStats({...sample, rateLimits: {planType:"local_estimate", windows:[{
      windowMinutes:300, remainingPercent:35, usedPercent:65, resetsAt:new Date(Date.now()+3600000).toISOString()
    }]}});
  `,context);
  assert.equal(elements.get("rateLimitList").children[0].children[3].dataset.status, "unknown");
  assert.match(elements.get("sidebarPeriodMeta").textContent, /更新/);
  assert.match(elements.get("quotaSourceBadge").textContent, /估算/);
  vm.runInContext('dashboard.settings.language="en"; applyLanguage()', context);
  assert.equal(elements.get("todaySummaryTitle").textContent, "Today’s summary");
  assert.equal(elements.get("threadsTotalMeta").textContent, "Current local records");
});

test("history preview requires explicit actions and clears on blur, navigation and context changes", async () => {
  const { context, elements } = loadRefreshFixture();
  await vm.runInContext(`
    const reads = [];
    aiUsage.readHistoryInventory = async includeLocal => {
      reads.push(includeLocal);
      return {accountSnapshots:1,localDirectories:1,sessions:1,quotaSamples:0,
        accounts:[{days:1,firstDate:"2026-01-01",lastDate:"2026-01-01"}],
        local:includeLocal ? {sessions:1,quotaSamples:0,days:[{date:"2026-01-01",sessions:1,tokens:42}]} : null};
    };
    setView("settings");
    activateSettingsNav("settingsDataSection");
  `, context);
  assert.equal(vm.runInContext("reads.length", context), 0);
  for (const action of [
    'window.listeners.blur()', 'setView("home")', 'applyContextChange({codex:true})', 'applyContextChange({history:true})'
  ]) {
    vm.runInContext('setView("settings")', context);
    elements.get("historyToggle").dispatchEvent({type:"click"});
    await new Promise(setImmediate);
    elements.get("historyLocalToggle").dispatchEvent({type:"click"});
    await new Promise(setImmediate);
    assert.equal(elements.get("historyRows").children[0].children[2].textContent, "42");
    await vm.runInContext(action,context);
    assert.equal(elements.get("historyRows").children.length, 0);
    assert.equal(elements.get("historyPanel").hidden, true);
  }
  assert.equal(vm.runInContext("reads.join()", context), "false,true,false,true,false,true,false,true");
});

test("native hide forgets usage, drops late data and reopens against current settings only once", async () => {
  const { context, elements } = loadRefreshFixture();
  await vm.runInContext(`
    const handlers = {}, scans = [];
    window.__TAURI__ = {event:{listen:async (name, fn) => { handlers[name]=fn; }}};
    aiUsage.checkContext = async () => ({settings:false,codex:false});
    aiUsage.getSettings = async () => ({...dashboard.settings,activeProvider:"claude"});
    aiUsage.getStats = async provider => { scans.push(provider); return {...sample,account:{displayName:"A"}}; };
    listenForContextChanges().then(() => refreshStats());
  `,context);
  assert.equal(elements.get("accountName").textContent, "A");
  const pending = vm.runInContext(`
    let finishOld;
    aiUsage.getStats = () => new Promise(resolve => { finishOld = resolve; });
    refreshStats();
  `,context);
  await vm.runInContext(`
    handlers["dial-main-hidden"]();
    finishOld({...sample,account:{displayName:"Old"}});
    refreshStats();
  `,context);
  await pending;
  assert.equal(vm.runInContext("dashboard.stats",context),null);
  assert.notEqual(elements.get("accountName").textContent, "Old");
  await vm.runInContext(`
    aiUsage.getStats = async provider => {scans.push(provider); return {...sample,account:{displayName:"B"}}};
    handlers["dial-main-restored"]();
  `,context);
  assert.equal(vm.runInContext("scans.join()",context),"codex,claude");
  assert.equal(elements.get("accountName").textContent, "B");
  // Native event delivery can lag behind the WebView focus event.
  await vm.runInContext(`
    handlers["dial-main-hidden"]();
    window.listeners.focus().then(() => handlers["dial-main-restored"]());
  `, context);
  assert.equal(vm.runInContext("scans.join()", context), "codex,claude,claude");
});

test("passive account invalidation clears old content without a new service request", async () => {
  const {context,elements} = loadRefreshFixture();
  await vm.runInContext(`
    let calls=0;
    aiUsage.getStats = async () => { calls++; return {...sample,account:{displayName:"Private"}}; };
    aiUsage.checkContext = async () => ({codex:true});
    refreshStats();
  `,context);
  await vm.runInContext("window.listeners.focus()",context);
  assert.equal(vm.runInContext("dashboard.stats",context),null);
  assert.equal(vm.runInContext("calls",context),1);
  assert.notEqual(elements.get("accountName").textContent,"Private");
  assert.match(elements.get("statusHeading").textContent,/请刷新/);
});

test("history storage confirmation expires on blur, and switching never queries usage", async () => {
  const { context, elements } = loadRefreshFixture();
  await vm.runInContext(`
    const switches = [];
    let reads = 0;
    aiUsage.getStats = () => { reads++; return sample; };
    aiUsage.readHistoryInventory = async () => ({
      accountSnapshots:1, accounts:[], sessions:0, localDirectories:0, quotaSamples:0,
      storage:{mode:"legacy", revision:"opaque", canMigrate:true, canRollback:false, shared:false}
    });
    aiUsage.switchHistoryStorage = async (target, revision) => {
      switches.push([target, revision]);
      await applyContextChange({history:true,codex:true});
    };
    setView("settings");
    activateSettingsNav("settingsDataSection");
  `, context);
  const click = id => elements.get("history" + id).dispatchEvent({ type:"click" });
  for (const interrupted of [true, false]) {
    click("Toggle");
    await new Promise(setImmediate);
    click("Review");
    if (interrupted) vm.runInContext("window.listeners.blur()", context);
    click("Confirm");
    await new Promise(setImmediate);
    assert.equal(vm.runInContext("switches.length", context), interrupted ? 0 : 1);
  }
  // Whether the context event precedes or follows the reply, keep only the
  // acknowledgement and clear all preview data and confirmation controls.
  assert.match(elements.get("historyStatus").textContent, /已切换/);
  await vm.runInContext("applyContextChange({history:true,codex:true})", context);
  assert.match(elements.get("historyStatus").textContent, /已切换/);
  assert.equal(elements.get("historyStorage").hidden, true);
  assert.equal(elements.get("historyContent").hidden, true);
  vm.runInContext("window.listeners.blur()", context);
  assert.equal(elements.get("historyPanel").hidden, true);
  assert.equal(vm.runInContext("switches[0].join()", context), "v2,opaque");
  assert.equal(vm.runInContext("reads", context), 0);
});

test("a stale history revision reports a localized error for stats and rejected scans", async () => {
  const { context, elements } = loadRefreshFixture();
  vm.runInContext('renderStats({...sample,error:"historyChanged"})', context);
  assert.match(elements.get("errorPanel").textContent, /刷新/);
  await vm.runInContext(`
    dashboard.settings.language="en";
    aiUsage.getStats = async () => { throw "historyChanged"; };
    refreshStats();
  `, context);
  assert.match(elements.get("errorPanel").textContent, /refresh/i);
  await vm.runInContext(`
    aiUsage.rebuildStatsCache = async () => { throw new Error("historyChanged"); };
    rebuildCurrentProviderCache();
  `, context);
  assert.match(elements.get("rebuildCacheStatus").textContent, /refresh/i);
});

test("current-account confirmations are one-use and clear before a native chooser or a cleanup event", async () => {
  const { context, elements } = loadRefreshFixture();
  vm.runInContext(`
    const accountCalls = [];
    aiUsage.readHistoryInventory = async () => ({
      accountSnapshots:1, accounts:[], sessions:0, localDirectories:0, quotaSamples:0,
      storage:{mode:"legacy",revision:"inventory",canMigrate:true,canRollback:false,shared:false}
    });
    aiUsage.previewAccountHistory = async (...args) => {
      accountCalls.push(args);
      const exporting = args[0] === "export";
      return {revision: exporting ? "file" : "cleanup", collection:"normal", mode:"legacy",firstDate:"2026-01-01",lastDate:"2026-01-31",
        days:31,affectedDays:exporting ? 31 : 1,remainingDays:exporting ? 31 : 30,
        cutoff:exporting ? null : "2026-01-02",hasLifetime:false,otherSnapshots:0,localSessions:0,quotaSamples:0,
        otherCopy:"none",blocksRollback:false,protectLocal:false,willIsolate:false};
    };
    aiUsage.applyAccountHistory = async (...args) => {
      accountCalls.push(args);
      if (args[0] === "file") window.listeners.blur();
      else await applyContextChange({history:true,codex:true});
      return true;
    };
    setView("settings");
    activateSettingsNav("settingsDataSection");
  `, context);
  const click = id => elements.get("history" + id).dispatchEvent({ type: "click" });
  const review = async action => {
    click("Toggle");
    await new Promise(setImmediate);
    const select = elements.get("historyAccountAction");
    select.value = action;
    select.dispatchEvent({ type:"change" });
    click("AccountPreview");
    await new Promise(setImmediate);
    assert.equal(elements.get("historyAccountConfirm").hidden, false);
    assert.equal(elements.get("historyReview").hidden, true);
  };
  await review("keep30");
  await vm.runInContext("applyContextChange({codex:true})", context);
  click("AccountConfirm");
  assert.equal(elements.get("historyPanel").hidden, true);
  await review("export");
  click("AccountConfirm");
  click("AccountConfirm");
  await new Promise(setImmediate);
  assert.match(elements.get("historyStatus").textContent, /已导出/);
  vm.runInContext("window.listeners.blur()", context);
  await review("keep30");
  click("AccountConfirm");
  await new Promise(setImmediate);
  assert.match(elements.get("historyStatus").textContent, /已清理/);
  assert.equal(elements.get("historyImpactDetails").children.length, 0);
  assert.equal(vm.runInContext("JSON.stringify(accountCalls)", context),
    JSON.stringify([["keep30"], ["export"], ["file"], ["keep30"], ["cleanup"]]));
});

test("Codex paused queries and live-only responses are distinct from sign-in and cache failures", () => {
  const { context, elements } = loadRenderer();
  vm.runInContext(`
    const paused = { accountUsage: { error: "accountPaused", windows: [] }, dailySeries: [] };
    renderCodexAccountUsage(paused);
    renderUsageInsights(paused, 30);
  `, context);
  assert.match(elements.get("codexUsageStatus").textContent, /暂停/);
  assert.match(elements.get("codexDayTokens").getAttribute("title"), /暂停/);
  assert.match(elements.get("insightPeakNote").textContent, /暂停/);
  assert.match(vm.runInContext("buildTokenBars(paused).interpretation", context), /暂停/);
  vm.runInContext('dashboard.settings.language = "en"; renderCodexAccountUsage(paused)', context);
  assert.match(elements.get("codexUsageStatus").getAttribute("title"), /paused/i);
  assert.doesNotMatch(elements.get("codexUsageStatus").textContent, /sign-in/i);
  vm.runInContext('renderCodexAccountUsage({ accountUsage:{liveOnly:true, dataThrough:"2026-01-02"} })', context);
  assert.match(elements.get("codexUsageStatus").textContent, /not saved/i);
});

test("history read failures guide recovery and confirm through native IPC without starting a scan", async () => {
  const { context, elements } = loadRefreshFixture();
  await vm.runInContext(`
    const recoveryCalls = [];
    aiUsage.getStats = async () => { recoveryCalls.push("read"); throw "historyReadFailed"; };
    aiUsage.readHistoryInventory = async () => { throw new Error("private"); };
    aiUsage.diagnoseHistory = async (...args) => {
      recoveryCalls.push(["diagnose", ...args]);
      return { issue:"damagedState", canRecover:true, revision:"one-use", pausedFolders:1, liveFolders:0, protectedFolders:0 };
    };
    aiUsage.recoverHistory = async (...args) => {
      recoveryCalls.push(["recover", ...args]);
      await applyContextChange({history:true,codex:true});
    };
    refreshStats();
  `, context);
  assert.match(elements.get("errorPanel").textContent, /设置.*清单/);
  vm.runInContext('setView("settings"); activateSettingsNav("settingsDataSection")', context);
  const click = id => elements.get("history" + id).dispatchEvent({ type: "click" });
  click("Toggle");
  await new Promise(setImmediate);
  click("Review");
  click("Confirm");
  await new Promise(setImmediate);
  assert.equal(vm.runInContext("recoveryCalls.join('|')", context), "read|diagnose|recover,one-use");
  assert.match(elements.get("historyStatus").textContent, /已恢复/);
  assert.equal(elements.get("historyStorage").hidden, true);
});
