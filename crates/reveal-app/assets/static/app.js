(function () {
  "use strict";

  var RV = (window.RV = window.RV || {});

  // ---- helpers ------------------------------------------------------------
  function $(sel, root) { return (root || document).querySelector(sel); }
  function $$(sel, root) { return Array.prototype.slice.call((root || document).querySelectorAll(sel)); }
  function esc(s) { return String(s).replace(/[&<>"']/g, function (c) { return { "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" }[c]; }); }
  function sleep(ms) { return new Promise(function (r) { setTimeout(r, ms); }); }
  function fmtBytes(n) {
    var u = ["B", "KB", "MB", "GB", "TB"], i = 0, v = n;
    while (v >= 1024 && i < u.length - 1) { v /= 1024; i++; }
    return (i === 0 ? v : v.toFixed(1)) + " " + u[i];
  }
  RV.$ = $; RV.$$ = $$; RV.esc = esc; RV.sleep = sleep; RV.fmtBytes = fmtBytes;

  function toast(msg, kind) {
    var root = $("#toast-root");
    if (!root) return;
    var el = document.createElement("div");
    el.className = "toast" + (kind === "error" ? " error" : "");
    el.textContent = msg;
    root.appendChild(el);
    setTimeout(function () { el.remove(); }, kind === "error" ? 8000 : 3500);
  }
  RV.toast = toast;

  function apiError(res, body) {
    var detail = body && body.detail ? body.detail : res.status + " " + res.statusText;
    var e = new Error(detail);
    e.status = res.status;
    e.fatal = res.status >= 400 && res.status < 500 && [408, 409, 429].indexOf(res.status) < 0;
    return e;
  }
  RV.api = function (url, opts) {
    return fetch(url, opts).then(function (res) {
      if (res.status === 204) return null;
      if (res.status === 401 && $(".logout-form")) location.assign("/login?next=" + encodeURIComponent(location.pathname + location.search));
      return res.json().catch(function () { return null; }).then(function (body) {
        if (!res.ok) throw apiError(res, body);
        return body;
      });
    });
  };

  // ---- theme ---------------------------------------------------------------
  var themeBtn = $("#theme-toggle");
  if (themeBtn) {
    themeBtn.addEventListener("click", function () {
      var next = document.documentElement.getAttribute("data-theme") === "dark" ? "light" : "dark";
      document.documentElement.setAttribute("data-theme", next);
      try { localStorage.setItem("rv-theme", next); } catch (e) { /* private mode */ }
      document.dispatchEvent(new CustomEvent("rv-theme", { detail: next }));
    });
  }

  // ---- htmx integration ----------------------------------------------------
  (function () {
    var bar = $("#htmx-top-bar"), hide;
    document.body.addEventListener("htmx:beforeRequest", function () { clearTimeout(hide); bar.style.width = "85%"; });
    document.body.addEventListener("htmx:afterOnLoad", function () { bar.style.width = "100%"; });
    document.body.addEventListener("htmx:afterSettle", function () {
      hide = setTimeout(function () { bar.style.width = "0"; }, 200);
      initJobs();
    });
    document.body.addEventListener("htmx:responseError", function (evt) {
      var xhr = evt.detail.xhr, detail = xhr.status + " " + xhr.statusText;
      try { detail = JSON.parse(xhr.responseText).detail || detail; } catch (e) { /* not JSON */ }
      var tgt = evt.detail.target;
      if (tgt && tgt.id && tgt.id !== "reports-table") tgt.innerHTML = '<div class="alert alert-error">' + esc(detail) + "</div>";
      else toast(detail, "error");
    });
    document.body.addEventListener("htmx:sendError", function () { toast("Could not reach the server.", "error"); });
  })();

  // ---- job progress --------------------------------------------------------
  function initJob(el) {
    if (el.dataset.init) return;
    el.dataset.init = "1";
    var id = el.dataset.jobId, rid = el.dataset.reportId;
    var fill = $("[data-job-fill]", el), phase = $("[data-job-phase]", el), pct = $("[data-job-pct]", el);
    var msg = $("[data-job-msg]", el), err = $("[data-job-error]", el), track = $(".progress-track", el);
    var cancel = $("[data-job-cancel]", el);
    var es = new EventSource("/api/jobs/" + id + "/events");
    function fail(text) {
      es.close();
      el.dataset.state = "error";
      if (cancel) cancel.hidden = true;
      err.hidden = false;
      err.innerHTML = "<strong>Analysis failed.</strong> " + esc(text || "Unknown error");
      if (/detect|valid samples|recogni[sz]|format/i.test(text || "") && RV.offerMapping) {
        var b = document.createElement("button");
        b.type = "button"; b.className = "btn btn-outline btn-sm"; b.textContent = "Map columns manually";
        b.style.marginLeft = "0.75rem";
        b.addEventListener("click", function () { el.remove(); RV.offerMapping(); });
        err.appendChild(b);
      }
      if (el.onFailed) el.onFailed(text);
    }
    es.onmessage = function (e) {
      var d = JSON.parse(e.data), p = Math.max(0, Math.min(100, Math.round(d.pct)));
      fill.style.width = p + "%";
      track.setAttribute("aria-valuenow", String(p));
      pct.textContent = p + "%";
      phase.textContent = d.phase === "error" ? "failed" : d.phase;
      msg.textContent = d.phase === "error" ? "" : d.message || "";
      if (d.phase === "done") {
        es.close();
        if (cancel) cancel.hidden = true;
        phase.textContent = "Done — opening report…";
        setTimeout(function () {
          if (location.pathname === "/reports/" + rid) location.reload();
          else location.href = "/reports/" + rid;
        }, 400);
      } else if (d.phase === "error") {
        fail(d.message);
      }
    };
    if (cancel) {
      cancel.addEventListener("click", function () {
        cancel.disabled = true;
        if (el.onCancel) el.onCancel();
        RV.api("/api/jobs/" + id + "/cancel", { method: "POST" }).catch(function (e) { toast(e.message, "error"); });
      });
    }
  }
  function initJobs() { $$("[data-job-progress]").forEach(initJob); }
  RV.initJob = initJob;

  // ---- dashboard: tabs, uploader, column mapping ----------------------------
  var card = $("#upload-card");
  if (card) {
    $$(".tab", card).forEach(function (t) {
      t.addEventListener("click", function () {
        $$(".tab", card).forEach(function (x) { x.classList.toggle("active", x === t); x.setAttribute("aria-selected", x === t ? "true" : "false"); });
        $("#tab-upload").hidden = t.dataset.tab !== "upload";
        $("#tab-paste").hidden = t.dataset.tab !== "paste";
      });
    });

    var maxBytes = Number(card.dataset.maxBytes) || Infinity;
    var dz = $("#drop-zone"), input = $("#file-input"), startBtn = $("#upload-start");
    var fmt = $("#upload-format"), mapPanel = $("#mapping-panel"), mapGrid = $("#mapping-grid");
    var errBox = $("#upload-error"), progressBox = $("#upload-progress");
    var chosen = null, headers = [], delimiter = ",", cancelled = false;

    function showError(text) { errBox.hidden = !text; errBox.textContent = text || ""; }

    function setFile(f) {
      chosen = f; showError("");
      $("#file-chosen").hidden = !f;
      dz.hidden = !!f;
      startBtn.disabled = !f;
      if (f) {
        $("#file-name").textContent = f.name;
        $("#file-size").textContent = fmtBytes(f.size);
        if (f.size > maxBytes) showError("This file is " + fmtBytes(f.size) + "; the server accepts at most " + fmtBytes(maxBytes) + ".");
        if (!$("#upload-name").value) $("#upload-name").placeholder = f.name;
      }
      refreshMapping();
    }
    dz.addEventListener("click", function () { input.click(); });
    dz.addEventListener("keydown", function (e) { if (e.key === "Enter" || e.key === " ") { e.preventDefault(); input.click(); } });
    input.addEventListener("change", function () { if (input.files[0]) setFile(input.files[0]); });
    ["dragenter", "dragover"].forEach(function (n) { dz.addEventListener(n, function (e) { e.preventDefault(); dz.classList.add("dragover"); }); });
    ["dragleave", "drop"].forEach(function (n) { dz.addEventListener(n, function (e) { e.preventDefault(); dz.classList.remove("dragover"); }); });
    dz.addEventListener("drop", function (e) { if (e.dataTransfer.files[0]) setFile(e.dataTransfer.files[0]); });
    $("#file-clear").addEventListener("click", function () { input.value = ""; setFile(null); });
    fmt.addEventListener("change", refreshMapping);

    // Column mapping for generic CSV -------------------------------------
    var FIELDS = [
      { key: "timestamp", label: "Timestamp *", re: /^(time_?stamp|timestamp|time|ts|date|datetime|epoch)/i },
      { key: "elapsed", label: "Elapsed / duration *", re: /(elapsed|duration|response_?time|latency|rt$|took|ms$)/i },
      { key: "label", label: "Label / name *", re: /^(label|name|transaction|request|endpoint|url|path|sampler)/i },
      { key: "response_code", label: "Response code", re: /(response_?code|status|code)/i },
      { key: "success", label: "Success flag", re: /(success|ok|passed|error)/i },
      { key: "bytes", label: "Bytes received", re: /(bytes|size|content_?length)/i },
      { key: "threads", label: "Active users / threads", re: /(threads|users|vus|concurrency)/i },
      { key: "url", label: "URL", re: /^(url|uri)/i },
    ];
    function splitLine(line, d) {
      var out = [], cur = "", q = false;
      for (var i = 0; i < line.length; i++) {
        var c = line[i];
        if (c === '"') { if (q && line[i + 1] === '"') { cur += '"'; i++; } else q = !q; }
        else if (c === d && !q) { out.push(cur); cur = ""; }
        else cur += c;
      }
      out.push(cur);
      return out.map(function (s) { return s.trim(); });
    }
    function readHead(f) {
      var slice = f.slice(0, 65536);
      var gz = /\.gz$/i.test(f.name);
      if (gz && window.DecompressionStream) {
        return new Response(slice.stream().pipeThrough(new DecompressionStream("gzip"))).text().catch(function () { return ""; });
      }
      return slice.text();
    }
    function refreshMapping() {
      var show = chosen && fmt.value === "generic-csv";
      mapPanel.hidden = !show;
      if (!show) return;
      readHead(chosen).then(function (text) {
        var first = (text.split(/\r?\n/)[0] || "");
        var counts = [",", ";", "\t", "|"].map(function (d) { return [d, first.split(d).length]; });
        counts.sort(function (a, b) { return b[1] - a[1]; });
        delimiter = counts[0][0];
        headers = splitLine(first, delimiter).filter(function (h) { return h.length; });
        if (!headers.length) { mapGrid.innerHTML = '<p class="muted">Could not read a header row from this file (compressed .zst files cannot be previewed).</p>'; return; }
        var used = {};
        mapGrid.innerHTML = FIELDS.map(function (f) {
          var guess = "";
          headers.forEach(function (h) { if (!guess && !used[h] && f.re.test(h)) { guess = h; used[h] = 1; } });
          var opts = '<option value="">' + (f.label.indexOf("*") > 0 ? "— choose —" : "— none —") + "</option>" +
            headers.map(function (h) { return '<option value="' + esc(h) + '"' + (h === guess ? " selected" : "") + ">" + esc(h) + "</option>"; }).join("");
          return '<label>' + f.label + '<select data-map="' + f.key + '">' + opts + "</select></label>";
        }).join("") + '<label>Elapsed unit<select data-map="elapsed_unit"><option value="ms">milliseconds</option><option value="s">seconds</option><option value="us">microseconds</option><option value="ns">nanoseconds</option></select></label>';
      });
    }
    RV.offerMapping = function () {
      fmt.value = "generic-csv";
      refreshMapping();
      showError("Reveal could not recognise this file. Map its columns below and analyse again.");
      mapPanel.scrollIntoView({ behavior: "smooth", block: "center" });
    };
    function collectMapping() {
      if (fmt.value !== "generic-csv") return undefined;
      var m = { delimiter: delimiter };
      $$("[data-map]", mapGrid).forEach(function (s) { if (s.value) m[s.dataset.map] = s.value; });
      var missing = ["timestamp", "elapsed", "label"].filter(function (k) { return !m[k]; });
      if (missing.length) throw new Error("Choose a column for: " + missing.join(", ") + ".");
      return m;
    }

    // Chunked, resumable upload ------------------------------------------
    function uploadChunks(session, file, isCancelled) {
      var offset = session.offset, base = "/api/uploads/sessions/" + session.session_id;
      function step(attempt) {
        if (offset >= file.size) return Promise.resolve();
        if (isCancelled()) return Promise.reject(new Error("Upload cancelled"));
        var end = Math.min(offset + session.chunk_size, file.size);
        return fetch(base + "?offset=" + offset, { method: "PUT", body: file.slice(offset, end) })
          .then(function (res) {
            return res.json().catch(function () { return null; }).then(function (body) {
              if (res.status === 409 && body) { offset = body.offset; return step(0); }
              if (!res.ok) throw apiError(res, body);
              offset = body.offset;
              return step(0);
            });
          })
          .catch(function (e) {
            if (e.fatal || attempt >= 4 || isCancelled()) throw e;
            return sleep(400 * Math.pow(2, attempt)).then(function () {
              return fetch(base).then(function (r) { return r.ok ? r.json() : null; }).then(function (s) {
                if (s) offset = s.offset;
                return step(attempt + 1);
              }).catch(function () { return step(attempt + 1); });
            });
          });
      }
      return step(0);
    }

    startBtn.addEventListener("click", function () {
      if (!chosen) return;
      showError("");
      var mapping;
      try { mapping = collectMapping(); } catch (e) { showError(e.message); return; }
      if (chosen.size > maxBytes) { showError("This file exceeds the server's upload limit of " + fmtBytes(maxBytes) + "."); return; }
      startBtn.disabled = true;
      cancelled = false;
      var body = { filename: chosen.name, size: chosen.size };
      var nm = $("#upload-name").value.trim();
      if (nm) body.name = nm;
      if (fmt.value) body.format = fmt.value;
      if (mapping) body.mapping = mapping;
      RV.api("/api/uploads/sessions", { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify(body) })
        .then(function (session) {
          progressBox.innerHTML = "";
          var holder = document.createElement("div");
          holder.innerHTML = $("#progress-template").innerHTML;
          var el = holder.firstElementChild;
          el.dataset.jobId = session.job_id;
          el.dataset.reportId = session.report_id;
          progressBox.appendChild(el);
          el.onCancel = function () {
            cancelled = true;
            fetch("/api/uploads/sessions/" + session.session_id, { method: "DELETE" });
          };
          el.onFailed = function () { startBtn.disabled = false; };
          initJob(el);
          uploadChunks(session, chosen, function () { return cancelled; }).catch(function (e) {
            if (el.dataset.state === "error" || cancelled) return;
            var err = $("[data-job-error]", el);
            err.hidden = false;
            err.innerHTML = "<strong>Upload failed.</strong> " + esc(e.message);
            startBtn.disabled = false;
          });
        })
        .catch(function (e) { showError(e.message); startBtn.disabled = false; });
    });
  }

  // ---- report list & report page actions -----------------------------------
  function deleteReport(id, name) {
    if (!window.confirm('Delete "' + name + '"? This cannot be undone.')) return Promise.resolve(false);
    return RV.api("/api/reports/" + id, { method: "DELETE" }).then(function () { return true; });
  }
  function renameReport(id, current) {
    var name = window.prompt("Report name", current);
    if (name === null || !name.trim() || name.trim() === current) return Promise.resolve(null);
    return RV.api("/api/reports/" + id, { method: "PATCH", headers: { "Content-Type": "application/json" }, body: JSON.stringify({ name: name.trim() }) })
      .then(function () { return name.trim(); });
  }
  document.addEventListener("click", function (e) {
    var btn = e.target.closest("[data-action]");
    if (!btn) return;
    var row = btn.closest("tr[data-report-id]");
    if (!row) return;
    var id = row.dataset.reportId, name = row.dataset.reportName;
    if (btn.dataset.action === "delete") {
      deleteReport(id, name).then(function (ok) { if (ok) { row.remove(); toast("Report deleted."); } }).catch(function (err) { toast(err.message, "error"); });
    } else if (btn.dataset.action === "rename") {
      renameReport(id, name).then(function (n) {
        if (n) { row.dataset.reportName = n; $(".row-title", row).textContent = n; toast("Renamed."); }
      }).catch(function (err) { toast(err.message, "error"); });
    }
  });
  document.addEventListener("change", function (e) {
    if (!e.target.classList || !e.target.classList.contains("cmp-check")) return;
    var picked = $$(".cmp-check:checked");
    var btn = $("#compare-selected");
    if (btn) btn.disabled = picked.length !== 2;
    if (picked.length > 2) { e.target.checked = false; toast("Pick exactly two reports to compare."); }
  });
  var cmpBtn = $("#compare-selected");
  if (cmpBtn) cmpBtn.addEventListener("click", function () {
    var picked = $$(".cmp-check:checked").map(function (c) { return c.value; });
    if (picked.length === 2) location.href = "/compare?a=" + picked[0] + "&b=" + picked[1];
  });
  var flush = $("#flush-reports");
  if (flush) flush.addEventListener("click", function () {
    var keep = window.prompt("Delete every report except the N most recent. How many to keep?", "5");
    if (keep === null) return;
    var n = parseInt(keep, 10);
    if (isNaN(n) || n < 0) { toast("Enter a whole number, 0 or more.", "error"); return; }
    if (!window.confirm("Delete all but the " + n + " most recent reports? This cannot be undone.")) return;
    RV.api("/api/reports/flush?keep_recent=" + n, { method: "POST" })
      .then(function (r) { toast("Removed " + r.deleted + " report(s)."); setTimeout(function () { location.reload(); }, 600); })
      .catch(function (err) { toast(err.message, "error"); });
  });
  var root = $("#report-root");
  if (root) {
    var rid = root.dataset.reportId;
    var del = $("#delete-report"), ren = $("#rename-report");
    if (del) del.addEventListener("click", function () {
      deleteReport(rid, $("#report-title").textContent).then(function (ok) { if (ok) location.href = "/reports"; }).catch(function (err) { toast(err.message, "error"); });
    });
    if (ren) ren.addEventListener("click", function () {
      renameReport(rid, $("#report-title").textContent).then(function (n) { if (n) { $("#report-title").textContent = n; document.title = n + " · PerfSage Reveal"; toast("Renamed."); } })
        .catch(function (err) { toast(err.message, "error"); });
    });
  }

  initJobs();
  document.addEventListener("DOMContentLoaded", initJobs);
})();
