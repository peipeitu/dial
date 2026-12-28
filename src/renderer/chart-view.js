export function createChartView({ document, window, elements, t, formatNumber, localeForLanguage }) {
  function renderChartLegend(items) {
    elements.chartLegend.replaceChildren();
    for (const item of items) {
      const label = document.createElement("span");
      const swatch = document.createElement("i");
      swatch.className = `legend-swatch${item.estimated ? " estimated" : ""}`;
      swatch.setAttribute("aria-hidden", "true");
      label.append(swatch, document.createTextNode(item.label));
      elements.chartLegend.append(label);
    }
  }

  function renderUsageBarChart(config) {
    hideChartTooltip();
    const yAxis = document.createElement("div");
    yAxis.className = "chart-y-axis";
    const plot = document.createElement("div");
    plot.className = "chart-plot";
    plot.style.setProperty("--days", String(Math.max(config.items.length, 1)));
    plot.style.setProperty("--chart-gap", config.items.length > 30 ? "2px" : "7px");

    const gridlines = document.createElement("div");
    gridlines.className = "chart-gridlines";
    for (const fraction of [0, 0.25, 0.5, 0.75, 1]) {
      const axisLabel = document.createElement("span");
      axisLabel.style.setProperty("--axis-position", `${fraction * 100}%`);
      axisLabel.textContent = config.formatAxis(config.maxValue * fraction);
      yAxis.append(axisLabel);

      const line = document.createElement("span");
      line.className = "chart-gridline";
      line.style.bottom = `${fraction * 100}%`;
      gridlines.append(line);
    }
    plot.append(gridlines);

    if (Number.isFinite(config.referenceValue) && config.referenceValue > 0) {
      const reference = document.createElement("div");
      reference.className = "chart-reference-line";
      reference.style.bottom = `${Math.min(100, (config.referenceValue / config.maxValue) * 100)}%`;
      const referenceLabel = document.createElement("span");
      referenceLabel.textContent = config.referenceLabel;
      reference.append(referenceLabel);
      plot.append(reference);
    }

    for (const item of config.items) {
      const column = document.createElement("div");
      column.className = "chart-column";
      const bar = document.createElement("button");
      const numericValue = Math.max(0, Number(item.value) || 0);
      const numericMax = Math.max(1, Number(config.maxValue) || 1);
      const valueRatio = Math.min(1, numericValue / numericMax);
      const fillIntensity = Math.round(8 + valueRatio * 92);
      const borderIntensity = Math.round(32 + valueRatio * 68);
      const estimatedIntensity = Math.round(6 + valueRatio * 34);
      bar.type = "button";
      bar.className = `chart-bar${item.estimated ? " estimated" : ""}${item.missing ? " missing" : ""}`;
      bar.style.height = item.value > 0 ? `${Math.max(2, (item.value / config.maxValue) * 100)}%` : "2px";
      bar.style.setProperty("--bar-intensity", `${fillIntensity}%`);
      bar.style.setProperty("--bar-border-intensity", `${borderIntensity}%`);
      bar.style.setProperty("--bar-estimated-intensity", `${estimatedIntensity}%`);
      bar.setAttribute("aria-label", `${item.label}: ${item.displayValue}, ${item.secondaryValue}`);
      bar.addEventListener("mouseenter", (event) => showUsageChartTooltip(event, item));
      bar.addEventListener("mousemove", (event) => moveChartTooltip(event));
      bar.addEventListener("mouseleave", hideChartTooltip);
      bar.addEventListener("focus", (event) => showUsageChartTooltip(event, item));
      bar.addEventListener("blur", hideChartTooltip);
      column.append(bar);
      if (item.showLabel) {
        const label = document.createElement("span");
        label.className = "chart-x-label";
        label.textContent = item.label;
        column.append(label);
      }
      plot.append(column);
    }

    elements.dailyChart.replaceChildren(yAxis, plot);
  }

  function showUsageChartTooltip(event, item) {
    const date = document.createElement("strong");
    date.textContent = item.label;

    const tokens = document.createElement("span");
    tokens.textContent = item.displayValue;

    const cost = document.createElement("span");
    cost.textContent = item.secondaryValue;

    elements.chartTooltip.replaceChildren(date, tokens, cost);
    elements.chartTooltip.hidden = false;
    moveChartTooltip(event);
  }

  function moveChartTooltip(event) {
    const rect = elements.dailyChart.getBoundingClientRect();
    const target = event.currentTarget;
    const anchor = event.type === "focus" && target ? target.getBoundingClientRect() : event;
    const x = (anchor.clientX ?? anchor.left) - rect.left;
    const y = (anchor.clientY ?? anchor.top) - rect.top;
    elements.chartTooltip.style.left = `${Math.min(rect.width - 150, Math.max(8, x + 10))}px`;
    elements.chartTooltip.style.top = `${Math.max(8, y - 54)}px`;
  }

  function hideChartTooltip() {
    elements.chartTooltip.hidden = true;
    elements.chartTooltip.replaceChildren();
  }

  function renderInsightSparkline(values = []) {
    const canvas = elements.insightSparkline;
    const rect = canvas.getBoundingClientRect();
    const width = Math.max(120, Math.round(rect.width || 180));
    const height = Math.max(24, Math.round(rect.height || 30));
    const scale = Math.max(1, window.devicePixelRatio || 1);
    canvas.width = Math.round(width * scale);
    canvas.height = Math.round(height * scale);
    const context = canvas.getContext("2d");
    context.clearRect(0, 0, canvas.width, canvas.height);

    const points = values.map(value => value == null ? null : Math.max(0, Number(value) || 0));
    const known = points.filter(value => value !== null);
    if (known.length < 2 || !known.some(value => value > 0)) return;

    const max = Math.max(...known, 1);
    const min = Math.min(...known);
    const range = Math.max(1, max - min);
    const inset = 2 * scale;
    context.beginPath();
    points.forEach((value, index) => {
      if (value === null) return;
      const x = inset + (index / (points.length - 1)) * (canvas.width - inset * 2);
      const y = inset + (1 - (value - min) / range) * (canvas.height - inset * 2);
      if (index === 0 || points[index - 1] === null) context.moveTo(x, y);
      else context.lineTo(x, y);
    });
    context.lineWidth = 1.75 * scale;
    context.lineCap = "round";
    context.lineJoin = "round";
    context.strokeStyle = window.getComputedStyle(document.body).getPropertyValue("--bar-mid").trim() || "#85c1e9";
    context.stroke();
  }

  function renderWorkspaceTokenShare(shares, account) {
    elements.workspaceShareTitle.textContent = t("workspaceShareTitle");
    elements.workspaceShareScope.textContent = t(account ? "localWorkspaceScope" : "workspaceShareScope");
    elements.workspaceShareScope.setAttribute("title", t("insightWorkspaceHint"));
    const pie = elements.workspaceSharePie;
    const tooltip = elements.workspaceShareTooltip;
    pie.replaceChildren();
    tooltip.hidden = true;
    tooltip.textContent = "";
    if (!shares.length) {
      pie.textContent = t("insightNoData");
      return;
    }
    const svgNode = (tag, attributes = {}) => {
      const node = document.createElementNS("http://www.w3.org/2000/svg", tag);
      for (const [name, value] of Object.entries(attributes)) node.setAttribute(name, String(value));
      return node;
    };
    const svg = svgNode("svg", { viewBox: "0 0 480 180", role: "group", "aria-label": t("workspaceShareTitle") });
    const cx = 240, cy = 90, radius = 66;
    let angle = -Math.PI / 2;
    const labels = [];
    const point = (a, r = radius) => [cx + Math.cos(a) * r, cy + Math.sin(a) * r];
    const percentFormat = new Intl.NumberFormat(localeForLanguage(), { maximumFractionDigits: 1 });
    shares.forEach((item, index) => {
      const sweep = item.percent / 100 * Math.PI * 2;
      const end = angle + sweep;
      const mid = angle + sweep / 2;
      const startPoint = point(angle), endPoint = point(end);
      const percent = item.percent < 0.1 ? "<0.1" : percentFormat.format(item.percent);
      const description = `${item.name}\n${formatNumber(item.value)} token · ${percent}%`;
      const face = svgNode("path", {
        d: item.percent >= 100
          ? `M ${cx} ${cy - radius} A ${radius} ${radius} 0 1 1 ${cx} ${cy + radius} A ${radius} ${radius} 0 1 1 ${cx} ${cy - radius} Z`
          : `M ${cx} ${cy} L ${startPoint.join(" ")} A ${radius} ${radius} 0 ${sweep > Math.PI ? 1 : 0} 1 ${endPoint.join(" ")} Z`,
        fill: item.color, class: "workspace-pie-face"
      });
      const path = svgNode("g", { class: "workspace-pie-slice", tabindex: "0", role: "img", "aria-label": description });
      path.style.setProperty("--slice-x", `${Math.cos(mid) * 10}px`);
      path.style.setProperty("--slice-y", `${Math.sin(mid) * 6 - 14}px`);
      const side = svgNode("g", { class: "workspace-pie-side", "aria-hidden": "true" });
      // Stacked copies form an extruded side wall beneath the lifted face.
      for (let depth = 10; depth >= 1; depth -= 1) {
        side.append(svgNode("path", { d: face.getAttribute("d"), fill: item.color, transform: `translate(0 ${depth})` }));
      }
      path.append(side, face);
      const show = () => { tooltip.textContent = description; tooltip.hidden = false; };
      const hide = () => { tooltip.hidden = true; };
      path.addEventListener("mouseenter", show);
      path.addEventListener("mouseleave", hide);
      path.addEventListener("focus", show);
      path.addEventListener("blur", hide);
      svg.append(path);
      if (index < 3 && !item.other) {
        labels.push({ name: item.name, anchor: point(mid, radius + 5), right: Math.cos(mid) >= 0 });
      }
      angle = end;
    });
    for (const right of [false, true]) {
      let lastY = 12;
      for (const label of labels.filter(item => item.right === right).sort((a, b) => a.anchor[1] - b.anchor[1])) {
        const y = Math.min(166, Math.max(lastY + 18, label.anchor[1]));
        lastY = y;
        const x = right ? 329 : 151;
        svg.append(svgNode("polyline", { points: `${label.anchor.join(",")} ${right ? 320 : 160},${y} ${x},${y}`, class: "workspace-pie-leader" }));
        const text = svgNode("text", { x: right ? x + 5 : x - 5, y, "text-anchor": right ? "start" : "end", "dominant-baseline": "middle", class: "workspace-pie-label" });
        text.textContent = label.name;
        svg.append(text);
      }
    }
    pie.append(svg);
  }

  return { renderChartLegend, renderUsageBarChart, hideChartTooltip, renderInsightSparkline, renderWorkspaceTokenShare };
}
