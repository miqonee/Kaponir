#!/usr/bin/env python3
"""Measure a disposable Community review journal and loopback-only proxy traffic."""

import argparse
from contextlib import ExitStack, contextmanager, nullcontext
import hashlib
import http.client
import http.server
import json
import math
import os
from pathlib import Path
import platform
import shutil
import socket
import statistics
import subprocess
import sys
import tempfile
import threading
import time
from urllib.parse import parse_qs, urlencode, urlsplit

from benchmark_resources import hardware_snapshot, read_process

LOOPBACK = "127.0.0.1"
REVIEW = "/api/v1/ui/review"
JOBS = "/api/v1/ui/jobs"
PROXY = "/v1/chat/completions"
OPEN, CLOSED = "kpnopenfixture", "kpnclosedfixture"
ORIGIN = time.perf_counter()
MIN_P95_SAMPLES = 40
TRAFFIC_TIMEOUT = 30
STREAMS = ("proxy", "jobs_poll")
API_FIELDS = ("headers_ms", "body_ms")
BROWSER_FIELDS = ("feedback_ms", "click_to_paint_ms", "click_to_api_end_ms", "api_ttfb_ms",
                  "api_to_dom_ms", "api_to_paint_ms")
REVIEW_ONLY_DESIGN = "descriptive_preflight_always_first_not_controlled"
CACHE_FIELDS = ("hits", "misses", "bypassed", "measured_requests")


def now_ms():
    return (time.perf_counter() - ORIGIN) * 1000


def call(port, path, body=None, *, timeout=120):
    data = None if body is None else json.dumps(body).encode()
    conn = http.client.HTTPConnection(LOOPBACK, port, timeout=timeout)
    start = now_ms()
    try:
        conn.request("GET" if data is None else "POST", path, body=data,
                     headers={"Content-Type": "application/json"} if data else {})
        response = conn.getresponse()
        headers = now_ms()
        content = response.read()
        end = now_ms()
        if not 200 <= response.status < 300:
            raise RuntimeError(f"{urlsplit(path).path} returned HTTP {response.status}")
        return json.loads(content), {"headers_ms": headers - start, "body_ms": end - start,
                                     "start_ms": start, "end_ms": end, "bytes": len(content)}
    finally:
        conn.close()


def review_params(status, limit=250, *, query="", stable=True, snapshot=None):
    params = {"status": status, "limit": limit, "offset": 0, "sort": "recent",
              "stable": str(stable).lower(), "source": "all", "q": query, "kind": "", "action": ""}
    if snapshot:
        params["snapshot"] = snapshot
    return params


def review(port, status, limit=250, **kwargs):
    return call(port, REVIEW + "?" + urlencode(review_params(status, limit, **kwargs)))


def operation(params, result):
    sent, received = params.get("snapshot"), result.get("snapshot")
    return {"request_snapshot": "reuse" if sent else ("fresh" if params.get("stable") == "true" else "live"),
            "response_snapshot": (("reused" if sent == received else "replaced" if sent else "created")
                                  if received else "absent"),
            "requested_limit": int(params["limit"]), "effective_limit": result["limit"],
            "rows": len(result["items"]), "offset": result["offset"], "total": result["total"],
            "status": params["status"], "sort": params.get("sort") or "recent",
            "filters": {"source": params.get("source", "all"),
                        **{k: params.get(k, "") for k in ("q", "kind", "action")}}}


def percentiles(values):
    n = len(values)
    return {"n": n, "p50_ms": round(statistics.median(values), 3) if n else None,
            "p95_ms": round(sorted(values)[math.ceil(n * 0.95) - 1], 3)
            if n >= MIN_P95_SAMPLES else None}


def overlap(start, end, intervals):
    cursor, total = start, 0.0
    for left, right in sorted(intervals):
        left, right = max(left, cursor), min(right, end)
        if left < right:
            total += right - left
            cursor = right
    return total


def traffic_relation(start, end, window):
    if window is None:
        return "no_injected_window"
    lower, upper = window
    if end <= lower:
        return "before_traffic_window"
    if start >= upper:
        return "after_traffic_window"
    if lower <= start and end <= upper:
        return "inside_traffic_window"
    return "crosses_traffic_boundary"


def window_samples(samples, bounds, journal):
    lower, upper = bounds
    result = []
    overlaps, outside = [], []
    intervals = [(row["start_ms"], row["end_ms"]) for row in journal]
    for sample in samples:
        start, end = sample["start_ms"], sample["end_ms"]
        if not lower <= start <= end <= upper:
            continue
        time_ms = overlap(start, end, intervals)
        result.append(dict(sample, overlap_journal_ms=round(time_ms, 3)))
        (overlaps if time_ms else outside).append(sample["body_ms"])
    return {"samples": result, "excluded_outside_window": len(samples) - len(result),
            "window": percentiles([s["body_ms"] for s in result]),
            "overlapping_journal": percentiles(overlaps), "outside_journal": percentiles(outside)}


class Fixture:
    def __init__(self, port):
        self.port, self.serial, self.open, self.closed = port, 0, 0, 0

    def seed(self, count, prefix):
        for i in range(0, count, 25):
            paths = []
            for _ in range(min(count - i, 25)):
                digest = hashlib.sha256(str(self.serial).encode()).hexdigest()[:13]
                paths.append(f"/srv/{prefix}{digest}/config.toml")
                self.serial += 1
            call(self.port, "/api/v1/ui/mask", {"text": "\n".join(paths), "commit": True})

    def total(self, status, query=""):
        return review(self.port, status, 1, stable=False, query=query)[0]["total"]

    def fill(self, wanted, prefix):
        for _ in range(11):
            count = self.total("pending", prefix)
            if count >= wanted:
                return count
            self.seed(wanted - count, prefix)
        raise RuntimeError("fixture did not reach required journal count")

    def prepare(self, opened, closed):
        if closed > self.closed:
            expected = self.fill(closed - self.closed, CLOSED)
            snapshot, _ = call(self.port, REVIEW + "/selection", {"status": "pending", "q": CLOSED})
            if snapshot["total"] != expected:
                raise RuntimeError("fixture could not select expected handled rows")
            result, _ = call(self.port, REVIEW + "/skip", {"snapshot": snapshot["snapshot"]})
            if result["skipped"] != expected:
                raise RuntimeError("fixture could not handle expected rows")
        if opened > self.open:
            self.fill(opened, OPEN)
        self.open, self.closed = self.total("pending"), self.total("history")
        if (self.open, self.closed) != (opened, closed):
            raise RuntimeError(f"fixture expected {opened}/{closed} but got {self.open}/{self.closed}")

    def community(self, profile):
        """Fixed mixed and regex-heavy histories, in a fresh disposable home."""
        mixed = profile == "mixed-origin"
        if mixed:
            self.prepare(0, 2490)
            for batch in range(10):
                documents = [{"name": f"demo-{batch}-{i}.txt",
                              "text": "\n".join(f"Цена: {j} USD" for j in range(412, 495))}
                             for i in range(3)]
                result, _ = call(self.port, "/api/v1/ui/discover", {"documents": documents, "remember": True})
                if len(result["finding_keys"]) != 249:
                    raise RuntimeError("unexpected document finding count")
            selected, _ = call(self.port, REVIEW + "/selection", {"status": "pending"})
            skipped, _ = call(self.port, REVIEW + "/skip", {"snapshot": selected["snapshot"]})
            if skipped["skipped"] != 2490:
                raise RuntimeError("document fixture could not be closed")
        self.seed(2490 if mixed else 7470, "kpncoveredfixture")
        self.seed(500, OPEN)
        bundle, _ = call(self.port, "/api/v1/ui/config/export", {"include_secrets": False})
        rules = [{"id": "synthetic-path", "kind": "PATH", "regex": "/srv/kpncoveredfixture[a-f0-9]+/config[.]toml"}]
        rules.extend({"id": f"rule-demo-{i}", "regex": f"/srv/code-{i}/[a-z0-9]+", "kind": "PATH", "action": "mask"}
                     for i in range(99 if mixed else 499))
        if mixed:
            rules.extend({"id": f"review-demo-{i}", "value": f"Km-demo-{i}", "kind": "PROJ", "action": "mask"}
                         for i in range(900))
        bundle["rules"]["personal"]["rule"] = rules
        call(self.port, "/api/v1/ui/config/import", bundle)

    def verify_refresh(self):
        before, _ = review(self.port, "pending", 100)
        self.seed(25, OPEN)
        pinned, _ = review(self.port, "pending", 100, snapshot=before["snapshot"])
        current, _ = review(self.port, "pending", 100)
        if (before["total"], pinned["total"], pinned["pending"], current["total"]) != (500, 500, 525, 525):
            raise RuntimeError("pending badge and pinned membership diverged")
        if [row["key"] for row in pinned["items"]] != [row["key"] for row in before["items"]]:
            raise RuntimeError("an insertion changed the pinned page")
        return {"pinned": pinned["total"], "badge": pinned["pending"], "refreshed": current["total"]}


class Mock(http.server.BaseHTTPRequestHandler):
    def do_POST(self):
        if self.path != PROXY:
            self.send_error(404)
            return
        data = self.rfile.read(int(self.headers.get("Content-Length", "0")))
        if json.loads(data).get("model") != "fixture-model":
            self.send_error(400)
            return
        with self.server.lock:
            self.server.mock_calls += 1
        body = json.dumps({"id": "fixture", "object": "chat.completion", "created": 0,
            "model": "fixture-model", "choices": [{"index": 0, "finish_reason": "stop",
            "message": {"role": "assistant", "content": "Synthetic reply."}}],
            "usage": {"prompt_tokens": 10, "completion_tokens": 2, "total_tokens": 12}}).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *_):
        pass


def isolated_env(home):
    return {key: os.environ[key] for key in ("PATH", "LANG", "LC_ALL", "TZ") if key in os.environ} | {
        key: str(home) for key in ("HOME", "XDG_CONFIG_HOME", "XDG_DATA_HOME", "XDG_CACHE_HOME")}


@contextmanager
def pinned_binary(binary, declared_revision):
    with tempfile.TemporaryDirectory(prefix="kaponir-benchmark-binary-") as home:
        local = Path(home) / "kaponir"
        shutil.copyfile(binary, local)
        local.chmod(0o700)
        digest = hashlib.sha256()
        with local.open("rb") as handle:
            for block in iter(lambda: handle.read(1024 * 1024), b""):
                digest.update(block)
        version = subprocess.run([str(local), "--version"], check=True, capture_output=True,
                                 text=True, env=isolated_env(home), timeout=10).stdout.strip()
        if not version:
            raise RuntimeError("Kaponir --version was empty")
        yield local, {"sha256": digest.hexdigest(), "version": version, "declared_revision": declared_revision}


@contextmanager
def environment(binary, upstream_port):
    with tempfile.TemporaryDirectory(prefix="kaponir-benchmark-home-") as home, tempfile.TemporaryFile() as log:
        argv, env = [str(binary), "--home", home], isolated_env(home)
        subprocess.run(argv + ["init"], env=env, check=True, stdout=log, stderr=log, timeout=30)
        with socket.socket() as listener:
            listener.bind((LOOPBACK, 0))
            port = listener.getsockname()[1]
        upstream = f"http://{LOOPBACK}:{upstream_port}"
        proc = subprocess.Popen(argv + ["serve", "--listen", f"{LOOPBACK}:{port}",
                                "--openai-upstream", upstream, "--anthropic-upstream", upstream],
                                env=env, stdout=log, stderr=log)
        try:
            for _ in range(150):
                if proc.poll() is not None:
                    raise RuntimeError(f"Kaponir exited with status {proc.returncode}")
                try:
                    call(port, "/api/v1/ui/info", timeout=2)
                    break
                except (OSError, http.client.HTTPException):
                    time.sleep(0.05)
            else:
                raise RuntimeError("Kaponir did not start on loopback")
            yield port, proc.pid
        finally:
            if proc.poll() is None:
                proc.terminate()
                try:
                    proc.wait(10)
                except subprocess.TimeoutExpired:
                    proc.kill()
                    proc.wait()


class Resources:
    def __init__(self, pid):
        self.pid, self.stop = pid, threading.Event()
        self.peak = self.failure = None

    def read(self):
        info = read_process(self.pid)
        if info["available"]:
            self.peak = max(self.peak or 0, info["rss_bytes"] // 1024)
        return info

    def sample(self):
        try:
            while not self.stop.wait(0.05):
                self.read()
        except BaseException as error:
            self.failure = error
            self.stop.set()

    def __enter__(self):
        self.start, self.before = now_ms(), self.read()
        self.worker = threading.Thread(target=self.sample, daemon=True)
        self.worker.start()
        return self

    def __exit__(self, _type, error, _tb):
        self.stop.set()
        self.worker.join()
        if self.failure is not None and error is None:
            raise RuntimeError("resource sampler failed") from self.failure
        after, end = self.read(), now_ms()
        comparable = self.before["available"] and after["available"] and (
            self.before["start_time_ticks"] == after["start_time_ticks"])
        self.result = {"start_ms": self.start, "end_ms": end, "wall_ms": end - self.start,
                       "process_cpu_s": (after["cpu_seconds"] - self.before["cpu_seconds"]) if comparable else None,
                       "sampled_peak_rss_kib": self.peak}


def mask_cache(port, *, zero_if_empty=False):
    metrics, _ = call(port, "/api/v1/metrics")
    traffic = metrics.get("traffic", {}).get("total", {})
    cache = traffic.get("usage", {}).get("mask_cache")
    if isinstance(cache, dict):
        out = {k: cache.get(k) for k in CACHE_FIELDS}
        return out if all(type(v) is int for v in out.values()) else None
    if zero_if_empty and type(traffic.get("requests")) is int and traffic["requests"] == 0:
        return dict.fromkeys(CACHE_FIELDS, 0)
    return None


class Load:
    def __init__(self, args, port, mock, journal):
        self.args, self.port, self.mock, self.journal = args, port, mock, journal
        self.samples = {stream: [] for stream in STREAMS}
        self.failures, self.workers, self.stop = [], [], threading.Event()
        line = "Repeated synthetic instructions: summarize local reports without revealing any private details.\n"
        self.context = (line * math.ceil(args.context_bytes / len(line)))[:args.context_bytes]

    def proxy(self):
        response, timing = call(self.port, PROXY, {"model": "fixture-model", "stream": False,
            "messages": [{"role": "system", "content": self.context},
                         {"role": "user", "content": "Report the fixture status."}]}, timeout=TRAFFIC_TIMEOUT)
        if response.get("choices", [{}])[0].get("message", {}).get("content") != "Synthetic reply.":
            raise RuntimeError("proxy did not return the fixture reply")
        return response, timing

    def sweep(self, stream, operation_fn, pause):
        try:
            while not self.stop.is_set() and now_ms() < self.bounds[1]:
                self.samples[stream].append(operation_fn()[1])
                self.stop.wait(min(pause, max(0, self.bounds[1] - now_ms()) / 1000))
        except BaseException as error:
            self.failures.append((stream, error))
            self.stop.set()

    def check(self):
        if self.failures:
            stream, error = self.failures[0]
            raise RuntimeError(f"background benchmark failed: {stream} ({type(error).__name__})") from error

    def finish(self):
        self.stop.set()
        for worker in self.workers:
            worker.join(TRAFFIC_TIMEOUT + 1)
            if worker.is_alive():
                raise RuntimeError(f"background benchmark thread did not stop: {worker.name}")

    def wait(self):
        self.stop.wait(max(0, self.bounds[1] - now_ms()) / 1000)
        self.check()

    def __enter__(self):
        with self.mock.lock:
            self.mock_before = self.mock.mock_calls
        self.before = mask_cache(self.port, zero_if_empty=True)
        self.priming = self.proxy()[1]["body_ms"]
        with self.mock.lock:
            if self.mock.mock_calls != self.mock_before + 1:
                raise RuntimeError("priming did not reach the loopback mock")
        start = now_ms()
        self.bounds = start, start + self.args.traffic_seconds * 1000
        try:
            for stream, fn, pause in (
                ("proxy", self.proxy, self.args.proxy_interval),
                ("jobs_poll", lambda: call(self.port, JOBS, timeout=TRAFFIC_TIMEOUT), self.args.jobs_interval),
            ):
                worker = threading.Thread(target=self.sweep, args=(stream, fn, pause),
                                          daemon=True, name=f"benchmark-{stream}")
                worker.start()
                self.workers.append(worker)
        except BaseException:
            self.finish()
            raise
        return self

    def __exit__(self, _type, error, _tb):
        self.finish()
        if error is not None:
            return
        self.check()
        with self.mock.lock:
            mock_calls = self.mock.mock_calls - self.mock_before
        if mock_calls != len(self.samples["proxy"]) + 1:
            raise RuntimeError("successful proxy requests did not match the mock")
        after = mask_cache(self.port)
        cache = ({key: after[key] - self.before[key] for key in CACHE_FIELDS}
                 if after is not None and self.before is not None else None)
        self.result = {"traffic_window": {"start_ms": self.bounds[0], "end_ms": self.bounds[1]},
                       "priming_proxy_ms": self.priming, "worker_started": False,
                       "proxy_context_bytes": len(self.context),
                       "mask_cache_delta_including_priming_and_overrun":
                           cache if cache is not None and min(cache.values()) >= 0 else None,
                       "mock_calls_including_priming_and_overrun": mock_calls,
                       **{k: window_samples(v, self.bounds, self.journal) for k, v in self.samples.items()}}


def grouped(samples, fields):
    groups = {}
    for row in samples:
        key = (json.dumps(row["operation"], sort_keys=True), row["traffic_relation"],
               json.dumps(row.get("render"), sort_keys=True),
               tuple(row.get("observed_traffic", {}).get("streams", [])))
        groups.setdefault(key, []).append(row)
    return [{"operation": rows[0]["operation"], "traffic_relation": key[1],
             **({"render": rows[0]["render"]} if "render" in rows[0] else {}),
             "observed_traffic_streams": list(key[3]),
             **{field: percentiles([row[field] for row in rows if row[field] is not None])
                for field in fields}} for key, rows in groups.items()]


def verify_page(result, expected):
    if result["total"] != expected or result["offset"] != 0 or len(result["items"]) != min(expected, result["limit"]):
        raise RuntimeError("unexpected review result total, offset, or row count")


def measurement(samples, fields):
    return {"supported": True, "first_sample": samples[0], "samples": samples,
            "warm_by_operation": grouped(samples[1:], fields)}


def api_measure(port, status, limit, runs, expected, mode, journal, window):
    stable, snapshot = mode != "live", None
    if mode == "reuse":
        result, timing = review(port, status, limit)
        verify_page(result, expected)
        meta = operation(review_params(status, limit), result)
        journal.append(dict(timing, kind="api_snapshot_setup", operation=meta))
        snapshot = result.get("snapshot")
        if not snapshot:
            return {"supported": False, "requested_mode": mode, "operation": meta}
    samples = []
    for _ in range(runs):
        result, timing = review(port, status, limit, stable=stable, snapshot=snapshot)
        verify_page(result, expected)
        meta = operation(review_params(status, limit, stable=stable, snapshot=snapshot), result)
        row = dict(timing, operation=meta,
                   traffic_relation=traffic_relation(timing["start_ms"], timing["end_ms"], window))
        samples.append(row)
        journal.append(dict(row, kind="api_sample"))
    return dict(measurement(samples, API_FIELDS), requested_mode=mode)


# Programmatic clicks are not trusted interactions. Treat double-RAF DOM
# readiness as a test boundary, not an INP or display-presentation measure.
CLICK = """async (selector) => {
  const list = document.querySelector("#review-list");
  performance.clearResourceTimings();
  return await new Promise((resolve, reject) => {
    let busy = false, immediate, feedback;
    const began = performance.now();
    const cutoff = setTimeout(() => { observer.disconnect(); reject(new Error("review did not finish")); }, 55000);
    const observer = new MutationObserver(records => {
      if (list.getAttribute("aria-busy") === "true") { busy = true; return; }
      if (!busy && !records.some(record => record.oldValue === "true")) return;
      const dom = performance.now();
      clearTimeout(cutoff);
      observer.disconnect();
      requestAnimationFrame(() => requestAnimationFrame(() => {
        const rendered = performance.now();
        const response = performance.getEntriesByType("resource").filter(
          entry => entry.name.includes("/api/v1/ui/review?") && entry.startTime >= began);
        const resource = response.length === 1 ? response[0] : null;
        resolve({
          immediate, feedback_ms: feedback - began,
          virtual: !!list.querySelector(".table-spacer"),
          rows: list.querySelectorAll(".finding-value").length,
          window_navigation: !!list.querySelector(".review-window button:not([disabled])"),
          empty: !!list.querySelector(".empty-state"),
          error: !!document.querySelector("#review-result .review-load-error"),
          url: resource?.name ?? null,
          click_to_paint_ms: rendered - began,
          click_to_api_end_ms: resource ? resource.responseEnd - began : null,
          api_ttfb_ms: resource ? resource.responseStart - resource.requestStart : null,
          api_to_dom_ms: resource ? dom - resource.responseEnd : null,
          api_to_paint_ms: resource ? rendered - resource.responseEnd : null,
        });
      }));
    });
    observer.observe(list, {attributes:true, attributeOldValue:true, attributeFilter:["aria-busy"]});
    document.querySelector(selector).click();
    requestAnimationFrame(() => { feedback = performance.now(); });
    immediate = {busy:list.getAttribute("aria-busy") === "true",
      list_children:list.children.length,
      previous_rows:list.querySelectorAll(".finding-value").length,
      loading_marker:!!document.querySelector("#review-load-state:not([hidden])"),
      empty_marker:!!list.querySelector(".empty-state")};
  });
}"""


def valid_browser_rows(observed, api_rows):
    return observed["rows"] == api_rows or (0 < observed["rows"] < api_rows and (
        observed["window_navigation"] or observed.get("scroll_verified", False)))


def browser_measure(browser, port, status, limit, runs, expected, journal, window):
    base = f"http://{LOOPBACK}:{port}/"
    ctx = browser.new_context(viewport={"width": 1440, "height": 900}, locale="en-US",
                              service_workers="block")
    ctx.route("**/*", lambda route: route.continue_() if route.request.url.startswith(base) else route.abort())
    ctx.add_init_script(f"localStorage.setItem('kaponir-page-size', '{limit}')")
    try:
        page = ctx.new_page()
        page.goto(base + "ui/#overview", wait_until="load")
        page.wait_for_function("() => performance.getEntriesByType('resource').some(x=>x.name.includes('/api/v1/ui/info'))")
        page.evaluate("window.uiReady")
        options = page.locator("#review-size option").evaluate_all("(options) => options.map(option=>+option.value)")
        if limit not in options:
            return {"requested": limit, "supported": False, "offered": options,
                    "effective_limit": None, "request_snapshot": None}

        def navigate(selector, target, setup=False):
            def review_response(response):
                url = urlsplit(response.url)
                return url.path == REVIEW and response.request.method == "GET" and (
                    parse_qs(url.query).get("status") == [target])

            with page.expect_response(review_response, timeout=55000) as found:
                start = now_ms()
                row = page.evaluate(CLICK, selector)
                end = now_ms()
            response = found.value
            if row.pop("url") != response.url or not response.ok:
                raise RuntimeError("ambiguous review resource timing or invalid HTTP response")
            query = {k: v[-1] for k, v in parse_qs(urlsplit(response.url).query, keep_blank_values=True).items()}
            result = response.json()
            if not setup:
                verify_page(result, expected)
            meta = operation(query, result)
            if row["virtual"] and meta["rows"]:
                # Outside the timed interval: a partial DOM is only valid if a
                # real document scroll reaches the last API row and returns.
                page.evaluate("document.querySelector('#review-list').scrollIntoView({block:'end'})")
                visible = "key => !!document.getElementById('finding-'+key)"
                page.wait_for_function(visible, arg=result["items"][-1]["key"])
                page.evaluate("window.scrollTo(0,0)")
                page.wait_for_function(visible, arg=result["items"][0]["key"])
                row["scroll_verified"] = True
            if row["error"] or not valid_browser_rows(row, meta["rows"]) or row["empty"] != (meta["rows"] == 0):
                raise RuntimeError("browser did not render a valid fresh page")
            row.update(start_ms=start, end_ms=end, operation=meta,
                       render={"rendered_rows": row["rows"], "window_navigation": row["window_navigation"]},
                       traffic_relation=traffic_relation(start, end, window))
            journal.append(dict(row, kind="browser_history_setup" if setup else "browser_sample"))
            return row

        sidebar, history = "#sidebar [data-tab=review]", "#review-navigation [data-review-view=history]"
        if status == "history":
            navigate(sidebar, "pending", setup=True)
        samples = [navigate(sidebar if status == "pending" else history, status) for _ in range(runs)]
        return dict(measurement(samples, BROWSER_FIELDS), requested=limit, offered=options)
    finally:
        ctx.close()


def observed_traffic(row, intervals):
    amounts = {stream: overlap(row["start_ms"], row["end_ms"], spans) for stream, spans in intervals.items()}
    return {"streams": [stream for stream, duration in amounts.items() if duration > 0],
            "overlap_ms": {stream: round(duration, 3) for stream, duration in amounts.items()}}


def annotate_overlap(phase, paths, journal, traffic):
    # Only wholly in-window successful background HTTP requests are evidence
    # of actual overlap; a nominally scheduled phase is not.
    intended = {"proxy_jobs_only": STREAMS, "proxy_jobs_with_review": STREAMS}[phase]
    intervals = {stream: [(row["start_ms"], row["end_ms"]) for row in traffic[stream]["samples"]]
                 for stream in intended}
    bounds = tuple(traffic["traffic_window"][k] for k in ("start_ms", "end_ms"))
    for row in journal:
        row["traffic_relation"] = traffic_relation(row["start_ms"], row["end_ms"], bounds)
        row["observed_traffic"] = observed_traffic(row, intervals)
    for path in paths:
        measured = [(api, API_FIELDS) for api in path["api"]]
        if "browser" in path:
            measured.append((path["browser"], BROWSER_FIELDS))
        for result, fields in measured:
            if result["supported"]:
                for row in result["samples"]:
                    row["observed_traffic"] = observed_traffic(row, intervals)
                result["warm_by_operation"] = grouped(result["samples"][1:], fields)
    inside = [row for row in journal if row["kind"] in ("api_sample", "browser_sample")
              and row["traffic_relation"] == "inside_traffic_window"]
    per_stream = {}
    for stream, spans in intervals.items():
        matched = sum(stream in row["observed_traffic"]["streams"] for row in inside)
        reasons = ([] if spans else [f"no_{stream}_samples_in_window"])
        if phase == "proxy_jobs_with_review" and not matched:
            reasons.append(f"no_measured_review_overlap_with_{stream}_inside_window")
        per_stream[stream] = {"eligible": not reasons, "ineligible_reasons": reasons,
                              "complete_traffic_samples": len(spans), "overlapping_measured_review_samples": matched}
    return {"eligible": all(row["eligible"] for row in per_stream.values()),
            "ineligible_reasons": [reason for row in per_stream.values() for reason in row["ineligible_reasons"]],
            "by_stream": per_stream,
            "scheduled_review_samples_inside": len(inside),
            "overlapping_review_samples_inside": sum(bool(row["observed_traffic"]["streams"]) for row in inside),
            "overlapping_review_samples_by_stream": {
                stream: row["overlapping_measured_review_samples"] for stream, row in per_stream.items()}}


def phase_order(load, order):
    prefix, control, combined = ["review_only"], "proxy_jobs_only", "proxy_jobs_with_review"
    if not load:
        return prefix
    return prefix + {"balanced": [control, combined, combined, control],
                     "control-first": [control, combined], "concurrent-first": [combined, control]}[order]


def report_case(args, browser, port, pid, mock, phase, opened, closed):
    paths, journal = [], []
    statuses = () if phase == "proxy_jobs_only" else (("pending", opened), ("history", closed))
    with Resources(pid) as resources:
        with (nullcontext() if phase == "review_only" else Load(args, port, mock, journal)) as traffic:
            window = traffic.bounds if traffic else None
            for status, expected in statuses:
                for limit in args.limits:
                    if traffic:
                        traffic.check()
                    path = {"status": status, "requested_limit": limit, "api": [
                        api_measure(port, status, limit, args.runs, expected, mode, journal, window)
                        for mode in args.snapshot_modes]}
                    if browser:
                        path["browser"] = browser_measure(browser, port, status, limit, args.runs,
                                                          expected, journal, window)
                    paths.append(path)
            if traffic:
                traffic.wait()
    result = {"phase": phase, "open": opened, "handled": closed, "paths": paths,
              "review_windows": journal, "resources": resources.result,
              "review_only_comparison": REVIEW_ONLY_DESIGN}
    if traffic:
        traffic.result["journal_scheduled_window_overlap_ms"] = round(overlap(
            *traffic.bounds, [(row["start_ms"], row["end_ms"]) for row in journal]), 3)
        traffic.result["comparison"] = annotate_overlap(phase, paths, journal, traffic.result)
        result["traffic"] = traffic.result
    return result


def separated_ints(value):
    try:
        values = list(dict.fromkeys(int(item) for item in value.split(",") if item))
    except ValueError as error:
        raise argparse.ArgumentTypeError("use comma-separated positive integers") from error
    if any(value < 1 for value in values):
        raise argparse.ArgumentTypeError("use positive integers")
    return values


def parse_args(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--chromium", type=Path, help="optional explicit Chromium executable")
    parser.add_argument("--no-browser", action="store_true")
    parser.add_argument("--profile", choices=["standard", "mixed-origin", "regex-heavy"], default="standard",
                        help="Use a fixed 7470 handled + 500 open profile instead of sizes and empty-history")
    parser.add_argument("--sizes", type=separated_ints, default=[50, 500, 1500, 4200],
                        help="total rows of mixed fixtures (half handled); empty skips")
    parser.add_argument("--empty-history", type=int, default=4200, help="empty queue with this history size; 0 skips")
    parser.add_argument("--limits", type=separated_ints, default=[250, 500, 1000])
    parser.add_argument("--runs", type=int, default=5, help="per operation, including first sample")
    parser.add_argument("--snapshot-modes", nargs="+", choices=["live", "fresh", "reuse"],
                        default=["live", "fresh", "reuse"])
    parser.add_argument("--load", choices=["off", "largest", "all"], default="largest")
    parser.add_argument("--load-order", choices=["balanced", "control-first", "concurrent-first"], default="balanced")
    parser.add_argument("--traffic-seconds", type=float, default=15.0)
    parser.add_argument("--proxy-interval", type=float, default=0.05)
    parser.add_argument("--jobs-interval", type=float, default=0.3)
    parser.add_argument("--context-bytes", type=int, default=16384)
    parser.add_argument("--revision", help="declared source label, not independently verified")
    parser.add_argument("--output", type=Path, help="write JSON report incrementally")
    args = parser.parse_args(argv)
    if (not args.binary.is_file() or args.runs < 2 or not args.limits or args.empty_history < 0
            or args.context_bytes < 1 or not (args.sizes or args.empty_history or args.profile != "standard")):
        parser.error("need a binary, fixture, limits and at least two runs")
    if not (0 < args.traffic_seconds <= threading.TIMEOUT_MAX
            and 0 <= args.proxy_interval <= threading.TIMEOUT_MAX
            and 0 <= args.jobs_interval <= threading.TIMEOUT_MAX):
        parser.error("traffic window must be finite and positive; pauses must be finite and nonnegative")
    if len(set(args.snapshot_modes)) != len(args.snapshot_modes):
        parser.error("snapshot modes must not be duplicated")
    return args


def main():
    args = parse_args()
    config = {"platform": platform.platform(), "hardware": hardware_snapshot(), "runs": args.runs,
              "limits": args.limits, "snapshot_modes": args.snapshot_modes, "load_order": args.load_order,
              "traffic_window_s": args.traffic_seconds, "proxy_pause_s": args.proxy_interval,
              "jobs_pause_s": args.jobs_interval, "p95_min_samples": MIN_P95_SAMPLES,
              "review_only_comparison": REVIEW_ONLY_DESIGN}
    report = {"config": config, "status": "in_progress", "cases": []}

    def save():
        if args.output:
            args.output.write_text(json.dumps(report, indent=2, allow_nan=False) + "\n")

    save()
    with ExitStack() as stack:
        binary, config["binary"] = stack.enter_context(pinned_binary(args.binary, args.revision))
        mock = stack.enter_context(http.server.ThreadingHTTPServer((LOOPBACK, 0), Mock))
        mock.lock, mock.mock_calls = threading.Lock(), 0
        worker = threading.Thread(target=mock.serve_forever, daemon=True)
        worker.start()
        stack.callback(worker.join)
        stack.callback(mock.shutdown)
        browser = None
        if not args.no_browser:
            try:
                from playwright.sync_api import sync_playwright
            except ImportError:
                raise SystemExit("Install Playwright/Chromium, or pass --no-browser.") from None
            pw = stack.enter_context(sync_playwright())
            browser = pw.chromium.launch(executable_path=str(args.chromium.resolve()) if args.chromium else None,
                args=["--disable-background-networking", "--no-proxy-server",
                      "--host-resolver-rules=MAP * ~NOTFOUND, EXCLUDE 127.0.0.1"])
            stack.callback(browser.close)
            config["chromium"] = browser.version
        save()

        def cases(buckets):
            with environment(binary, mock.server_port) as (port, pid):
                fixture = Fixture(port)
                for label, opened, closed, load in buckets:
                    print(f"seed {label}: {opened} open, {closed} handled", file=sys.stderr, flush=True)
                    if args.profile == "standard":
                        fixture.prepare(opened, closed)
                    else:
                        fixture.community(args.profile)
                    order = phase_order(load, args.load_order)
                    for index, phase in enumerate(order, 1):
                        result = report_case(args, browser, port, pid, mock, phase, opened, closed)
                        result.update(fixture=label, phase_index=index, phase_order=order)
                        if args.profile != "standard" and index == len(order):
                            result["refresh"] = fixture.verify_refresh()
                        report["cases"].append(result)
                        save()
                        print(json.dumps(result, separators=(",", ":"), allow_nan=False), flush=True)

        if args.profile != "standard":
            cases([(args.profile, 500, 7470, args.load != "off")])
        elif args.sizes:
            cases([(f"mixed-{n}", n - n // 2, n // 2,
                   args.load == "all" or (args.load == "largest" and n == max(args.sizes)))
                   for n in sorted(args.sizes)])
        if args.profile == "standard" and args.empty_history:
            cases([(f"empty-pending-{args.empty_history}", 0, args.empty_history, args.load != "off")])
    invalid = any(not case["traffic"]["comparison"]["eligible"] for case in report["cases"] if "traffic" in case)
    report["status"] = "completed_with_ineligible_load_phases" if invalid else "completed"
    save()


if __name__ == "__main__":
    main()
