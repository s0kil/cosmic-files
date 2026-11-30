#!/usr/bin/env python3
"""Exercise COSMIC Files context menus in a private X11 or nested Wayland session."""

import argparse
import csv
import io
import os
from pathlib import Path
import re
import runpy
import subprocess
import tempfile
import time

from PIL import Image, ImageChops
from Xlib.ext import xtest


HELPER = runpy.run_path(str(Path(__file__).with_name("measure-search-gui.py")))
X = HELPER["X"]
WIDTH, HEIGHT = 1180, 850
ALPHA = (370, 172)
BETA = (370, 223)
OUTSIDE = (1000, 85)
# Below the folder rows and inside the area previously obscured by the menu.
LIST_SAMPLE = (570, 325, 670, 575)


def visible_window(desktop):
    for window in reversed(desktop.root.query_tree().children):
        if (window.get_attributes().map_state == X.IsViewable
                and window.get_geometry().width >= 600):
            return window
    return None


def menu_label(ocr, screenshot, label, region=None):
    if region:
        screenshot = screenshot.crop(region)
    offset_x, offset_y = region[:2] if region else (0, 0)
    image = io.BytesIO()
    screenshot.save(image, format="PNG")
    result = subprocess.run(
        [ocr, "stdin", "stdout", "--psm", "11", "tsv"],
        input=image.getvalue(), stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
        check=True, timeout=15, env={**os.environ, "OMP_THREAD_LIMIT": "1"},
    )
    lines = {}
    for word in csv.DictReader(io.StringIO(result.stdout.decode()), delimiter="\t",
                               quoting=csv.QUOTE_NONE):
        if not word["text"].strip():
            continue
        key = (word["block_num"], word["par_num"], word["line_num"])
        lines.setdefault(key, []).append(word)
    needle = label.casefold().split()
    for words in lines.values():
        tokens = [word["text"].casefold().strip("?!.,:") for word in words]
        for index in range(len(words) - len(needle) + 1):
            if tokens[index:index + len(needle)] == needle:
                first, last = words[index], words[index + len(needle) - 1]
                return (
                    offset_x + (int(first["left"]) + int(last["left"])
                                + int(last["width"])) // 2,
                    offset_y + int(first["top"]) + int(first["height"]) // 2,
                )
    return None


def verify(args, work):
    fixture = work / "menu-fixture"
    fixture.mkdir(parents=True)
    for name in ("Folder-alpha", "Folder-beta", "Folder-gamma"):
        (fixture / name).mkdir()
    for number in range(20):
        (fixture / f"test-row-{number:02}.txt").write_text("generated fixture\n")

    env = HELPER["child_environment"](work)
    env["HOME"] = str(work)
    processes = []
    with HELPER["xvfb"](args.xvfb, env) as display:
        env["DISPLAY"] = display

        def start(command, name, environment):
            with (work / name).open("w") as log:
                process = subprocess.Popen(
                    command, env=environment, stdout=log, stderr=subprocess.STDOUT,
                    start_new_session=True,
                )
            processes.append(process)
            return process

        try:
            app_env = env.copy()
            if args.weston:
                start([args.weston, "--backend=x11", "--renderer=pixman", "--shell=kiosk",
                       "--no-config", "--idle-time=0", f"--width={WIDTH}", f"--height={HEIGHT}",
                       "--socket=cosmic-menu-test"], "weston.log", env)
                HELPER["wait_for"](lambda: (work / "runtime/cosmic-menu-test").is_socket(),
                                   "private Wayland compositor")
                app_env.pop("DISPLAY")
                app_env.update(XDG_SESSION_TYPE="wayland", WAYLAND_DISPLAY="cosmic-menu-test",
                               WAYLAND_DEBUG="client")
            app = start(["dbus-run-session", "--", args.binary, str(fixture)], "app.log", app_env)
            desktop = HELPER["Desktop"](env, "/usr/bin/xclip")
            window = HELPER["wait_for"](lambda: visible_window(desktop), "test window")
            if args.weston:
                window.configure(x=0, y=0)
            else:
                window.configure(x=0, y=0, width=WIDTH, height=HEIGHT)
            window.set_input_focus(X.RevertToParent, X.CurrentTime)
            desktop.display.sync()

            def frame(label=None):
                raw = desktop.root.get_image(0, 0, WIDTH, HEIGHT, X.ZPixmap, 0xffffffff)
                shot = Image.frombytes("RGB", (WIDTH, HEIGHT), raw.data, "raw", "BGRX")
                if label:
                    shot.save(work / f"{label}.png")
                return shot

            def move(point):
                xtest.fake_input(desktop.display, X.MotionNotify, x=point[0], y=point[1])
                desktop.display.sync()

            def click(point, button=1):
                move(point)
                time.sleep(.24)
                xtest.fake_input(desktop.display, X.ButtonPress, button)
                desktop.display.sync()
                time.sleep(.14)
                xtest.fake_input(desktop.display, X.ButtonRelease, button)
                desktop.display.sync()

            def text(label, region=None, capture=None):
                return menu_label(args.tesseract, frame(capture), label, region)

            def await_text(label, region=None, capture=None):
                try:
                    return HELPER["wait_for"](lambda: text(label, region, capture), label, timeout=12)
                except RuntimeError:
                    frame(f"missing-{re.sub(r'[^a-z0-9]+', '-', label.casefold()).strip('-')}")
                    raise

            def window_title():
                if not args.weston:
                    return desktop.title(window)
                titles = re.findall(r'xdg_toplevel#\d+\.set_title\("([^"]*)"\)',
                                    (work / "app.log").read_text(errors="replace"))
                return titles[-1] if titles else ""

            def dismiss_and_check(label, dismiss):
                dismiss()

                def listing_repainted():
                    area = frame(label).crop(LIST_SAMPLE)
                    diff = ImageChops.difference(area, underlying).getbbox()
                    return diff is None

                HELPER["wait_for"](listing_repainted, f"unobscured listing after {label}",
                                   timeout=4)

            await_text("Folder-alpha", (310, 140, 640, 207))
            desktop.key("1", ("Control_L",))
            move(OUTSIDE)
            time.sleep(.25)
            underlying = frame("original-list").crop(LIST_SAMPLE)
            # The sample contains visible dividers. An incomplete frame would
            # otherwise be indistinguishable from a flat, stale menu surface.
            assert len(underlying.getcolors() or []) > 1, "listing sample has no row dividers"

            for index in range(6):
                click(ALPHA if index % 2 == 0 else BETA, 3)
                await_text("Open in new tab", (350, 175, 735, 485), f"open-{index}")
                assert ImageChops.difference(frame().crop(LIST_SAMPLE), underlying).getbbox()
                dismiss = (lambda: desktop.key("Escape")) if index % 2 == 0 else (
                    lambda: click(OUTSIDE))
                dismiss_and_check(f"closed-{index}", dismiss)

            click(BETA, 3)
            point = await_text("Open in new tab", (350, 175, 735, 490), "folder-action")
            click(point)
            await_text("Folder-beta", (500, 45, 1160, 80), "folder-tab-created")
            desktop.key("Tab", ("Control_L",))
            HELPER["wait_for"](lambda: window_title().startswith("Folder-beta"),
                               "selected folder opened in its own tab")
            desktop.key("w", ("Control_L",))
            HELPER["wait_for"](lambda: window_title().startswith("menu-fixture"),
                               "original folder restored after closing the new tab")
            click(ALPHA, 3)
            await_text("Open in new tab", (350, 175, 735, 485), "reopened-after-action")
            dismiss_and_check("closed-after-action", lambda: desktop.key("Escape"))

            for point, label, region in [
                ((70, 110), "Open in new tab", (35, 95, 330, 375)),
                ((530, 100), "Pin folder", (500, 90, 820, 390)),
            ]:
                for dismissal in ("Escape", "outside click"):
                    click(point, 3)
                    await_text(label, region)
                    if dismissal == "Escape":
                        desktop.key("Escape")
                    else:
                        click(OUTSIDE)
                    HELPER["wait_for"](lambda: text(label, region) is None,
                                       f"{label} disappeared after {dismissal}")

            click((82, 24))
            await_text("New window", (55, 27, 470, 285), "file-menu-after-context")
            desktop.key("Escape")
            HELPER["wait_for"](lambda: text("New window", (55, 27, 470, 285)) is None,
                               "File menu dismissed")

            desktop.key("f", ("Control_L",))
            await_text("Filename search")
            for letter in "folder":
                desktop.key(letter)
            await_text("Showing 3 of 3 matches")
            result = await_text("Folder-alpha", (312, 220, 710, 650))
            click(result, 3)
            await_text("Open in new tab")
            desktop.key("Escape")
            HELPER["wait_for"](lambda: text("Open in new tab") is None,
                               "search result menu dismissed")
            await_text("Showing 3 of 3 matches")
            assert app.poll() is None, "the application exited/restarted"
            print("Folder menus repainted after dismissal and opened the intended tab.")
            print("Sidebar, breadcrumb, and File menus remained usable. Escape kept the search.")
        finally:
            for process in reversed(processes):
                HELPER["stop_process"](process, group=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=lambda path: str(Path(path).resolve()), required=True)
    parser.add_argument("--xvfb", default="Xvfb")
    parser.add_argument("--weston", help="Run COSMIC Files as a Wayland client inside Weston")
    parser.add_argument("--tesseract", default="tesseract")
    parser.add_argument("--evidence", type=Path, help="Save screenshots and logs to a new directory")
    args = parser.parse_args()
    if args.evidence:
        verify(args, args.evidence.resolve())
    else:
        with tempfile.TemporaryDirectory(prefix="cosmic-files-menu-") as work:
            verify(args, Path(work))


if __name__ == "__main__":
    main()
