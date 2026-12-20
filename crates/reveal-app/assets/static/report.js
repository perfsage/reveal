(function () {
  "use strict";

  var RV = window.RV;
  var $ = RV.$, $$ = RV.$$, esc = RV.esc;
  var rootEl = $("#report-root");
  if (!rootEl || !window.echarts) return;

  var report = JSON.parse($("#report-data").textContent);
  var id = report.id;
  var SECTION_TITLES = {
    response: "Response time",
    load: "Throughput & load",
    errors: "Errors",
    distribution: "Distribution & tails",
    saturation: "Saturation & correlation",
    breakdown: "Latency breakdown",
    slo: "SLO & quality",
  };
  var SECTION_ORDER = ["response", "load", "errors", "distribution", "saturation", "breakdown", "slo"];
  var WIDE = { "fig-rt-time": 1, "fig-rt-scatter": 1, "fig-multiples": 1, "fig-slowest": 1, "fig-percentile-fan": 1 };

  var S = {
    analysis: null,
    catalog: [],
    labels: [],
    from: null,
    to: null,
    labelSel: null, // null = all labels, else a Set of names
    sig: "",
    cards: {}, // chart id -> {el, body, inst, key, payload, visible}
  };

  // ---- formatting ----------------------------------------------------------
  function ms(v) {
    if (v == null || isNaN(v)) return "–";
    if (v >= 10000) return (v / 1000).toFixed(1) + " s";
    if (v >= 1000) return (v / 1000).toFixed(2) + " s";
    return Math.round(v) + " ms";
  }
  function num(v, d) { return v == null ? "–" : Number(v).toLocaleString(undefined, { maximumFractionDigits: d == null ? 0 : d }); }
  function ts(t) { return new Date(t).toISOString().replace("T", " ").slice(0, 19) + " UTC"; }
  function dur(s) {
    s = Math.round(s);
    if (s < 60) return s + "s";
    if (s < 3600) return Math.floor(s / 60) + "m " + String(s % 60).padStart(2, "0") + "s";
    return Math.floor(s / 3600) + "h " + String(Math.floor((s % 3600) / 60)).padStart(2, "0") + "m";
  }

  // ---- URL state -----------------------------------------------------------
  (function readUrl() {
    var p = new URLSearchParams(location.search);
    if (p.get("from") && p.get("to")) { S.from = Number(p.get("from")); S.to = Number(p.get("to")); }
    var l = p.getAll("label");
    if (l.length) S.labelSel = new Set(l);
  })();
  function writeUrl() {
    var p = new URLSearchParams();
    if (S.from != null) { p.set("from", S.from); p.set("to", S.to); }
    if (S.labelSel) S.labelSel.forEach(function (l) { p.append("label", l); });
    var q = p.toString();
    history.replaceState(null, "", location.pathname + (q ? "?" + q : "") + location.hash);
  }
  function chartParams(width) {
    var p = new URLSearchParams();
    if (S.from != null) { p.set("from", Math.round(S.from)); p.set("to", Math.round(S.to)); }
    if (S.labelSel) S.labelSel.forEach(function (l) { p.append("label", l); });
    if (width) p.set("max_points", String(Math.min(4000, Math.max(300, Math.round(width * 1.5)))));
    return p;
  }
  function signature() {
    var p = chartParams(0);
    return p.toString();
  }

  // ---- theme & option styling ----------------------------------------------
  function dark() { return document.documentElement.getAttribute("data-theme") === "dark"; }
  function colors() {
    return dark()
      ? { text: "#c9d4e8", axis: "#3a4a68", split: "#22314d", tip: "#0c1524", tipBorder: "#3a4a68", surface: "#14213a" }
      : { text: "#344054", axis: "#cbd2dc", split: "#eceff4", tip: "#ffffff", tipBorder: "#e4ddcc", surface: "#ffffff" };
  }
  function fill(target, defaults) {
    // Defaults fill gaps only; anything the server set wins.
    var out = Array.isArray(target) ? target.slice() : Object.assign({}, target);
    Object.keys(defaults).forEach(function (k) {
      var d = defaults[k], t = out[k];
      if (t === undefined) out[k] = d;
      else if (d && typeof d === "object" && !Array.isArray(d) && t && typeof t === "object" && !Array.isArray(t)) out[k] = fill(t, d);
    });
    return out;
  }
  function styleOption(opt) {
    var c = colors();
    var o = Object.assign({}, opt);
    delete o.multi;
    o.backgroundColor = "transparent";
    o.animation = false;
    o.useUTC = true;
    o.textStyle = fill(o.textStyle || {}, { color: c.text });
    var axisDefaults = {
      axisLine: { lineStyle: { color: c.axis } },
      axisTick: { lineStyle: { color: c.axis } },
      axisLabel: { color: c.text },
      nameTextStyle: { color: c.text },
      splitLine: { lineStyle: { color: c.split } },
    };
    ["xAxis", "yAxis"].forEach(function (k) {
      if (o[k] === undefined) return;
      var list = Array.isArray(o[k]) ? o[k] : [o[k]];
      var styled = list.map(function (a) {
        var d = Object.assign({}, axisDefaults);
        if (a.type === "category") d.splitLine = { show: false };
        return fill(a, d);
      });
      o[k] = Array.isArray(o[k]) ? styled : styled[0];
    });
    var hasVM = !!o.visualMap;
    if (!o.grid) {
      var top = o.legend ? 44 : 20;
      o.grid = { left: 12, right: 24, top: top, bottom: hasVM ? 70 : 12, containLabel: true };
    }
    if (o.legend) {
      var lg = fill(o.legend, { type: "scroll", top: 0, textStyle: { color: c.text }, pageTextStyle: { color: c.text }, pageIconColor: c.text, pageIconInactiveColor: c.axis });
      o.legend = lg;
    }
    if (o.visualMap) {
      o.visualMap = fill(o.visualMap, { textStyle: { color: c.text } });
    }
    var series = [].concat(o.series || []);
    var timeAxis = o.xAxis && (Array.isArray(o.xAxis) ? o.xAxis[0] : o.xAxis).type === "time";
    var lineLike = series.length > 0 && series.every(function (s) { return s.type === "line" || s.type === "bar"; });
    o.tooltip = fill(o.tooltip || {}, {
      trigger: timeAxis && lineLike && !o.multi ? "axis" : "item",
      confine: true,
      backgroundColor: c.tip,
      borderColor: c.tipBorder,
      textStyle: { color: c.text },
    });
    o.series = series.map(function (s) {
      if (s.type === "gauge") {
        return fill(s, { axisLabel: { color: c.text }, title: { color: c.text }, detail: { color: c.text }, splitLine: { lineStyle: { color: c.axis } }, axisTick: { lineStyle: { color: c.axis } } });
      }
      if (s.type === "sunburst") return fill(s, { label: { color: c.text } });
      return s;
    });
    return o;
  }

  // ---- chart cards -----------------------------------------------------------
  function tableHtml(t) {
    var num = {};
    (t.numeric || []).forEach(function (i) { num[i] = 1; });
    var head = t.columns.map(function (c, i) { return "<th" + (num[i] ? ' class="num"' : "") + ">" + esc(c) + "</th>"; }).join("");
    var rows = t.rows.map(function (r) {
      return "<tr>" + r.map(function (v, i) { return "<td" + (num[i] ? ' class="num"' : "") + ">" + esc(num[i] ? Number(v).toLocaleString() : v) + "</td>"; }).join("") + "</tr>";
    }).join("");
    return '<div class="mini-table-wrap"><table class="data-table"><thead><tr>' + head + "</tr></thead><tbody>" + rows + "</tbody></table></div>";
  }
  function flagsHtml(p) {
    var f = [];
    if (p.label_filter_applied) f.push('<span class="flag">label filter</span>');
    if (p.range_applied) f.push('<span class="flag">time range</span>');
    return f.join("");
  }
  function render(card, p) {
    var c = S.cards[card];
    c.payload = p;
    $(".chart-flags", c.el).innerHTML = flagsHtml(p);
    var body = c.body;
    if (p.status !== "ok") {
      if (c.inst) { c.inst.dispose(); c.inst = null; }
      body.style.height = "auto";
      body.innerHTML = '<div class="chart-note">' + esc(p.note || (p.status === "empty" ? "No data for this selection." : "Not available.")) + "</div>";
      return;
    }
    if (p.kind === "table") {
      if (c.inst) { c.inst.dispose(); c.inst = null; }
      body.style.height = "auto";
      body.innerHTML = tableHtml(p.table);
      return;
    }
    if (!c.inst) {
      body.innerHTML = "";
      c.inst = echarts.init(body, null, { renderer: "canvas" });
      new ResizeObserver(function () { if (c.inst) c.inst.resize(); }).observe(body);
    }
    body.style.height = p.height + "px";
    c.inst.setOption(styleOption(p.option), true);
    c.inst.resize();
    if (p.note) {
      var n = $(".chart-note-inline", c.el);
      if (n) n.textContent = p.note;
    }
  }
  function ensure(cid) {
    var c = S.cards[cid];
    if (!c || c.key === S.sig || c.loading === S.sig) return;
    c.loading = S.sig;
    var sig = S.sig;
    if (c.abort) c.abort.abort();
    c.abort = new AbortController();
    if (!c.inst) c.body.innerHTML = '<div class="skeleton" style="height:260px"></div>';
    var url = "/api/reports/" + id + "/charts/" + cid + "?" + chartParams(c.el.clientWidth).toString();
    fetch(url, { signal: c.abort.signal })
      .then(function (r) { return r.json().then(function (b) { if (!r.ok) throw new Error(b && b.detail ? b.detail : r.statusText); return b; }); })
      .then(function (p) {
        if (sig !== S.sig) return;
        c.key = sig;
        c.loading = null;
        render(cid, p);
      })
      .catch(function (e) {
        if (e.name === "AbortError") return;
        c.loading = null;
        if (c.inst) { c.inst.dispose(); c.inst = null; }
        c.body.style.height = "auto";
        c.body.innerHTML = '<div class="chart-note">Could not load this chart: ' + esc(e.message) + ' <button type="button" class="btn btn-ghost btn-sm" data-retry="' + cid + '">Retry</button></div>';
      });
  }
  function refreshVisible() {
    S.sig = signature();
    Object.keys(S.cards).forEach(function (cid) { if (S.cards[cid].visible) ensure(cid); });
  }

  function buildCard(entry) {
    var el = document.createElement("article");
    el.className = "card chart-card" + (WIDE[entry.id] ? " wide" : "");
    el.id = entry.id;
    el.innerHTML =
      '<div class="chart-tools"><button type="button" data-tool="png" title="Download PNG" aria-label="Download PNG">⤓</button>' +
      '<button type="button" data-tool="full" title="Full screen" aria-label="Full screen">⤢</button></div>' +
      "<h3>" + esc(entry.title) + "</h3>" +
      '<p class="blurb">' + esc(entry.blurb) + "</p>" +
      '<div class="chart-flags"></div><div class="chart-body" style="min-height:120px"></div>' +
      '<p class="muted small chart-note-inline"></p>';
    S.cards[entry.id] = { el: el, body: $(".chart-body", el), inst: null, key: null, loading: null, visible: false, payload: null };
    return el;
  }

  function buildSections() {
    var host = $("#sections");
    var bySection = {}, unavailable = [];
    S.catalog.forEach(function (e) {
      if (!e.available) { unavailable.push(e); return; }
      (bySection[e.section] = bySection[e.section] || []).push(e);
    });
    var nav = [{ id: "summary", title: "Summary" }];
    var io = new IntersectionObserver(function (entries) {
      entries.forEach(function (en) {
        var c = S.cards[en.target.id];
        if (!c) return;
        c.visible = en.isIntersecting;
        if (en.isIntersecting) ensure(en.target.id);
      });
    }, { rootMargin: "500px 0px" });
    SECTION_ORDER.forEach(function (sec) {
      var items = bySection[sec];
      if (!items) return;
      var s = document.createElement("section");
      s.className = "report-section";
      s.id = "section-" + sec;
      s.innerHTML = '<div class="section-head"><h2>' + esc(SECTION_TITLES[sec] || sec) + '</h2></div><div class="chart-grid"></div>';
      var grid = $(".chart-grid", s);
      items.forEach(function (e) { var el = buildCard(e); grid.appendChild(el); io.observe(el); });
      host.appendChild(s);
      nav.push({ id: s.id, title: SECTION_TITLES[sec] || sec });
    });
    if (unavailable.length) {
      var d = document.createElement("details");
      d.className = "card";
      d.innerHTML = "<summary><strong>" + unavailable.length + " chart" + (unavailable.length > 1 ? "s are" : " is") + " not available for this source</strong></summary>" +
        '<ul class="muted small">' + unavailable.map(function (e) { return "<li><b>" + esc(e.title) + "</b> — " + esc(e.reason || "") + "</li>"; }).join("") + "</ul>";
      host.appendChild(d);
    }
    $("#section-nav").innerHTML = nav.map(function (n) { return '<a href="#' + n.id + '" data-sec="' + n.id + '">' + esc(n.title) + "</a>"; }).join("");
    var secs = $$("#summary, #sections .report-section");
    var spy = new IntersectionObserver(function (entries) {
      entries.forEach(function (en) {
        if (!en.isIntersecting) return;
        $$("#section-nav a").forEach(function (a) { a.classList.toggle("active", a.dataset.sec === en.target.id); });
      });
    }, { rootMargin: "-30% 0px -60% 0px" });
    secs.forEach(function (s) { spy.observe(s); });
  }

  // ---- verdict, KPIs, findings, SLO ------------------------------------------
  function renderAnalysis() {
    var a = S.analysis, o = a.overall, cfg = a.config;
    var bad = a.slo.filter(function (r) { return !r.overall_compliant; });
    var parts = [];
    if (o.p90 > cfg.p90_ms) parts.push("p90 " + ms(o.p90) + " exceeds " + ms(cfg.p90_ms));
    if (o.p99 > cfg.p99_ms) parts.push("p99 " + ms(o.p99) + " exceeds " + ms(cfg.p99_ms));
    if (o.error_rate_pct > cfg.error_rate_pct) parts.push("error rate " + o.error_rate_pct.toFixed(2) + "% exceeds " + cfg.error_rate_pct + "%");
    if (bad.length) {
      var worst = bad.slice().sort(function (x, y) { return y.p99_ms - x.p99_ms; })[0];
      parts.push(bad.length + " of " + a.slo.length + " labels out of SLO (worst p99: " + worst.label + ", " + ms(worst.p99_ms) + ")");
    }
    var crit = a.recommendations.filter(function (r) { return r.severity === "critical"; }).length;
    var warn = a.recommendations.filter(function (r) { return r.severity === "warning"; }).length;
    var title = { pass: "All service-level objectives met", warn: "Objectives met, with warnings", fail: "Service-level objectives breached" }[a.verdict];
    var detail = parts.length ? parts.join(" · ") : (crit + warn ? crit + " critical and " + warn + " warning finding" + (crit + warn > 1 ? "s" : "") + " below" : "No findings.");
    if (a.verdict === "warn" && parts.length === 0 && crit + warn === 0) detail = "Review the findings below.";
    var v = $("#verdict");
    v.className = "verdict verdict-" + a.verdict;
    v.innerHTML = '<span class="verdict-pill">' + a.verdict.toUpperCase() + '</span><div class="verdict-main"><div class="verdict-title">' + esc(title) +
      '</div><p class="verdict-detail">' + esc(detail) + "</p></div>" +
      '<div class="muted small" style="text-align:right">p90 ≤ ' + ms(cfg.p90_ms) + "<br>p99 ≤ " + ms(cfg.p99_ms) + "<br>errors ≤ " + cfg.error_rate_pct + "%</div>";

    var tot = a.slo.reduce(function (s, r) { return s + r.samples; }, 0);
    var apdex = tot ? a.slo.reduce(function (s, r) { return s + r.apdex_score * r.samples; }, 0) / tot : null;
    function kpi(label, value, unit, cls, sub) {
      return '<div class="kpi ' + (cls || "") + '"><span class="kpi-label">' + label + '</span><span class="kpi-value">' + value + (unit ? '<span class="kpi-unit">' + unit + "</span>" : "") + "</span>" + (sub ? '<span class="kpi-sub">' + sub + "</span>" : "") + "</div>";
    }
    $("#kpis").innerHTML =
      kpi("p50", num(o.p50), "ms", "") +
      kpi("p90", num(o.p90), "ms", o.p90 > cfg.p90_ms ? "bad" : "ok", "target " + num(cfg.p90_ms) + " ms") +
      kpi("p99", num(o.p99), "ms", o.p99 > cfg.p99_ms ? "bad" : "ok", "target " + num(cfg.p99_ms) + " ms") +
      kpi("Error rate", o.error_rate_pct.toFixed(2), "%", o.error_rate_pct > cfg.error_rate_pct ? "bad" : "ok", "target " + cfg.error_rate_pct + "%") +
      kpi("Throughput", num(o.throughput_rps, 1), "req/s", "") +
      kpi("Apdex", apdex == null ? "–" : apdex.toFixed(2), "", apdex != null && apdex < 0.7 ? "bad" : apdex != null && apdex < 0.85 ? "warn" : "ok", "T = " + cfg.apdex_t + " s") +
      kpi("Samples", num(o.rows), "", "", dur(o.duration_s));

    var recs = a.recommendations.slice().sort(function (x, y) { return { critical: 0, warning: 1, info: 2 }[x.severity] - { critical: 0, warning: 1, info: 2 }[y.severity]; });
    var recsEl = $("#recs");
    if (!recs.length) recsEl.innerHTML = '<p class="muted">No findings — nothing stood out.</p>';
    else {
      var shown = recs.slice(0, 8);
      recsEl.innerHTML = shown.map(function (r) { return '<div class="rec rec-' + r.severity + '"><b>' + r.severity + "</b>" + esc(r.message) + "</div>"; }).join("") +
        (recs.length > 8 ? '<details><summary class="muted small">' + (recs.length - 8) + " more</summary>" + recs.slice(8).map(function (r) { return '<div class="rec rec-' + r.severity + '"><b>' + r.severity + "</b>" + esc(r.message) + "</div>"; }).join("") + "</details>" : "");
    }

    var form = $("#slo-form");
    ["p90_ms", "p99_ms", "error_rate_pct", "apdex_t"].forEach(function (k) { form.elements[k].value = cfg[k]; });
    var rows = a.slo.slice().sort(function (x, y) { return (x.overall_compliant - y.overall_compliant) || (y.p99_ms - x.p99_ms); }).slice(0, 60);
    $("#slo-table").innerHTML = '<table><thead><tr><th>Label</th><th>p90</th><th>p99</th><th>Err %</th><th>Apdex</th><th></th></tr></thead><tbody>' +
      rows.map(function (r) {
        return "<tr><td title=\"" + esc(r.label) + '">' + esc(r.label) + "</td><td class=\"" + (r.p90_compliant ? "" : "fail") + '">' + num(r.p90_ms) + "</td><td class=\"" + (r.p99_compliant ? "" : "fail") + '">' + num(r.p99_ms) +
          "</td><td class=\"" + (r.error_rate_compliant ? "" : "fail") + '">' + r.error_rate_pct.toFixed(2) + "</td><td>" + r.apdex_score.toFixed(2) + "</td><td class=\"" + (r.overall_compliant ? "pass" : "fail") + '">' + (r.overall_compliant ? "✓" : "✗") + "</td></tr>";
      }).join("") + "</tbody></table>";
  }
  function loadAnalysis() {
    return RV.api("/api/reports/" + id + "/analysis").then(function (a) { S.analysis = a; renderAnalysis(); });
  }
  function resetAllCharts() {
    Object.keys(S.cards).forEach(function (k) { S.cards[k].key = null; S.cards[k].loading = null; });
    refreshVisible();
  }
  $("#slo-form").addEventListener("submit", function (e) {
    e.preventDefault();
    var f = e.target, body = {};
    ["p90_ms", "p99_ms", "error_rate_pct", "apdex_t"].forEach(function (k) { body[k] = Number(f.elements[k].value); });
    RV.api("/api/reports/" + id, { method: "PATCH", headers: { "Content-Type": "application/json" }, body: JSON.stringify({ slo: body }) })
      .then(loadAnalysis).then(resetAllCharts).then(function () { RV.toast("SLO targets applied to this report."); })
      .catch(function (err) { RV.toast(err.message, "error"); });
  });
  $("#slo-reset").addEventListener("click", function () {
    RV.api("/api/reports/" + id, { method: "PATCH", headers: { "Content-Type": "application/json" }, body: JSON.stringify({ slo: null }) })
      .then(loadAnalysis).then(resetAllCharts).then(function () { RV.toast("Using the default SLO targets."); })
      .catch(function (err) { RV.toast(err.message, "error"); });
  });

  // ---- time brush ---------------------------------------------------------------
  var brush = null, brushT0 = 0, brushT1 = 0, brushTimer = null;
  function setRangeText() {
    var txt = $("#range-text"), reset = $("#range-reset");
    if (S.from == null) { txt.textContent = "Whole run"; reset.hidden = true; return; }
    txt.textContent = ts(S.from) + " → " + ts(S.to) + " (" + dur((S.to - S.from) / 1000) + ")";
    reset.hidden = false;
  }
  function applyRange(from, to) {
    var full = from <= brushT0 + (brushT1 - brushT0) * 0.002 && to >= brushT1 - (brushT1 - brushT0) * 0.002;
    if (full) { S.from = null; S.to = null; } else { S.from = from; S.to = to; }
    setRangeText(); writeUrl(); refreshVisible();
  }
  function initBrush(labelInfo) {
    brushT0 = labelInfo.start_ms; brushT1 = labelInfo.end_ms;
    var el = $("#brush");
    brush = echarts.init(el, null, { renderer: "canvas" });
    function opt(data) {
      var c = colors();
      var o = {
        animation: false, useUTC: true, backgroundColor: "transparent", textStyle: { color: c.text },
        grid: { left: 8, right: 8, top: 6, bottom: 34 },
        xAxis: { type: "time", min: brushT0, max: brushT1, axisLabel: { color: c.text }, axisLine: { lineStyle: { color: c.axis } }, splitLine: { show: false } },
        yAxis: { type: "value", show: false },
        tooltip: { show: false },
        series: [{ type: "line", data: data, showSymbol: false, silent: true, lineStyle: { width: 1, color: "#4c6ef5" }, areaStyle: { color: "#4c6ef5", opacity: 0.18 } }],
        dataZoom: [{ type: "slider", xAxisIndex: 0, height: 22, bottom: 2, filterMode: "none", realtime: false, borderColor: c.axis, textStyle: { color: c.text }, fillerColor: "rgba(76,110,245,0.18)", handleSize: "120%" }],
      };
      if (S.from != null) { o.dataZoom[0].startValue = S.from; o.dataZoom[0].endValue = S.to; }
      return o;
    }
    var cached = [];
    function draw() { brush.setOption(opt(cached), true); }
    RV.api("/api/reports/" + id + "/charts/fig-throughput?max_points=500").then(function (p) {
      if (p.status === "ok" && p.option.series && p.option.series[0]) cached = p.option.series[0].data;
    }).catch(function () { /* the brush still works without a preview */ }).then(function () {
      draw();
      brush.on("datazoom", function () {
        clearTimeout(brushTimer);
        brushTimer = setTimeout(function () {
          var dz = brush.getOption().dataZoom[0];
          var from = dz.startValue, to = dz.endValue;
          if (from == null || to == null) return;
          applyRange(from, to);
        }, 120);
      });
    });
    new ResizeObserver(function () { brush.resize(); }).observe(el);
    document.addEventListener("rv-theme", draw);
    $("#range-reset").addEventListener("click", function () {
      brush.dispatchAction({ type: "dataZoom", start: 0, end: 100 });
      S.from = null; S.to = null; setRangeText(); writeUrl(); refreshVisible();
    });
    setRangeText();
  }

  // ---- label filter ----------------------------------------------------------------
  function labelButtonText() {
    if (!S.labelSel) return "All labels";
    if (S.labelSel.size === 1) return Array.from(S.labelSel)[0];
    return S.labelSel.size + " of " + S.labels.length + " labels";
  }
  var labelTimer = null;
  function labelsChanged() {
    $("#label-btn").textContent = labelButtonText();
    writeUrl();
    clearTimeout(labelTimer);
    labelTimer = setTimeout(refreshVisible, 250);
  }
  function renderLabelList() {
    var q = $("#label-search").value.trim().toLowerCase();
    var html = S.labels.filter(function (l) { return !q || l.label.toLowerCase().indexOf(q) >= 0; }).map(function (l, i) {
      var on = !S.labelSel || S.labelSel.has(l.label);
      return '<label class="label-item"><input type="checkbox" data-label="' + esc(l.label) + '"' + (on ? " checked" : "") + '><span class="name" title="' + esc(l.label) + '">' + esc(l.label) + '</span><span class="n">' + num(l.count) + "</span></label>";
    }).join("");
    $("#label-list").innerHTML = html || '<p class="muted small">No labels match.</p>';
  }
  function initLabels() {
    var btn = $("#label-btn"), pop = $("#label-pop");
    btn.textContent = labelButtonText();
    btn.addEventListener("click", function () {
      pop.hidden = !pop.hidden;
      btn.setAttribute("aria-expanded", String(!pop.hidden));
      if (!pop.hidden) { renderLabelList(); $("#label-search").focus(); }
    });
    document.addEventListener("click", function (e) { if (!pop.hidden && !e.target.closest(".filters-labels")) { pop.hidden = true; btn.setAttribute("aria-expanded", "false"); } });
    document.addEventListener("keydown", function (e) {
      if (e.key !== "Escape") return;
      pop.hidden = true;
      var fs = $(".chart-card.fullscreen");
      if (fs) { fs.classList.remove("fullscreen"); var c = S.cards[fs.id]; if (c && c.inst) c.inst.resize(); }
    });
    $("#label-search").addEventListener("input", renderLabelList);
    $("#label-list").addEventListener("change", function (e) {
      var name = e.target.dataset.label;
      if (name == null) return;
      var cur = S.labelSel ? new Set(S.labelSel) : new Set(S.labels.map(function (l) { return l.label; }));
      if (e.target.checked) cur.add(name); else cur.delete(name);
      if (cur.size === 0) { e.target.checked = true; RV.toast("Keep at least one label selected."); return; }
      S.labelSel = cur.size === S.labels.length ? null : cur;
      labelsChanged();
    });
    $("#label-all").addEventListener("click", function () { S.labelSel = null; renderLabelList(); labelsChanged(); });
    $("#label-none").addEventListener("click", function () { S.labelSel = new Set([S.labels[0].label]); renderLabelList(); labelsChanged(); });
    $("#label-top5").addEventListener("click", function () {
      S.labelSel = S.labels.length <= 5 ? null : new Set(S.labels.slice(0, 5).map(function (l) { return l.label; }));
      renderLabelList(); labelsChanged();
    });
  }

  // ---- chart tools ---------------------------------------------------------------------
  document.addEventListener("click", function (e) {
    var retry = e.target.closest("[data-retry]");
    if (retry) { var c = S.cards[retry.dataset.retry]; c.key = null; c.loading = null; ensure(retry.dataset.retry); return; }
    var tool = e.target.closest("[data-tool]");
    if (!tool) return;
    var card = tool.closest(".chart-card"), cc = S.cards[card.id];
    if (tool.dataset.tool === "full") {
      card.classList.toggle("fullscreen");
      if (cc.inst) { cc.body.style.height = card.classList.contains("fullscreen") ? Math.max(420, window.innerHeight - 190) + "px" : cc.payload.height + "px"; cc.inst.resize(); }
    } else if (tool.dataset.tool === "png") {
      if (!cc.inst) { RV.toast("This card has no chart image to download."); return; }
      var a = document.createElement("a");
      a.href = cc.inst.getDataURL({ pixelRatio: 2, backgroundColor: colors().surface });
      a.download = report.name.replace(/[^\w.-]+/g, "_") + "-" + card.id + ".png";
      a.click();
    }
  });
  document.addEventListener("rv-theme", function () {
    Object.keys(S.cards).forEach(function (k) {
      var c = S.cards[k];
      if (c.inst && c.payload && c.payload.option) c.inst.setOption(styleOption(c.payload.option), true);
    });
  });

  // ---- rejected rows ---------------------------------------------------------------------------
  function initRejected() {
    if (!report.error_row_count) return;
    var card = $("#rejected-card");
    card.hidden = false;
    $("#rejected-title").textContent = num(report.error_row_count) + " row" + (report.error_row_count > 1 ? "s were" : " was") + " skipped while reading the file";
    var loaded = false;
    $("#rejected-details").addEventListener("toggle", function () {
      if (!this.open || loaded) return;
      loaded = true;
      RV.api("/api/reports/" + id + "/rejected").then(function (r) {
        var reasons = r.reasons.map(function (x) { return "<tr><td>" + esc(x.reason) + "</td><td>" + num(x.count) + "</td></tr>"; }).join("");
        var samples = r.samples.slice(0, 25).map(function (x) { return "<tr><td>" + esc(x.reason) + '</td><td class="raw">' + esc(x.raw) + "</td></tr>"; }).join("");
        $("#rejected-body").innerHTML = "<h4>Reasons</h4><table><tbody>" + reasons + "</tbody></table>" +
          (samples ? "<h4>Examples</h4><table><tbody>" + samples + "</tbody></table>" : "") +
          '<p class="muted small">Rows that fail validation are counted but never silently dropped from the totals above.</p>';
      }).catch(function (err) { $("#rejected-body").textContent = err.message; });
    });
  }

  // ---- misc -----------------------------------------------------------------------------------------
  $("#copy-link").addEventListener("click", function () {
    (navigator.clipboard ? navigator.clipboard.writeText(location.href) : Promise.reject(new Error("clipboard unavailable")))
      .then(function () { RV.toast("Link copied — it includes the current time range and labels."); })
      .catch(function () { RV.toast("Copy failed; the address bar has the link.", "error"); });
  });
  $$("[data-export]").forEach(function (a) {
    a.addEventListener("click", function () { RV.toast("Preparing export — large reports can take a few seconds."); });
  });
  document.addEventListener("click", function (e) {
    var b = e.target.closest("#ai-copy-btn");
    if (!b) return;
    navigator.clipboard.writeText(b.dataset.aiRaw).then(function () { RV.toast("Copied."); });
  });
  var nudge = $("#topmate-nudge"), dismissed = false;
  try { dismissed = localStorage.getItem("rv-nudge") === "1"; } catch (e) { /* ignore */ }
  if (!dismissed) setTimeout(function () { nudge.hidden = false; }, 4000);
  $("#nudge-dismiss").addEventListener("click", function () { nudge.hidden = true; try { localStorage.setItem("rv-nudge", "1"); } catch (e) { /* ignore */ } });

  // ---- boot ----------------------------------------------------------------------------------------------
  Promise.all([
    RV.api("/api/reports/" + id + "/analysis"),
    RV.api("/api/reports/" + id + "/charts"),
    RV.api("/api/reports/" + id + "/labels"),
  ]).then(function (res) {
    S.analysis = res[0]; S.catalog = res[1].charts; S.labels = res[2].labels;
    if (S.labelSel) {
      var known = new Set(S.labels.map(function (l) { return l.label; }));
      S.labelSel = new Set(Array.from(S.labelSel).filter(function (l) { return known.has(l); }));
      if (!S.labelSel.size) S.labelSel = null;
    }
    S.sig = signature();
    renderAnalysis();
    buildSections();
    initLabels();
    initBrush(res[2]);
    initRejected();
    var target = location.hash.length > 1 ? document.getElementById(decodeURIComponent(location.hash.slice(1))) : null;
    if (target) target.scrollIntoView();
  }).catch(function (e) {
    $("#verdict").className = "verdict verdict-fail";
    $("#verdict").innerHTML = '<span class="verdict-pill">ERROR</span><div class="verdict-main"><div class="verdict-title">Could not load this report</div><p class="verdict-detail">' + esc(e.message) + "</p></div>";
  });
})();
