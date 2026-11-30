#!/usr/bin/env python3
"""Measure COSMIC Files search on an isolated, synthetic X11 desktop."""
import argparse
import csv
from collections import defaultdict
from contextlib import contextmanager
from datetime import datetime
import hashlib
import io
import json
import math
import os
from pathlib import Path
import platform
import re
import select
import shutil
import signal
import statistics
import subprocess
import tempfile
import threading
import time

from PIL import Image
from Xlib import X, XK, Xatom, display
from Xlib.ext import xtest


FIXTURE_VERSION = 1
SCREEN = (1440, 1000)
# First result rows and search status. The query input and sidebar are outside this crop.
CROP = (300, 85, 710, 466)
TRACE = re.compile(
    r"(?P<clock>\d{4}-\d{2}-\d{2}T[\d:.]+Z)\s+TRACE\s+search "
    r"(?P<event>input|schedule|worker acquired|apply|update|finish) generation=(?P<generation>\d+)"
    r"(?P<details>.*)"
)
DURATION = re.compile(r"elapsed=(\d+(?:\.\d+)?)(ns|µs|ms|s)")
PHASE = re.compile(r"phase=(\w+)")
MATCHES = re.compile(r"matched=(\d+)")
SHOWN = re.compile(r"visible=(\d+)")
TIER = re.compile(r"first_tier=Some\((\w+)\)")
SOURCE = re.compile(r"\bsource=(\w+)")
INDEX_REBUILT = re.compile(r"TRACE\s+search index rebuilt entries=(\d+) directories=(\d+) estimated_bytes=(\d+)")
UNITS_NS = {"ns": 1, "µs": 1_000, "ms": 1_000_000, "s": 1_000_000_000}
TERMINAL = {"Complete", "Partial", "Stopped", "Inaccessible", "Unavailable"}
CASES = (
    ("older-exact", "budget", 222, "ExactName", lambda word: word.startswith("budget")),
    ("separated-words", "budget final", 1, "AllTokens", lambda word: word.startswith("fy2026-budget")),
)
EXPECTED_WORD = {"older-exact": "budget", "separated-words": "fy2026-budget-final.ods"}


def fixture(root, noise):
    for folder in ("old", "finance"):
        (root / folder).mkdir(parents=True)
    older = root / "old" / "budget"
    older.touch()
    os.utime(older, (946684800, 946684800))
    for number in range(220):
        (root / "finance" / f"budget-scratch-{number:03d}.txt").touch()
    (root / "finance" / "FY2026-budget-final.ods").touch()
    for number in range(noise):
        folder = root / f"documents-{number % 100:02d}"
        if number < 100:
            folder.mkdir()
        (folder / f"document-{number:06d}.txt").touch()
    sentinel = root.parent / "out-of-scope"
    sentinel.mkdir()
    (sentinel / "budget").touch()


def wait_for(callback, purpose, timeout=10):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        value = callback()
        if value:
            return value
        time.sleep(0.008)
    raise RuntimeError(f"Timed out waiting for {purpose}")


def stop_process(process, group=False):
    if process.poll() is not None:
        return
    try:
        if group:
            os.killpg(process.pid, signal.SIGTERM)
        else:
            process.terminate()
        process.wait(timeout=3)
    except subprocess.TimeoutExpired:
        if group:
            os.killpg(process.pid, signal.SIGKILL)
        else:
            process.kill()
        process.wait()
    except ProcessLookupError:
        pass


@contextmanager
def xvfb(executable, environment):
    read_fd, write_fd = os.pipe()
    size = f"{SCREEN[0]}x{SCREEN[1]}x24"
    process = subprocess.Popen(
        [executable, "-displayfd", str(write_fd), "-screen", "0", size, "-nolisten", "tcp"],
        env=environment, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
        pass_fds=(write_fd,),
    )
    os.close(write_fd)
    try:
        if not select.select([read_fd], [], [], 10)[0]:
            raise RuntimeError("Xvfb did not start")
        number = os.read(read_fd, 32).strip()
        if not number.isdigit():
            raise RuntimeError("Xvfb failed to provide a display")
        yield f":{number.decode()}"
    finally:
        os.close(read_fd)
        stop_process(process)


def child_environment(work, enable_index=False):
    env = os.environ.copy()
    for name in (
        "DISPLAY", "WAYLAND_DISPLAY", "WAYLAND_SOCKET", "DBUS_SESSION_BUS_ADDRESS",
        "AT_SPI_BUS_ADDRESS", "ATSPI_BUS_ADDRESS", "WINDOWID", "DESKTOP_STARTUP_ID",
        "XAUTHORITY", "WINIT_X11_SCALE_FACTOR", "COSMIC_FILES_SEARCH_INDEX_ROOTS",
    ):
        env.pop(name, None)
    for kind in ("CACHE", "CONFIG", "DATA", "STATE", "RUNTIME"):
        path = work / kind.lower()
        path.mkdir(mode=0o700)
        suffix = "DIR" if kind == "RUNTIME" else "HOME"
        env[f"XDG_{kind}_{suffix}"] = str(path)
    env.update(
        XDG_SESSION_TYPE="x11", LANG="C.UTF-8", LC_ALL="C.UTF-8",
        GIO_USE_VFS="local", GIO_USE_VOLUME_MONITOR="unix",
        GSETTINGS_BACKEND="memory", LIBGL_ALWAYS_SOFTWARE="1", NO_COLOR="1",
        DBUS_SYSTEM_BUS_ADDRESS=f"unix:path={work / 'runtime' / 'no-system-bus'}",
        RUST_LOG="cosmic_files::tab=trace,cosmic_files::scan::search=trace",
    )
    if enable_index:
        env["COSMIC_FILES_SEARCH_INDEX_ROOTS"] = str(work / "S1-fixture")
    return env


def clock_ns(iso):
    return round(datetime.fromisoformat(iso.replace("Z", "+00:00")).timestamp() * 1e9)


def value(pattern, line, convert=str):
    result = pattern.search(line)
    return convert(result[1]) if result else None


class Trace:
    def __init__(self, stdout):
        self.events = []
        self.index_builds = []
        threading.Thread(target=self.read, args=(stdout,), daemon=True).start()

    def read(self, stdout):
        for line in stdout:
            rebuilt = INDEX_REBUILT.search(line)
            if rebuilt:
                elapsed = DURATION.search(line)
                self.index_builds.append({
                    "entries": int(rebuilt[1]), "directories": int(rebuilt[2]),
                    "estimated_bytes": int(rebuilt[3]),
                    "elapsed_ms": float(elapsed[1]) * UNITS_NS[elapsed[2]] / 1e6,
                })
            raw = TRACE.search(line)
            if not raw:
                continue
            details = raw["details"]
            elapsed = DURATION.search(details)
            self.events.append({
                "event": raw["event"],
                "generation": int(raw["generation"]),
                "clock_ns": clock_ns(raw["clock"]),
                "elapsed_ns": round(float(elapsed[1]) * UNITS_NS[elapsed[2]]) if elapsed else None,
                "phase": value(PHASE, details),
                "matched": value(MATCHES, details, int),
                "shown": value(SHOWN, details, int),
                "tier": value(TIER, details),
                "source": value(SOURCE, details),
            })


class Desktop:
    def __init__(self, env, clipboard):
        self.env = env
        self.clipboard = clipboard
        self.display = display.Display(env["DISPLAY"])
        self.root = self.display.screen().root
        self.selection = self.display.intern_atom("CLIPBOARD")
        self.name = self.display.intern_atom("_NET_WM_NAME")
        self.utf8 = self.display.intern_atom("UTF8_STRING")

    def title(self, window):
        # One request avoids a second property read racing a shorter title.
        title = window.get_property(self.name, self.utf8, 0, 256)
        return title.value.decode(errors="replace") if title else ""

    def find_window(self):
        return wait_for(
            lambda: next((w for w in self.root.query_tree().children
                          if "S1-fixture" in self.title(w)), None),
            "the synthetic fixture window",
        )

    def key(self, key, modifiers=()):
        codes = [self.display.keysym_to_keycode(XK.string_to_keysym(name))
                 for name in (*modifiers, key)]
        before = time.time_ns()
        for code in codes:
            xtest.fake_input(self.display, X.KeyPress, code)
        for code in reversed(codes):
            xtest.fake_input(self.display, X.KeyRelease, code)
        self.display.sync()
        return before

    @contextmanager
    def clip(self, text):
        process = subprocess.Popen(
            [self.clipboard, "-in", "-selection", "clipboard", "-quiet"],
            env=self.env, stdin=subprocess.PIPE, stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )
        try:
            process.stdin.write(text.encode())
            process.stdin.close()
            wait_for(lambda: self.display.get_selection_owner(self.selection),
                     "the isolated clipboard")
            yield
        finally:
            stop_process(process)

    def pixels(self):
        return self.root.get_image(*CROP, X.ZPixmap, 0xFFFFFFFF).data


def app_process(window, desktop):
    atom = desktop.display.intern_atom("_NET_WM_PID")
    result = window.get_full_property(atom, Xatom.CARDINAL)
    if result is None:
        raise RuntimeError("The fixture window did not identify its process")
    return Path(f"/proc/{result.value[0]}")


def process_stats(proc):
    fields = (proc / "stat").read_text().rsplit(") ", 1)[1].split()
    ticks = int(fields[11]) + int(fields[12])
    status = (proc / "status").read_text()
    peak = re.search(r"^VmHWM:\s+(\d+)", status, re.M)
    rss = re.search(r"^VmRSS:\s+(\d+)", status, re.M)
    return ticks, int(peak[1]) if peak else None, int(rss[1]) if rss else None


def wait_ready(desktop, window, browse_title):
    desktop.key("Escape")
    wait_for(lambda: desktop.title(window) == browse_title, "search to close")
    time.sleep(0.06)
    browse = desktop.pixels()
    desktop.key("f", ("Control_L",))
    wait_for(lambda: desktop.pixels() != browse, "the search controls to paint")
    time.sleep(0.08)


def first(events, predicate, purpose):
    for event in events:
        if predicate(event):
            return event
    raise RuntimeError(f"No trace for {purpose}")


def digest(data):
    return hashlib.blake2s(data, digest_size=16).hexdigest()


def sample(desktop, trace, proc, frames, baseline, expected, interval):
    mark = len(trace.events)
    baseline_id = digest(baseline)
    samples = []
    previous = baseline_id
    ticks_before, _, _ = process_stats(proc)
    dispatch = desktop.key("v", ("Control_L",))
    dispatch_returned = time.time_ns()
    deadline = time.monotonic() + 10
    finished = None
    while time.monotonic() < deadline:
        before = time.monotonic()
        frame = desktop.pixels()
        painted = time.time_ns()
        identity = digest(frame)
        if identity != previous:
            if identity not in frames:
                frames[identity] = frame
            samples.append((painted, identity))
            previous = identity
        terminal = next(
            (event for event in trace.events[mark:]
             if event["event"] == "apply" and event["phase"] in TERMINAL),
            None,
        )
        if terminal and finished is None:
            finished = time.monotonic()
        if finished and time.monotonic() - finished >= 0.10:
            break
        time.sleep(max(0, interval - (time.monotonic() - before)))
    if finished is None:
        raise RuntimeError("Timed out waiting for terminal UI search results")
    events = [event for event in trace.events[mark:]
              if event["generation"] == terminal["generation"]]
    if terminal["phase"] != "Complete" or terminal["matched"] != expected or terminal["shown"] != min(expected, 200):
        raise RuntimeError("The fixture result counts or completion state diverged")
    ticks_after, _, _ = process_stats(proc)
    return events, samples, dispatch, dispatch_returned, ticks_after - ticks_before


def cancel_check(desktop, window, browse_title, trace):
    mark = len(trace.events)
    sent = desktop.key("v", ("Control_L",))
    scheduled = wait_for(
        lambda: next((item for item in trace.events[mark:] if item["event"] == "schedule"), None),
        "the canceled query to be scheduled",
    )
    escaped = desktop.key("Escape")
    wait_for(lambda: desktop.title(window) == browse_title, "Escape to restore browsing")
    time.sleep(0.32)
    events = [item["event"] for item in trace.events[mark:]
              if item["generation"] == scheduled["generation"]]
    passed = not any(event in ("apply", "worker acquired") for event in events)
    if not passed:
        raise RuntimeError("An Escape during debounce reached the worker or applied results")
    return {
        "mode": "escape_after_schedule_before_worker",
        "dispatch_to_escape_ms": (escaped - sent) / 1e6,
        "worker_acquired": False, "obsolete_result_applied": False,
    }


def frame_words(image, command):
    output = subprocess.run(
        [command, "stdin", "stdout", "-l", "eng", "--psm", "11", "tsv"],
        input=png(image), stdout=subprocess.PIPE,
        stderr=subprocess.DEVNULL, check=True,
    ).stdout.decode()
    return [(int(row["top"]) + CROP[1], row["text"].casefold())
            for row in csv.DictReader(io.StringIO(output), delimiter="\t")
            if row["text"] and float(row["conf"]) > 15]


def png(image):
    buf = io.BytesIO()
    image.save(buf, format="PNG")
    return buf.getvalue()


def decode_frame(pixels):
    return Image.frombytes("RGB", CROP[2:], pixels, "raw", "BGRX")


def scored_sample(raw, words, relevant, result_word, expected_tier):
    events, frames, dispatch, dispatched, ticks = raw
    schedule = first(events, lambda item: item["event"] == "schedule", "worker acknowledgement")
    worker = first(events, lambda item: item["event"] == "worker acquired", "worker start")
    applied = [item for item in events if item["event"] == "apply"]
    result = first(applied, lambda item: item["shown"], "first result applied")
    top = first(applied, lambda item: item["tier"] == expected_tier, "first relevant result applied")
    complete = first(applied, lambda item: item["phase"] == "Complete", "completed results applied")
    input_event = next((item for item in events if item["event"] == "input"), None)
    started = input_event["clock_ns"] if input_event else worker["clock_ns"] - worker["elapsed_ns"]

    def ms(timestamp):
        return round((timestamp - dispatch) / 1e6, 3) if timestamp is not None else None

    def first_paint(predicate):
        return next(((stamp, frame) for stamp, frame in frames
                     if any(predicate(y, word) for y, word in words.get(frame, ()))), (None, None))

    row, _ = first_paint(lambda y, word: y >= 245 and result_word(word))
    match, proof = first_paint(lambda y, word: y >= 245 and word == relevant)
    ack, _ = first_paint(lambda y, word: y < 245 and word.startswith("searching"))
    if words and (row is None or match is None):
        raise RuntimeError(f"OCR did not confirm the expected result for {relevant}")
    return {
        "input_roundtrip_ms": ms(dispatched),
        "ui_input_processed_ms": ms(started),
        "ui_input_processed_observed": input_event is not None,
        "search_ack_schedule_ms": ms(schedule["clock_ns"]),
        "worker_acquired_ms": ms(worker["clock_ns"]),
        "first_result_applied_ms": ms(result["clock_ns"]),
        "first_relevant_applied_ms": ms(top["clock_ns"]),
        "completion_applied_ms": ms(complete["clock_ns"]),
        "first_changed_software_frame_ms": ms(frames[0][0]) if frames else None,
        "painted_ack_ms": ms(ack),
        "first_painted_result_ms": ms(row),
        "first_painted_relevant_ms": ms(match),
        "shown": complete["shown"],
        "matched": complete["matched"],
        "source": complete["source"],
        "process_cpu_ms": ticks * 1_000 / os.sysconf("SC_CLK_TCK"),
    }, proof


def statistics_by_case(samples):
    result = {}
    for case, runs in samples.items():
        metrics = {}
        for key in runs[0]:
            if not key.endswith(("_ms", "_inferred")):
                continue
            observed = sorted(run[key] for run in runs if run[key] is not None)
            if observed:
                metrics[key] = {
                    "n": len(observed), "p50": round(statistics.median(observed), 3),
                    "p95": observed[math.ceil(len(observed) * .95) - 1],
                }
        result[case] = metrics
    return result


def mount_type(path):
    output = subprocess.run(
        ["findmnt", "--noheadings", "--target", str(path), "--output", "FSTYPE"],
        check=True, capture_output=True, text=True,
    )
    return output.stdout.strip()


def measure(args, work):
    root = work / "S1-fixture"
    fixture(root, args.noise)
    filesystem = mount_type(root)
    env = child_environment(work, args.index)
    frames = {}
    runs = defaultdict(list)
    edited = None
    with xvfb(args.xvfb, env) as name:
        env["DISPLAY"] = name
        app = subprocess.Popen(
            ["dbus-run-session", "--", str(args.binary), str(root)],
            env=env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True,
            start_new_session=True,
        )
        try:
            trace = Trace(app.stdout)
            desktop = Desktop(env, args.xclip)
            window = desktop.find_window()
            window.configure(x=0, y=0, width=SCREEN[0], height=SCREEN[1], stack_mode=X.Above)
            wait_for(lambda: window.get_attributes().map_state == X.IsViewable,
                     "the fixture window to become viewable")
            window.set_input_focus(X.RevertToParent, X.CurrentTime)
            desktop.display.sync()
            browse_title = desktop.title(window)
            proc = app_process(window, desktop)
            time.sleep(0.35)
            for _ in range(args.samples):
                for case, query, count, _tier, _word in CASES:
                    wait_ready(desktop, window, browse_title)
                    baseline = desktop.pixels()
                    with desktop.clip(query):
                        runs[case].append(
                            sample(desktop, trace, proc, frames, baseline, count, args.interval_ms / 1e3)
                        )
            wait_ready(desktop, window, browse_title)
            if args.index:
                previous = root / "finance" / "FY2026-budget-final.ods"
                previous.rename(previous.with_name("budget-archive.ods"))
                previous.with_name("FY2028-budget-final.ods").touch()
                with desktop.clip("budget final"):
                    edited = sample(desktop, trace, proc, frames, desktop.pixels(), 1, args.interval_ms / 1e3)
                wait_ready(desktop, window, browse_title)
            with desktop.clip("never-match"):
                canceled = cancel_check(desktop, window, browse_title, trace)
            idle_ticks, _, _ = process_stats(proc)
            idle_start = time.monotonic()
            time.sleep(1)
            end_ticks, peak_rss, idle_rss = process_stats(proc)
            idle = {
                "interval_ms": (time.monotonic() - idle_start) * 1_000,
                "process_cpu_ms": (end_ticks - idle_ticks) * 1_000 / os.sysconf("SC_CLK_TCK"),
                "rss_kib": idle_rss,
            }
        finally:
            stop_process(app, group=True)

    words = {} if args.trace_only else {
        key: frame_words(decode_frame(raw), args.tesseract) for key, raw in frames.items()
    }
    results = {}
    for case, _query, _count, tier, result_word in CASES:
        results[case] = []
        for number, raw in enumerate(runs[case], 1):
            scored, proof = scored_sample(raw, words, EXPECTED_WORD[case], result_word, tier)
            results[case].append(scored)
            if number == 1 and args.evidence and proof:
                decode_frame(frames[proof]).save(args.evidence / f"{case}-first-relevant.png")
    freshness = None
    if edited:
        freshness, proof = scored_sample(edited, words, "fy2028-budget-final.ods",
                                         lambda word: word.startswith("fy2028-budget"), "AllTokens")
        if not results["separated-words"][0]["source"] == "Indexed" or freshness["source"] != "DirectIndexRebuild":
            raise RuntimeError("The requested index was not reused and rebuilt after a filesystem change")
        if args.evidence and proof:
            decode_frame(frames[proof]).save(args.evidence / "renamed-coverage.png")
    return filesystem, canceled, peak_rss, idle, trace.index_builds, freshness, results


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=lambda value: Path(value).resolve(), required=True)
    parser.add_argument("--commit", required=True, help="Full Git commit checked out for the build")
    parser.add_argument("--dirty", action="store_true", help="The build included working-tree changes")
    parser.add_argument("--features", nargs="+", required=True, help="Features used to build this artifact, or default")
    parser.add_argument("--profile", default="release", choices=("release", "debug"))
    parser.add_argument("--samples", type=int, default=30)
    parser.add_argument("--noise", type=int, default=0, help="Add up to 90,000 nonmatching filenames")
    parser.add_argument("--interval-ms", type=float, default=15)
    parser.add_argument("--xvfb", default="Xvfb")
    parser.add_argument("--xclip", default="xclip")
    parser.add_argument("--tesseract", default="tesseract")
    parser.add_argument("--index", action="store_true")
    parser.add_argument("--trace-only", action="store_true")
    parser.add_argument("--evidence", type=Path, help="Optional sanitized synthetic result crops")
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    if not re.fullmatch(r"[0-9a-f]{40}", args.commit):
        parser.error("--commit must be a full lowercase Git object ID")
    if any(not re.fullmatch(r"[\w+-]+", flag) for flag in args.features):
        parser.error("Features must be individual Cargo feature names")
    if args.samples < 1 or not math.isfinite(args.interval_ms) or args.interval_ms <= 0:
        parser.error("Sample count and interval must be positive")
    if not 0 <= args.noise <= 90_000:
        parser.error("--noise must be between 0 and 90000")
    executables = [args.xvfb, args.xclip, "dbus-run-session", "findmnt"]
    if not args.trace_only:
        executables.append(args.tesseract)
    for executable in executables:
        if not shutil.which(executable):
            parser.error(f"Required executable unavailable: {Path(executable).name}")
    if args.evidence:
        args.evidence.mkdir(parents=True, exist_ok=True)

    with args.binary.open("rb") as binary:
        binary_hash = hashlib.file_digest(binary, "sha256").hexdigest()
    with tempfile.TemporaryDirectory(prefix="cosmic-s1-") as temporary:
        filesystem, canceled, peak_rss, idle, index_builds, freshness, samples = measure(args, Path(temporary))
    model = re.search(r"^model name\s*:\s*(.+)$", Path("/proc/cpuinfo").read_text(), re.M)
    report = {
        "schema": 1, "fixture_version": FIXTURE_VERSION, "commit": args.commit,
        "dirty_build": args.dirty,
        "features": args.features, "binary_sha256": binary_hash, "profile": args.profile,
        "platform": {"architecture": platform.machine(), "kernel": platform.release(),
                     "logical_cpus": os.cpu_count(), "cpu_model": model[1] if model else None,
                     "allowed_cpus": len(os.sched_getaffinity(0)),
                     "filesystem": filesystem},
        "method": {"display": "private Xvfb X11, software GL requested",
                   "input": "isolated clipboard, injected Ctrl+V",
                   "cache": "same application process, interleaved repeated queries",
                   "frame_poll_ms": args.interval_ms, "paint_ocr": not args.trace_only,
                   "index_requested": args.index, "nonmatching_filenames": args.noise},
        "app_peak_rss_kib": peak_rss, "app_idle": idle, "cancellation": canceled,
        "index_rebuilds": index_builds, "freshness": freshness,
        "latency": statistics_by_case(samples), "samples": samples,
    }
    with args.output.open("x") as output:
        json.dump(report, output, indent=2)
        output.write("\n")


if __name__ == "__main__":
    main()
