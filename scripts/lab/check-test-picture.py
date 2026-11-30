"""Verify that the lab viewer's composed Windows window actually shows its video."""

from pathlib import Path
import argparse
import struct
import subprocess
import time


def capture(tool, hwnd):
    from PIL import Image
    pixels = subprocess.check_output([str(tool), str(hwnd)], timeout=7,
                                     creationflags=subprocess.CREATE_NO_WINDOW)
    w, h = struct.unpack_from("<II", pixels)
    if len(pixels) != 8 + w * h * 4:
        raise RuntimeError("Incomplete BGRA readback from the lab window")
    return Image.frombytes("RGB", (w, h), pixels[8:], "raw", "BGRX")


def check(tool, hwnd, output):
    width, height = 480, 320
    previous = None
    changes = 0
    until = time.monotonic() + 22
    while time.monotonic() < until:
        picture = capture(tool, hwnd)
        frame = picture.convert("L").resize((width,height)).tobytes()
        # The synthetic source paints horizontal scan lines, alternating light and
        # dark. Comparing interior pixels excludes loading text, tabs and time labels.
        samples = b"".join(frame[y * width + width // 4:y * width + 3 * width // 4]
                           for y in range(height // 5, 4 * height // 5))
        if previous is not None and sum(abs(a - b) > 20 for a, b in zip(previous, samples)) >= 160:
            changes += 1
        if changes >= 2:
            Path(output).write_bytes(frame)
            print("Verified changing lab video in the remote window.")
            return
        previous = samples
        time.sleep(0.4)
    raise RuntimeError("The remote window did not show the changing test picture")


def verify_menu_hit(hwnd, x, y):
    """Resolve the actual Win32 mouse target without moving the user's cursor."""
    import ctypes
    from ctypes import wintypes
    user = ctypes.windll.user32
    user.SetProcessDpiAwarenessContext(ctypes.c_void_p(-4))
    user.WindowFromPoint.argtypes = [wintypes.POINT]
    user.WindowFromPoint.restype = wintypes.HWND
    user.GetAncestor.argtypes = [wintypes.HWND, wintypes.UINT]
    user.GetAncestor.restype = wintypes.HWND
    target = user.WindowFromPoint(wintypes.POINT(x, y))
    if target != hwnd:
        name = ctypes.create_unicode_buffer(256)
        user.GetClassNameW(wintypes.HWND(target), name, len(name))
        if user.GetAncestor(target, 2) != hwnd or name.value.casefold() in ("deskstream.videosurface", "static"):
            raise RuntimeError(f"The menu item is covered by a different native window ({name.value})")


def verify_connection_overlay(hwnd, tool, visible):
    """Inspect the isolated viewer's native hit target and its composited pixels."""
    import ctypes as c
    from ctypes import wintypes as w
    import re
    user = c.windll.user32
    user.SetProcessDpiAwarenessContext(c.c_void_p(-4))
    user.FindWindowExW.argtypes = [w.HWND, w.HWND, w.LPCWSTR, w.LPCWSTR]
    user.FindWindowExW.restype = w.HWND
    user.WindowFromPoint.argtypes = [w.POINT]
    user.WindowFromPoint.restype = w.HWND
    user.IsWindowVisible.argtypes = [w.HWND]

    def rect(handle):
        r = w.RECT()
        if not user.GetWindowRect(w.HWND(handle), c.byref(r)):
            raise c.WinError()
        return r

    until = time.monotonic() + 12
    first_clock = None
    observed = ""
    while time.monotonic() < until:
        time.sleep(0.15)
        video = user.FindWindowExW(hwnd, None, "DeskStream.VideoSurface", None)
        panel = video and user.FindWindowExW(video, None, "DeskStream.ConnectionOverlay", None)
        if not panel or not user.IsWindowVisible(video):
            continue
        if not visible and not user.IsWindowVisible(panel):
            print("Connection overlay is hidden while the video window is visible.")
            return
        if not visible or not user.IsWindowVisible(panel):
            continue
        text = c.create_unicode_buffer(384)
        user.GetWindowTextW(w.HWND(panel), text, len(text))
        observed = text.value
        rows = observed.splitlines()
        if len(rows) != 8 or first_clock is None:
            if rows:
                first_clock = rows[0]
            continue
        if (first_clock == rows[0] or not re.fullmatch(r"\d+:\d{2}:\d{2}", rows[0])
                or rows[1] != "UDP · 直连" or not rows[2].endswith(" fps")
                or not rows[3].endswith("bps") or not rows[4].endswith(" ms")
                or not rows[5].endswith(" ms") or not rows[6].endswith("%")
                or not re.fullmatch(r"\d+ × \d+", rows[7])):
            continue
        bounds, stage, root = rect(panel), rect(video), rect(hwnd)
        margin = int(11 * user.GetDpiForWindow(w.HWND(hwnd)) / 96 + 0.5)
        if abs(stage.right - bounds.right - margin) > 2 or abs(stage.bottom - bounds.bottom - margin) > 2:
            raise AssertionError("Overlay did not follow the bottom-right of the video viewport")
        center = w.POINT((bounds.left + bounds.right) // 2, (bounds.top + bounds.bottom) // 2)
        if user.WindowFromPoint(center) != video:
            raise AssertionError("A pointer over the overlay did not hit the video surface")
        picture = capture(tool, hwnd)
        # Window capture may exclude a few pixels of the outer DWM frame.
        crop = picture.crop((bounds.left-root.left+10, bounds.top-root.top+10,
                             bounds.right-root.left-10, bounds.bottom-root.top-10))
        area = crop.width * crop.height
        counts = crop.getcolors(area)
        tinted = sum(count for count, (r, g, b) in counts if r < 75 and b - r >= 7)
        bright = sum(count for count, rgb in counts if min(rgb) >= 150)
        if tinted <= area // 2 or bright < 30:
            raise AssertionError(f"Composed video is missing the overlay background or text ({tinted=}, {bright=})")
        print(f"Verified bottom-right pixels, click-through and live UDP stats: {rows[0]}, {rows[2]}, {rows[3]}, {rows[4]}")
        return
    raise RuntimeError(f"Overlay state or live measurements not reached ({visible=}, {observed!r})")


def verify_keyboard_focus(hwnd):
    """Check the actual keyboard target after closing controls in the test viewer."""
    import ctypes
    from ctypes import wintypes
    user = ctypes.windll.user32

    class GuiThreadInfo(ctypes.Structure):
        _fields_ = [("cbSize", wintypes.DWORD), ("flags", wintypes.DWORD),
                    ("active", wintypes.HWND), ("focus", wintypes.HWND),
                    ("capture", wintypes.HWND), ("menu_owner", wintypes.HWND),
                    ("move_size", wintypes.HWND), ("caret", wintypes.HWND),
                    ("caret_rect", wintypes.RECT)]

    window = wintypes.HWND(hwnd)
    user.GetAncestor.argtypes = [wintypes.HWND, wintypes.UINT]
    user.GetAncestor.restype = wintypes.HWND
    user.GetForegroundWindow.restype = wintypes.HWND
    thread = user.GetWindowThreadProcessId(window, None)
    if user.GetForegroundWindow() != hwnd:
        user.SetForegroundWindow(window)
    deadline = time.monotonic() + 4
    name = ctypes.create_unicode_buffer(256)
    while time.monotonic() < deadline:
        state = GuiThreadInfo()
        state.cbSize = ctypes.sizeof(state)
        if not user.GetGUIThreadInfo(thread, ctypes.byref(state)):
            raise ctypes.WinError()
        name.value = ""
        if state.focus:
            user.GetClassNameW(wintypes.HWND(state.focus), name, len(name))
            if (user.GetForegroundWindow() == hwnd and user.GetAncestor(state.focus, 2) == hwnd
                    and name.value == "DeskStream.VideoSurface"):
                print("Verified native video keyboard focus after closing the menu.")
                return
        time.sleep(0.1)
    raise RuntimeError(f"Focus did not return to the remote video (focused class {name.value!r}, viewer in foreground {user.GetForegroundWindow() == hwnd})")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("hwnd", type=int)
    parser.add_argument("output", nargs="?", type=Path)
    parser.add_argument("--capture-tool", type=Path, help="Built CaptureLabWindow executable")
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--snapshot", action="store_true", help="Save the specified lab window as a PNG")
    mode.add_argument("--hit", type=int, nargs=2, metavar=("X", "Y"), help="Check a menu item's physical screen coordinates")
    mode.add_argument("--focus", action="store_true", help="Check keyboard focus in the foreground lab viewer")
    mode.add_argument("--overlay", choices=["shown", "hidden"], help="Check the local connection overlay")
    args = parser.parse_args()
    if args.hit:
        verify_menu_hit(args.hwnd, *args.hit)
    elif args.focus:
        verify_keyboard_focus(args.hwnd)
    elif args.overlay:
        verify_connection_overlay(args.hwnd, args.capture_tool, args.overlay == "shown")
    elif not args.output or not args.capture_tool:
        parser.error("output path and --capture-tool required")
    elif args.snapshot:
        picture = capture(args.capture_tool, args.hwnd)
        if all(channel[1] - channel[0] < 5 for channel in picture.getextrema()):
            raise RuntimeError("Window snapshot contained only a solid color")
        picture.save(args.output)
    else:
        check(args.capture_tool, args.hwnd, args.output)
