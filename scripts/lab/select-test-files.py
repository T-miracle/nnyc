"""Select fixture files in the Windows Open dialog owned by a DeskStream GUI test process."""

import ctypes as ct
from ctypes import wintypes
from pathlib import Path
import sys
import time


user32 = ct.windll.user32
visitor = ct.WINFUNCTYPE(wintypes.BOOL, wintypes.HWND, wintypes.LPARAM)
user32.SendMessageW.argtypes = [wintypes.HWND, wintypes.UINT, wintypes.WPARAM, wintypes.LPARAM]
user32.SendMessageW.restype = wintypes.LPARAM


def class_name(hwnd):
    name = ct.create_unicode_buffer(128)
    user32.GetClassNameW(hwnd, name, len(name))
    return name.value


def open_dialog(pid):
    dialogs = []

    @visitor
    def collect(hwnd, _):
        process = wintypes.DWORD()
        user32.GetWindowThreadProcessId(hwnd, ct.byref(process))
        if (process.value == pid and class_name(hwnd) == "#32770"
                and user32.IsWindowVisible(hwnd) and user32.GetDlgItem(hwnd, 1)):
            dialogs.append(hwnd)
        return True

    until = time.monotonic() + 25
    while time.monotonic() < until:
        user32.EnumWindows(collect, 0)
        if dialogs:
            return dialogs[0]
        time.sleep(0.1)
    raise TimeoutError("DeskStream test client did not open its file picker")


def enter_filename(dialog, text):
    edits = []

    @visitor
    def collect(hwnd, _):
        if (class_name(hwnd) == "Edit" and user32.GetDlgCtrlID(hwnd) in (1148, 1001)
                and user32.IsWindowVisible(hwnd)):
            edits.append(hwnd)
        return True

    user32.EnumChildWindows(dialog, collect, 0)
    if not edits:
        raise RuntimeError("Test dialog has no file name edit")
    value = ct.create_unicode_buffer(text)
    user32.SendMessageW(edits[-1], 0x000C, 0, ct.addressof(value))  # WM_SETTEXT
    user32.PostMessageW(dialog, 0x0111, 1, user32.GetDlgItem(dialog, 1))  # WM_COMMAND, IDOK


if __name__ == "__main__":
    pid, directory, *names = sys.argv[1:]
    folder = Path(directory).resolve(strict=True)
    if not names or any(Path(n).name != n or not (folder / n).is_file() for n in names):
        raise ValueError("Expected existing test files inside a single fixture directory")
    dialog = open_dialog(int(pid))
    enter_filename(dialog, str(folder))
    time.sleep(1.1)
    enter_filename(dialog, " ".join(f'"{n}"' for n in names))
