/* Shared ECharts option styling: theme colours, axis/legend/tooltip defaults. Used by the report page and HTML/PDF exports. */
(function () {
  "use strict";

  function colors(dark) {
    return dark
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
  function styleOption(opt, dark) {
    var c = colors(dark);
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

  window.RVStyle = { colors: colors, styleOption: styleOption };
})();
