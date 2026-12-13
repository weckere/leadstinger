#!/usr/bin/env python3
"""Drive a running LeadStinger over OSC the way a Bitfocus Companion page does, and
check what it sends back: a stand-in for Companion and a Stream Deck when neither is to
hand (docs/RECIPES.md, "Moving a show from Farrago").

    scripts/osc-show-check.py [--host 127.0.0.1] [--port 9000] [--listen 9001]
    scripts/osc-show-check.py --layout examples/companion/leadstinger-sets.companionconfig

Turn OSC on first, with feedback to this machine's --listen port:

    leadstinger-cli osc.enable --port 9000 --feedback 127.0.0.1:9001

(add `--lan true` and give this machine's address in --feedback when it runs on another
machine). The check needs at least two sets, the second with four tiles or more, and it
plays sounds: run it against a scratch library or with the sound down. It sends what
Companion's generic OSC module sends (an int 1 on press, 0 on release, or a single
string) and checks: every set's name; jumping to a set by name, by position, to the next
one and back; playing a tile by its key on the page and by set and slot; each key's
title, colour, state and countdown; the big countdown; Stop All (at once, or over the
Stop All fade if one is set), then nothing playing. It ends on the first set. It prints
one line per step and exits 1 if any step fails.

With --layout it plays a Companion page export instead: it presses each key's actions as
the generic OSC module would send them and checks that every path the keys show (their
feedbacks and local variables) gets a value from the app. Keys for tiles past the
current set's last tile, and for sets past the last set, are left out: the app sends
nothing for them, and Companion shows them as empty. Pressing the keys plays tiles,
runs GO, Stop All and the volume keys, and jumps between sets; it puts the set that was
up back at the end. Only the standard library is used.
"""

import argparse
import json
import re
import socket
import struct
import sys
import time


def pad(b: bytes) -> bytes:
    return b + b"\0" * (4 - len(b) % 4)


def encode(addr: str, *args) -> bytes:
    tags, data = ",", b""
    for a in args:
        if isinstance(a, int):
            tags, data = tags + "i", data + struct.pack(">i", a)
        elif isinstance(a, float):
            tags, data = tags + "f", data + struct.pack(">f", a)
        else:
            tags, data = tags + "s", data + pad(str(a).encode())
    return pad(addr.encode()) + pad(tags.encode()) + data


def read_str(b: bytes, i: int):
    end = b.index(b"\0", i)
    return b[i:end].decode(errors="replace"), (end // 4 + 1) * 4


def decode(b: bytes):
    """Messages in a packet, as (address, [args]); bundles are flattened."""
    if b.startswith(b"#bundle\0"):
        out, i = [], 16
        while i + 4 <= len(b):
            (n,) = struct.unpack(">i", b[i:i + 4])
            out += decode(b[i + 4:i + 4 + n])
            i += 4 + n
        return out
    addr, i = read_str(b, 0)
    tags, i = read_str(b, i) if i < len(b) else (",", i)
    args = []
    for t in tags[1:]:
        if t == "i":
            args.append(struct.unpack(">i", b[i:i + 4])[0])
            i += 4
        elif t == "f":
            args.append(struct.unpack(">f", b[i:i + 4])[0])
            i += 4
        elif t == "s":
            s, i = read_str(b, i)
            args.append(s)
        elif t in "TF":
            args.append(t == "T")
    return [(addr, args)]


class Surface:
    """A pretend Companion: sends to LeadStinger, keeps the latest value per address."""

    def __init__(self, host, port, listen):
        self.target = (host, port)
        self.sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        self.sock.bind(("0.0.0.0", listen))
        self.sock.settimeout(0.05)
        self.state = {}
        self.count = 0

    def send(self, addr, *args):
        self.sock.sendto(encode(addr, *args), self.target)

    def press(self, addr):
        """A key: 1 on press, 0 on release, as the layout's keys send it."""
        self.send(addr, 1)
        time.sleep(0.05)
        self.send(addr, 0)

    def pump(self, seconds):
        end = time.time() + seconds
        while time.time() < end:
            try:
                data, _ = self.sock.recvfrom(65536)
            except socket.timeout:
                continue
            for addr, args in decode(data):
                self.count += 1
                self.state[addr] = args[0] if args else None

    def wait(self, addr, ok, seconds=3.0):
        """Pump until the address's value passes `ok`; returns the value or None."""
        end = time.time() + seconds
        while time.time() < end:
            if addr in self.state and ok(self.state[addr]):
                return self.state[addr]
            self.pump(0.05)
        return None

    def get(self, addr):
        return self.state.get(addr)


def play_layout(s: Surface, path: str) -> int:
    """Press every key of a Companion page export; check what its keys read arrives."""
    page = json.load(open(path))
    keys = [(f"{r}/{c}", k) for r, row in sorted(page["page"]["controls"].items()) for c, k in sorted(row.items())]
    for _ in range(10):
        s.send("/ls/resync")
        if s.wait("/ls/sets", lambda v: v >= 1, seconds=0.5) is not None:
            break
    s.pump(0.3)
    sets, tiles, start = int(s.get("/ls/sets") or 0), int(s.get("/ls/tiles") or 0), s.get("/ls/set/position")

    def past_the_end(path):
        # /ls/set/S/... past the last set and /ls/tile/N/... past the last tile: never sent.
        m = re.match(r"/ls/(set|tile)/(\d+)/", path)
        return bool(m) and int(m.group(2)) > (sets if m.group(1) == "set" else tiles)

    def used(k):
        paths = [f["options"]["path"]["value"] for f in k.get("feedbacks", []) + k.get("localVariables", [])]
        acts = [a for ph in ("down", "up") for a in k["steps"]["0"]["action_sets"][ph]]
        set_key = any(a["options"]["path"]["value"] == "/ls/set" and "int" in a["options"] and int(a["options"]["int"]["value"]) > sets for a in acts)
        return not set_key and not any(past_the_end(p) for p in paths)

    skipped = [w for w, k in keys if not used(k)]
    keys = [(w, k) for w, k in keys if used(k)]
    shown, sent = set(), 0
    for _, k in keys:
        for f in k.get("feedbacks", []) + k.get("localVariables", []):
            shown.add(f["options"]["path"]["value"])
    for where, k in keys:
        for phase in ("down", "up"):
            for act in k["steps"]["0"]["action_sets"][phase]:
                o = {name: v["value"] for name, v in act["options"].items()}
                kind = act["definitionId"]
                if kind == "send_blank":
                    s.send(o["path"])
                elif kind == "send_int":
                    s.send(o["path"], int(o["int"]))
                elif kind == "send_string":
                    s.send(o["path"], o["string"])
                else:
                    print(f"FAIL key {where}: action {kind} isn't one this check knows")
                    return 1
                sent += 1
            s.pump(0.05)
    if start:
        s.send("/ls/set", int(start))
    s.pump(0.5)
    missing = sorted(p for p in shown if p not in s.state)
    print(f"{page['page']['name']}: {len(keys)} keys pressed ({len(skipped)} past the last tile or set left out), "
          f"{sent} messages sent, {len(shown)} paths shown, {s.count} feedback messages")
    for p in missing:
        print(f"FAIL nothing came back on {p}")
    print("ok   every path the keys show has a value" if not missing else f"{len(missing)} paths got nothing")
    return 1 if missing else 0


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("--host", default="127.0.0.1")
    ap.add_argument("--port", type=int, default=9000)
    ap.add_argument("--listen", type=int, default=9001)
    ap.add_argument("--layout", help="a Companion page export (.companionconfig) to play instead")
    a = ap.parse_args()
    s = Surface(a.host, a.port, a.listen)
    if a.layout:
        return play_layout(s, a.layout)
    failed = []

    def step(name, ok, detail=""):
        print(("ok   " if ok else "FAIL ") + name + (f": {detail}" if detail else ""), flush=True)
        if not ok:
            failed.append(name)

    t = time.time()
    # The listener can take a second to start after osc.enable: ask again until it answers.
    for _ in range(10):
        s.send("/ls/resync")
        if s.wait("/ls/set", lambda v: bool(v), seconds=0.5) is not None:
            break
    step("resync answers", bool(s.get("/ls/set")), f"{s.count} messages, set “{s.get('/ls/set')}”")
    sets = s.wait("/ls/sets", lambda v: v >= 2)
    step("/ls/sets counts the sets", sets is not None, f"{sets}")
    if not s.get("/ls/set"):
        print("no feedback: is OSC on with --feedback to this machine's port?")
        return 1
    sets = int(sets or 2)
    # The resync is a burst of messages: wait for the last set's name before reading them.
    s.wait(f"/ls/set/{sets}/name", lambda v: bool(v), seconds=2)
    names = [s.get(f"/ls/set/{i}/name") for i in range(1, sets + 1)]
    step("every set's name, for set keys (/ls/set/S/name)", all(names), f"“{names[0]}” … “{names[-1]}”")

    # Start on set 1, then jump by position, by name, then next and back.
    s.send("/ls/set", 1)
    s.wait("/ls/set/position", lambda v: v == 1)
    s.pump(0.3)
    before = s.get("/ls/tile/1/title")
    s.send("/ls/set", "#2")
    second = s.wait("/ls/set/position", lambda v: v == 2)
    name2 = s.get("/ls/set")
    step("jump to set #2 (/ls/set \"#2\")", second == 2, f"now “{name2}”")
    title = s.wait("/ls/tile/1/title", lambda v: bool(v) and v != before)
    if title is None and s.get("/ls/tile/1/title") == before:
        title = before  # both sets start with a tile of the same name
    step("the page's keys follow the set", title is not None, f"key 1 reads “{title}”, was “{before}”")
    s.pump(0.3)
    slot3, slot4 = s.get("/ls/tile/3/title"), s.get("/ls/tile/4/title")
    s.send("/ls/set", 1)
    step("jump to set 1 by number (/ls/set 1)", s.wait("/ls/set/position", lambda v: v == 1) == 1, f"“{s.get('/ls/set')}”")
    s.press("/ls/set/next")
    step("next set key (/ls/set/next)", s.wait("/ls/set/position", lambda v: v == 2) == 2)
    s.press("/ls/set/prev")
    step("previous set key (/ls/set/prev)", s.wait("/ls/set/position", lambda v: v == 1) == 1)
    s.send("/ls/set", name2)
    step("jump to a set by name", s.wait("/ls/set/position", lambda v: v == 2) == 2, f"“{name2}”")
    last = time.perf_counter()
    s.send("/ls/set", f"#{sets}")
    got = s.wait("/ls/set/position", lambda v: v == sets)
    step(f"jump to the last set (#{sets})", got == sets, f"feedback after {1000 * (time.perf_counter() - last):.0f} ms")

    # Play a key on the page; its feedback lights and counts down.
    s.send("/ls/set", 1)
    s.wait("/ls/set/position", lambda v: v == 1)
    s.pump(0.3)
    colour = s.get("/ls/tile/1/color")
    step("key 1 has a colour", bool(colour), f"{colour} {s.get('/ls/tile/1/rgb')}")
    s.press("/ls/tile/1/trigger")
    step("key 1 plays (/ls/tile/1/trigger 1, 0)", s.wait("/ls/tile/1/state", lambda v: v == 1) == 1)
    tm = s.wait("/ls/tile/1/time", lambda v: bool(v))
    step("key 1 counts down", tm is not None, f"“{tm}”")
    step("the big countdown shows it", s.wait("/ls/now/time", lambda v: bool(v)) is not None, f"“{s.get('/ls/now/title')}” {s.get('/ls/now/time')}")

    # Play by set and slot, from another set than the one on show.
    s.press("/ls/set/2/tile/3/trigger")
    playing = s.wait("/ls/now/title", lambda v: v == slot3)
    step("play set 2 slot 3 from set 1 (/ls/set/2/tile/3/trigger)", playing is not None, f"now “{s.get('/ls/now/title')}”, wanted “{slot3}”")
    step("the page stays on set 1", s.get("/ls/set/position") == 1)
    s.send("/ls/trigger", f"{name2}/#4")
    playing4 = s.wait("/ls/now/title", lambda v: v == slot4)
    step("play by set name and slot (/ls/trigger \"Set/#4\")", playing4 is not None, f"now “{s.get('/ls/now/title')}”, wanted “{slot4}”")

    # Stop All (at once, or over the Stop All fade if one is set); then nothing plays.
    s.send("/ls/stopall")
    cleared = s.wait("/ls/now/time", lambda v: v == "", seconds=12)
    step("Stop All stops everything", cleared == "", f"key 1 state {s.get('/ls/tile/1/state')}")
    step("key 1 is dark again", s.wait("/ls/tile/1/state", lambda v: v == 0) == 0)

    print(f"{len(failed)} failed, {s.count} feedback messages in {time.time() - t:.1f} s")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
