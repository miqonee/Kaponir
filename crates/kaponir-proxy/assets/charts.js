"use strict";

// Shared chart primitives. Only geometry comes from data. Series colours and
// line styles live in the theme, including when the theme changes mid-session.
const Charts = (() => {
  const percent = (fraction) => (fraction * 100) + "%";

  function scale(max, count = 4, integer = false) {
    const raw = max / count;
    const unit = 10 ** Math.floor(Math.log10(raw));
    const step = Math.max(integer ? 1 : 0, [1, 2, 2.5, 5, 10].map(n => n * unit)
      .find(n => n >= raw && (!integer || Number.isInteger(n))) || 1);
    const steps = Math.ceil(max / step);
    return { top: steps * step, steps };
  }

  function axis({ top, steps }, format) {
    // The grid and axis share the same tick positions, even when there is
    // only one request and the scale has just two ticks.
    return h("div", { class: "chart-axis", "aria-hidden": "true" },
      ...Array.from({ length: steps + 1 }, (_, i) =>
        h("span", { style: "--tick:" + percent(i / steps) }, format(top * (steps - i) / steps))));
  }

  function tickLabel(group, byDay) {
    return time(group.start * HOUR_MS, byDay
      ? { day: "numeric", month: "short" }
      : { hour: "2-digit", minute: "2-digit" });
  }

  function track(ratio, series) {
    return h("div", { class: "chart-track", "aria-hidden": "true", dataset: { series } },
      h("span", { style: "--share:" + percent(ratio) }));
  }

  function hasTrend(values) {
    return values.filter(v => v !== null).length >= 3 &&
      values.some((v, i) => v !== null && values[i + 1] != null);
  }

  function svg(name, attrs) {
    const node = document.createElementNS("http://www.w3.org/2000/svg", name);
    for (const [key, value] of Object.entries(attrs)) node.setAttribute(key, value);
    return node;
  }

  // Monotone cubic interpolation on equally spaced intervals. Each control
  // point is one third of the harmonic-mean slope away from the sample.
  // Horizontal tangents at extrema and gaps prevent overshoot.
  function offset(value, i, values) {
    if (value == null || values[i - 1] == null || values[i + 1] == null) return 0;
    const a = value - values[i - 1], b = values[i + 1] - value;
    return a * b > 0 ? (2 * a * b) / (3 * (a + b)) : 0;
  }

  function curve(values, offsets, top) {
    const step = 400 / Math.max(1, values.length - 1);
    const y = value => 100 * (1 - value / top);
    let path = "";
    for (const [i, value] of values.entries()) {
      if (value == null) continue;
      const x = i * step;
      if (values[i - 1] == null) {
        // Preserve gaps, including isolated samples between two gaps.
        path += values[i + 1] == null ? `M${x - 2},${y(value)}h4` : `M${x},${y(value)}`;
      } else {
        path += `C${x - 2 * step / 3},${y(values[i - 1] + offsets[i - 1])} ` +
          `${x - step / 3},${y(value - offsets[i])} ${x},${y(value)}`;
      }
    }
    return path;
  }

  function linePlot(series, top) {
    const plot = svg("svg", { viewBox: "0 0 400 100", preserveAspectRatio: "none", "aria-hidden": "true" });
    const lines = Object.entries(series).map(([key, values]) => ({ key, values, offsets: values.map(offset) }));
    // Keep paired curves ordered even where p50 meets p95 or every request
    // fails. Ordered Bézier controls guarantee ordered values between samples.
    if (lines.length === 2) {
      const [a, b] = lines;
      for (const [i, value] of a.values.entries()) {
        if (value == null || b.values[i] == null) continue;
        const gap = Math.abs(value - b.values[i]);
        const delta = Math.abs(a.offsets[i] - b.offsets[i]);
        if (delta > gap) {
          a.offsets[i] *= gap / delta;
          b.offsets[i] *= gap / delta;
        }
      }
    }
    for (const { key, values, offsets } of lines) {
      const d = curve(values, offsets, top);
      if (!d) continue;
      if (key === "activity") {
        const gradient = svg("linearGradient", { id: "traffic-gradient", x2: "0", y2: "1" });
        gradient.append(svg("stop", { offset: "0", "stop-opacity": ".24" }),
          svg("stop", { offset: "1", "stop-opacity": ".02" }));
        plot.append(gradient, svg("path", { class: "traffic-area", d: d + "L400,100H0Z" }));
      }
      plot.append(svg("path", { d, "data-series": key }));
    }
    return plot;
  }

  function trend(groups, series, range, format, label) {
    const plot = linePlot(series, range.top);
    const last = groups.length - 1, byDay = groups.length < 24;
    const labels = h("div", { class: "trend-labels", "aria-hidden": "true" },
      ...[0, Math.round(last / 2), last].map(i =>
        h("span", { style: "--tick:" + percent(i / last) }, tickLabel(groups[i], byDay))));
    const cursor = h("div", { class: "trend-cursor", "aria-hidden": "true" });
    const readout = h("div", { class: "trend-readout", "aria-hidden": "true" });
    const id = "trend-" + Object.keys(series)[0];
    const previous = document.getElementById(id);
    const slider = h("input", {
      id, type: "range", class: "trend-slider", "aria-label": label, min: 0, max: last,
      value: previous?.matches(":focus, :hover") && previous.max === String(last) ? previous.value : last,
      oninput: () => inspect(slider.valueAsNumber),
      onpointermove: event => {
        if (event.pointerType !== "mouse" || event.buttons) return;
        const rect = slider.getBoundingClientRect();
        inspect(Math.round(last * (event.clientX - rect.left) / rect.width));
      },
    });
    function inspect(i) {
      slider.value = i;
      const values = Object.entries(series).map(([key, samples]) =>
        (key === "cache" ? "" : key + " ") + format(samples[i]));
      cursor.style.setProperty("--tick", percent(i / last));
      slider.setAttribute("aria-valuetext", [intervalLabel(groups[i]), ...values].join(" · "));
      readout.textContent = [tickLabel(groups[i], byDay), ...values].join(" · ");
    }
    inspect(slider.valueAsNumber);
    return h("div", { class: "trend" }, axis(range, format),
      h("div", { class: "trend-plot", style: "--steps:" + range.steps }, plot, slider, cursor, labels, readout));
  }

  function traffic(groups, byDay, filterAttrs, describe, view) {
    const range = scale(Math.max(1, ...groups.map(b => b.requests)), 4, true);
    const bars = h("div", {
      class: "chart-bars", role: "toolbar", "aria-label": tr("График реальных запросов"),
      style: "--steps:" + range.steps,
    });
    const labels = h("div", { class: "chart-labels", "aria-hidden": "true" });
    // Anchor the scrolling viewport at the newest hour, also after a resize.
    // The axis, buttons and keyboard navigation stay in chronological order.
    const columns = h("div", { class: "chart-columns", dir: "ltr", style: "--columns:" + groups.length });
    if (view === "line") {
      // Keep a shared zero baseline clear outside error intervals.
      columns.append(linePlot({
        activity: groups.map(group => group.requests),
        errors: groups.map((group, i) => group.errors || groups[i - 1]?.errors || groups[i + 1]?.errors
          ? group.errors : null),
      }, range.top));
    }
    columns.append(bars, labels);
    const timeline = h("div", { class: "chart-timeline", dir: "rtl", onscroll: syncNavigation }, columns);
    const step = byDay || matchMedia("(pointer: coarse)").matches ? 2 : 4;
    for (const [i, group] of groups.entries()) {
      const label = [intervalLabel(group), tr("Ошибок: {{0}}", [number(group.errors)]),
        tr("Запросов: {{0}}", [number(group.requests)])].join(" · ");
      const bar = h("button", {
        ...filterAttrs(group, "bar"), class: "chart-bar", tabindex: -1,
        "aria-label": label, "aria-describedby": "traffic-chart-description",
        onmouseenter: () => describe(i),
        onfocus: () => {
          bars.querySelector('[tabindex="0"]').tabIndex = -1;
          bar.tabIndex = 0;
          describe(i);
        },
        onmouseleave: () => { if (!bar.matches(":focus-visible")) describe(null); },
        onblur: () => { if (!bar.matches(":hover")) describe(null); },
      }, h("span", {
        class: "chart-bar-fill", "aria-hidden": "true",
        style: "--height:" + percent(group.requests / range.top),
      }, group.errors ? h("span", { class: "chart-errors", style: "--height:" + percent(group.errors / group.requests) }) : null));
      bars.append(bar);
      if (i === groups.length - 1 || (i % step === 0 && i < groups.length - 2))
        labels.append(h("span", { style: "grid-column:" + (i + 1) }, tickLabel(group, byDay)));
    }
    // A single tab stop keeps the rest of the dashboard reachable in one Tab.
    (bars.querySelector('[aria-pressed="true"]') || bars.lastElementChild).tabIndex = 0;
    bars.addEventListener("keydown", event => {
      const buttons = bars.children;
      const next = { ArrowLeft: event.target.previousElementSibling, ArrowRight: event.target.nextElementSibling,
        Home: buttons[0], End: buttons[buttons.length - 1] }[event.key];
      if (next) {
        event.preventDefault();
        next.focus();
      }
    });
    return h("div", { class: "chart-plot" }, axis(range, number), timeline);
  }

  function syncNavigation() {
    const timeline = document.querySelector(".chart-timeline");
    const tools = document.getElementById("traffic-scroll");
    const range = timeline ? timeline.scrollWidth - timeline.clientWidth : 0;
    tools.hidden = range <= 0;
    if (timeline) {
      const bounds = timeline.getBoundingClientRect();
      // Partially clipped ticks can look like a different time (18:00 → 8:00).
      for (const tick of timeline.querySelectorAll(".chart-labels span")) {
        const rect = tick.getBoundingClientRect();
        tick.style.visibility = rect.left < bounds.left - 1 || rect.right > bounds.right + 1 ? "hidden" : "";
      }
    }
    if (tools.hidden) return;
    tools.firstElementChild.disabled = -timeline.scrollLeft >= range - 1;
    tools.lastElementChild.disabled = timeline.scrollLeft >= -1;
  }

  function setupNavigation() {
    const tools = document.getElementById("traffic-scroll");
    tools.addEventListener("click", event => {
      const button = event.target.closest("button");
      const timeline = document.querySelector(".chart-timeline");
      if (button && timeline) timeline.scrollBy((button === tools.firstElementChild ? -1 : 1) * timeline.clientWidth * .85, 0);
    });
    new ResizeObserver(syncNavigation).observe(document.getElementById("traffic-chart"));
  }

  return { scale, track, hasTrend, trend, traffic, setupNavigation, syncNavigation };
})();
