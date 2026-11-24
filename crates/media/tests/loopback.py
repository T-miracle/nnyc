"""Exercise two native workers on one Windows host, optionally through an explicit TURN service."""
import argparse
import ctypes
import json
import os
import queue
import subprocess
import threading
import time
from ctypes import wintypes


def send(proc, message):
    """Write one complete worker IPC command."""
    proc.stdin.write(json.dumps(message, ensure_ascii=False) + "\n")
    proc.stdin.flush()


def read(role, proc, events):
    """Collect stdout from each worker without mixing process output."""
    for line in proc.stdout:
        events.put((role, json.loads(line)))
    events.put((role, {"type": "exit", "code": proc.wait()}))

def painted(path):
    """Read completed paint records from the WinForms fixture's JSONL."""
    result = []
    with open(path, encoding="utf-8-sig") as source:
        for line in source:
            try:
                event=json.loads(line)
            except json.JSONDecodeError:
                continue
            if event.get("type")=="marker":
                result.append(event)
    return result


def preview_window():
    """Exercise the actual cross-process D3D11 surface in a hidden top-level HWND."""
    user = ctypes.windll.user32
    user.SetProcessDpiAwarenessContext(ctypes.c_void_p(-4))
    user.CreateWindowExW.argtypes = [wintypes.DWORD, wintypes.LPCWSTR, wintypes.LPCWSTR,
        wintypes.DWORD, ctypes.c_int, ctypes.c_int, ctypes.c_int, ctypes.c_int,
        wintypes.HWND, wintypes.HMENU, wintypes.HINSTANCE, wintypes.LPVOID]
    user.CreateWindowExW.restype = wintypes.HWND
    hwnd = user.CreateWindowExW(0, "STATIC", "Desk media smoke", 0x00CF0000,
                               0, 0, 640, 360, None, None, None, None)
    if not hwnd:
        raise ctypes.WinError()
    return hwnd


def main(argv=None, *, worker_env=None, ice_by_role=None, forward_signal=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("exe")
    parser.add_argument("--capture", action="store_true", help="Use real desktop and WASAPI loopback")
    parser.add_argument("--software", action="store_true", help="Force software codecs and ordinary Windows desktop capture")
    parser.add_argument("--expect-auto-software", action="store_true", help="Require automatic software fallback on a host/viewer without hardware codecs")
    parser.add_argument("--preview", action="store_true", help="Use D3D11 playback and a hidden HWND")
    parser.add_argument("--device", help="Select a GDI display name")
    parser.add_argument("--loopback-device", help="WASAPI endpoint with a known test signal; validates decoded sound and mute")
    parser.add_argument("--profile", default="low", choices=("low","balanced","high"))
    parser.add_argument("--switch-profile", choices=("low","balanced","high"))
    parser.add_argument("--reselect-monitor", action="store_true",
                        help="Restart capture on the chosen display during the live session")
    parser.add_argument("--switch-device", help="Change to this GDI display during the live session")
    parser.add_argument("--large-text", action="store_true",
                        help="Include a 48 KiB text payload that expands in JSON")
    marker_source = parser.add_mutually_exclusive_group()
    marker_source.add_argument("--marker-json",help="Fixture physical x,y,cell,source_width,source_height JSON; requires optical-check build and --capture")
    marker_source.add_argument("--fixture-log",help="Read geometry and validate decoded serials against a live DesktopProbe JSONL")
    parser.add_argument("--optical-log",help="Optional output JSONL of decoded marker serials and receiver timestamps")
    parser.add_argument("--turn", action="store_true",
                        help="Read TURN URL, username and password from DESK_TEST_TURN_* variables")
    parser.add_argument("--fallback-turn",action="store_true",
                        help="Offer TURN alongside host candidates but only relay remote relay candidates")
    parser.add_argument("--seconds",type=int,default=3)
    args = parser.parse_args(argv)
    if args.fixture_log:
        records = painted(args.fixture_log)
        if not records:
            parser.error("Fixture log does not yet contain a marker paint")
        geometry = records[-1]
        args.marker_json = json.dumps(geometry)
        if not args.device:
            args.device = geometry["device"]
    if args.marker_json and (not args.capture or args.preview):
        parser.error("--marker-json requires --capture without --preview")
    if args.optical_log and not args.marker_json:
        parser.error("--optical-log requires --marker-json")
    test_text = "中文回环" + ("\n" * 48000 if args.large_text else "")
    hwnd = preview_window() if args.preview else 0
    events = queue.Queue()
    viewer_env=dict(os.environ if worker_env is None else worker_env)
    if args.marker_json:
        viewer_env["DESK_MEDIA_OPTICAL_MARKER"]=json.dumps(json.loads(args.marker_json))
    marker_log = open(args.optical_log, "x", encoding="utf-8") if args.optical_log else None
    procs = {role: subprocess.Popen([args.exe, role], stdin=subprocess.PIPE,
        stdout=subprocess.PIPE, text=True, encoding="utf-8",env=viewer_env if role=="viewer" else worker_env,
        stderr=subprocess.DEVNULL if ice_by_role else None)
        for role in ("host", "viewer")}
    try:
        for role, proc in procs.items():
            threading.Thread(target=read, args=(role, proc, events), daemon=True).start()
        use_turn=args.turn or args.fallback_turn
        def ice(role):
            if not use_turn:
                return {}
            if ice_by_role:
                return {"relay_only": args.turn, "ice_servers": [ice_by_role[role]]}
            return {"relay_only": args.turn, "ice_servers": [{"urls": [os.environ["DESK_TEST_TURN_URL"]],
                    "username": os.environ["DESK_TEST_TURN_USER"], "credential": os.environ["DESK_TEST_TURN_PASSWORD"]}]}
        check_mute = not args.preview and (not args.capture or bool(args.loopback_device))
        send(procs["viewer"], {"type":"init","force_software":args.software,"headless":not args.preview,"hwnd":hwnd,"muted":not check_mute,**ice("viewer")})
        send(procs["host"], {"type":"init","force_software":args.software,"test_source":not args.capture,"profile":args.profile,
            "device":args.device,"loopback_device":args.loopback_device,**ice("host")})
        start = time.monotonic()
        received, connected = set(), set()
        stats, geometry = {}, {}
        sent = False
        first_picture = None
        first_picture_frames = 0
        last_sample = None
        changed = False
        monitor_ready = False
        first_decoded_ms = {}
        pre_change_frames = 0
        mute_stage = 0
        muted_count = None
        while time.monotonic() - start < args.seconds + 30:
            if args.preview:
                msg = wintypes.MSG()
                while ctypes.windll.user32.PeekMessageW(ctypes.byref(msg),None,0,0,1):
                    ctypes.windll.user32.TranslateMessage(ctypes.byref(msg))
                    ctypes.windll.user32.DispatchMessageW(ctypes.byref(msg))
            try:
                role, message = events.get(timeout=0.05)
            except queue.Empty:
                continue
            other = "viewer" if role=="host" else "host"
            kind = message["type"]
            if kind in ("ice","sdp"):
                if args.fallback_turn and kind=="ice" and " typ relay" not in message["candidate"]:
                    continue
                received_signal = forward_signal(role, other, message) if forward_signal else message
                send(procs[other],received_signal)
            elif kind=="channel" and message["open"]:
                connected.add(role)
            elif kind=="data":
                assert message["payload"]=={"from":other,"text":test_text}, "Data payload mismatch"
                received.add(role)
            elif kind=="stats":
                stats[role] = message
                if role=="viewer" and message["frames"] and first_picture is None:
                    first_picture = time.monotonic()
                    first_picture_frames = message["frames"]
                if role=="viewer" and message["frames"]:
                    last_sample = time.monotonic()
                if role=="viewer" and check_mute:
                    active = message["non_silent_audio_buffers"]
                    if mute_stage==0 and active>0:
                        send(procs["viewer"],{"type":"mute","muted":True})
                        mute_stage = 1
                    elif mute_stage==1:
                        muted_count = active
                        mute_stage = 2
                    elif mute_stage==2 and active==muted_count:
                        send(procs["viewer"],{"type":"mute","muted":False})
                        mute_stage = 3
                    elif mute_stage==3 and active>muted_count:
                        mute_stage = 4
            elif kind=="geometry":
                geometry = message
            elif role=="host" and kind=="monitor_ready":
                assert message["epoch"]==73
                monitor_ready = True
            elif role=="viewer" and kind=="optical":
                first_decoded_ms.setdefault(message["serial"], message["unix_ms"])
                if marker_log:
                    marker_log.write(json.dumps(message)+"\n")
                    marker_log.flush()
            elif kind in ("error","exit"):
                raise RuntimeError(f"{role} {message}")
            elif kind=="ready":
                print(role, message, flush=True)
                if role=="host" and use_turn:
                    assert message["profile"]=="low"
            if connected=={"host","viewer"} and not sent:
                for sender,proc in procs.items():
                    send(proc,{"type":"data","payload":{"from":sender,"text":test_text}})
                sent = True
            if first_picture and not changed and (args.switch_profile or args.reselect_monitor or args.switch_device):
                pre_change_frames = stats["viewer"]["frames"]
                if args.reselect_monitor or args.switch_device:
                    send(procs["host"],{"type":"monitor","device":args.switch_device or args.device,"index":-1,"epoch":73})
                if args.switch_profile:
                    send(procs["host"],{"type":"quality","profile":args.switch_profile})
                changed = True
            if (first_picture and last_sample-first_picture>=args.seconds and len(received)==2
                    and stats.get("viewer",{}).get("audio_buffers",0)>0
                    and (not check_mute or mute_stage==4)
                    and (not (args.switch_device or args.reselect_monitor) or monitor_ready)
                    and (not args.marker_json or len(first_decoded_ms)>=3)
                    and stats["viewer"]["frames"] > pre_change_frames+5):
                assert stats["viewer"]["width"] > 0 and geometry.get("source_width",0)>0
                for peer in ("host","viewer"):
                    assert stats[peer]["path"] in (("relay",) if use_turn else ("lan","direct"))
                if args.software or args.expect_auto_software:
                    host, viewer = stats["host"], stats["viewer"]
                    assert host.get("encoder") == "x264enc" and host.get("compatibility"), host
                    assert viewer.get("decoder") == "avdec_h264" and viewer.get("compatibility"), viewer
                    assert host.get("capture_source") == ("gdiscreencapsrc" if args.capture else "videotestsrc"), host
                    assert host["profile"] == "low" and 0 < host["capture_fps"] <= 30
                    assert 0 < viewer["width"] <= 1280 and 0 < viewer["height"] <= 720
                    assert host["capture_caps"].startswith("video/x-raw")
                    assert host["encoder_caps"].startswith("video/x-h264")
                    assert viewer["decoder_caps"].startswith("video/x-raw")
                elif use_turn:
                    assert stats["host"]["profile"]=="low" and stats["viewer"]["height"]<=720
                elif args.switch_profile:
                    assert stats["host"]["profile"]==args.switch_profile
                    max_h = {"low":720,"balanced":1080,"high":2160}[args.switch_profile]
                    assert stats["viewer"]["height"]==min(geometry["source_height"],max_h)
                if args.fixture_log:
                    first_painted_ms = {}
                    for event in painted(args.fixture_log):
                        first_painted_ms.setdefault(event["serial"], event["unix_ms"])
                    for serial, decoded_ms in first_decoded_ms.items():
                        assert serial in first_painted_ms, "Decoded serial missing from fixture paint log"
                        assert first_painted_ms[serial] <= decoded_ms, "Decoded serial predates its first local paint"
                return {"data_both_ways":True,"mute_verified":check_mute,"capture":args.capture,"preview":args.preview,
                    "distinct_marker_serials":len(first_decoded_ms),
                    "sample_seconds":last_sample-first_picture,
                    "mean_rendered_fps":(stats["viewer"]["frames"]-first_picture_frames)/(last_sample-first_picture),
                    "geometry":geometry,"stats":stats}
        if args.marker_json and len(first_decoded_ms)<3:
            raise TimeoutError(f"Only {len(first_decoded_ms)} distinct valid markers in {stats.get('viewer',{}).get('frames',0)} decoded frames. Verify the selected display, unlocked session and unobscured marker rectangle.")
        raise TimeoutError(f"connected={connected} received={received} geometry={geometry} stats={stats}")
    finally:
        if marker_log:
            marker_log.close()
        for proc in procs.values():
            if proc.poll() is None:
                try:
                    send(proc,{"type":"close"})
                except OSError:
                    pass
        for proc in procs.values():
            try:
                proc.wait(timeout=4)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait()
        if hwnd:
            ctypes.windll.user32.DestroyWindow(wintypes.HWND(hwnd))


if __name__=="__main__":
    print(json.dumps(main(), ensure_ascii=False), flush=True)
