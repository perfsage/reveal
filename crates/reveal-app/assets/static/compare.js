(function () {
  "use strict";

  var RV = window.RV;
  var $ = RV.$, esc = RV.esc;
  var form = $("#compare-form");
  if (!form) return;
  var out = $("#compare-result"), chart = null;

  function fmt(v, unit) {
    if (v == null) return "–";
    var s = unit === "%" ? Number(v).toFixed(2) : Math.abs(v) >= 100 ? Math.round(v).toLocaleString() : Number(v).toFixed(1);
    return s + (unit ? " " + unit : "");
  }
  function delta(m) {
    if (m.delta_pct == null) return '<span class="delta same">–</span>';
    var sign = m.delta_pct > 0 ? "+" : "";
    return '<span class="delta ' + m.status + '">' + sign + m.delta_pct + "%</span>";
  }
  function pill(v) { return '<span class="badge badge-' + (v === "pass" ? "ready" : v === "warn" ? "processing" : "failed") + '">' + v.toUpperCase() + "</span>"; }

  function renderChart(labels) {
    var el = $("#cmp-chart");
    if (!el || !labels.length) return;
    var top = labels.slice(0, 15);
    var dark = document.documentElement.getAttribute("data-theme") === "dark";
    var text = dark ? "#c9d4e8" : "#344054", split = dark ? "#22314d" : "#eceff4";
    chart = echarts.init(el);
    chart.setOption({
      animation: false,
      backgroundColor: "transparent",
      textStyle: { color: text },
      tooltip: { trigger: "axis", confine: true, valueFormatter: function (v) { return v + " ms"; } },
      legend: { top: 0, textStyle: { color: text } },
      grid: { left: 8, right: 16, top: 36, bottom: 8, containLabel: true },
      xAxis: { type: "value", name: "p99 (ms)", axisLabel: { color: text }, splitLine: { lineStyle: { color: split } } },
      yAxis: { type: "category", inverse: true, data: top.map(function (l) { return l.label; }), axisLabel: { color: text, width: 220, overflow: "truncate" } },
      series: [
        { name: "A (baseline)", type: "bar", data: top.map(function (l) { return l.p99.a; }), itemStyle: { color: "#94a3b8" } },
        { name: "B (candidate)", type: "bar", data: top.map(function (l) { return l.p99.b; }), itemStyle: { color: "#4c6ef5" } },
      ],
    });
    el.style.height = Math.max(240, top.length * 38 + 70) + "px";
    chart.resize();
  }

  function metricRows(list) {
    return list.map(function (m) {
      return "<tr><td>" + esc(m.label) + '</td><td class="num">' + fmt(m.a, m.unit) + '</td><td class="num">' + fmt(m.b, m.unit) + '</td><td class="num">' + delta(m) + "</td></tr>";
    }).join("");
  }

  function show(r) {
    var s = r.summary;
    var head = '<div class="card"><div class="cmp-summary">' +
      '<div><span class="muted small">Baseline (A)</span><br><a href="/reports/' + r.a.report.id + '"><strong>' + esc(r.a.report.name) + "</strong></a> " + pill(r.a.verdict) + "</div>" +
      '<div><span class="muted small">Candidate (B)</span><br><a href="/reports/' + r.b.report.id + '"><strong>' + esc(r.b.report.name) + "</strong></a> " + pill(r.b.verdict) + "</div>" +
      '<div><span class="muted small">Overall</span><br><strong class="delta ' + (s.regressions ? "regressed" : s.improvements ? "improved" : "same") + '">' +
      s.regressions + " regressed · " + s.improvements + " improved</strong></div>" +
      '<div><span class="muted small">Labels</span><br><strong>' + s.label_regressions + " regressed · " + s.label_improvements + " improved</strong></div></div>" +
      '<div class="table-wrap"><table class="data-table"><thead><tr><th>Metric</th><th class="num">A</th><th class="num">B</th><th class="num">Change</th></tr></thead><tbody>' + metricRows(r.overall) + "</tbody></table></div></div>";
    var labelRows = r.labels.map(function (l) {
      return "<tr><td>" + esc(l.label) + '</td><td class="num">' + fmt(l.p90.a, "ms") + " → " + fmt(l.p90.b, "ms") + " " + delta(l.p90) +
        '</td><td class="num">' + fmt(l.p99.a, "ms") + " → " + fmt(l.p99.b, "ms") + " " + delta(l.p99) +
        '</td><td class="num">' + fmt(l.error_rate.a, "%") + " → " + fmt(l.error_rate.b, "%") + '</td><td><span class="delta ' + l.status + '">' + l.status + "</span></td></tr>";
    }).join("");
    var only = "";
    if (r.only_a.length) only += '<p class="muted small">Only in A: ' + r.only_a.map(esc).join(", ") + "</p>";
    if (r.only_b.length) only += '<p class="muted small">Only in B: ' + r.only_b.map(esc).join(", ") + "</p>";
    var labels = r.labels.length
      ? '<div class="card"><h2>Per label</h2><div id="cmp-chart" style="width:100%"></div><div class="table-wrap"><table class="data-table"><thead><tr><th>Label</th><th class="num">p90</th><th class="num">p99</th><th class="num">Errors</th><th>Verdict</th></tr></thead><tbody>' + labelRows + "</tbody></table></div>" + only + "</div>"
      : '<div class="card"><p class="muted">These runs have no labels in common.</p>' + only + "</div>";
    out.innerHTML = head + labels;
    renderChart(r.labels);
  }

  function run() {
    var a = $("#cmp-a").value, b = $("#cmp-b").value;
    if (a === b) { RV.toast("Pick two different reports.", "error"); return; }
    history.replaceState(null, "", "/compare?a=" + a + "&b=" + b);
    out.innerHTML = '<div class="card"><div class="skeleton" style="height:160px"></div></div>';
    RV.api("/api/compare?a=" + encodeURIComponent(a) + "&b=" + encodeURIComponent(b)).then(show).catch(function (e) {
      out.innerHTML = '<div class="card alert-card"><strong>Could not compare.</strong> ' + esc(e.message) + "</div>";
    });
  }
  form.addEventListener("submit", function (e) { e.preventDefault(); run(); });
  $("#cmp-swap").addEventListener("click", function () {
    var a = $("#cmp-a"), b = $("#cmp-b"), t = a.value;
    a.value = b.value; b.value = t;
    run();
  });
  if (new URLSearchParams(location.search).get("a")) run();
})();
