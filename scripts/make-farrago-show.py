#!/usr/bin/env python3
"""Write a synthetic show of Farrago-style set exports (`.farragoset` folders), for
checking LeadStinger's Farrago import, set switching and OSC control at the size of a
real show (docs/RECIPES.md, "Moving a show from Farrago").

    scripts/make-farrago-show.py OUT_DIR [--sets 40] [--tiles 24] [--rate 22050]

Each set is `OUT_DIR/Board NN.farragoset/` in the layout docs/FARRAGO-IMPORT.md
describes: `Sound Set Data.plist`, `Sound Files/<uuid>.wav` and `Metadata/<uuid>`.
The audio is short generated tones (a different pitch per tile), so nothing in it is
anyone's recording. Every fifth set is a list set (Continuous, with a cross-fade); the
rest are 8-wide grids, a Stream Deck XL's width. Some tiles carry fades, loops, hold,
solo, a ducked bed, an emoji and Farrago's colours, so the import has something to map.
Half the set plists are binary, half XML, as Farrago writes either. Only the standard
library is used.
"""

import argparse
import math
import plistlib
import struct
import uuid
import wave
from pathlib import Path

EMOJI = ["🎺", "🥁", "🔔", "👏", "🚨", "🎉"]


def tone(path: Path, seconds: float, freq: float, rate: int) -> int:
    """A mono 16-bit sine with 20 ms ramps; returns its length in frames."""
    frames = int(seconds * rate)
    ramp = max(1, int(0.02 * rate))
    data = bytearray()
    for i in range(frames):
        env = min(1.0, i / ramp, (frames - 1 - i) / ramp)
        data += struct.pack("<h", int(12000 * env * math.sin(2 * math.pi * freq * i / rate)))
    with wave.open(str(path), "wb") as w:
        w.setnchannels(1)
        w.setsampwidth(2)
        w.setframerate(rate)
        w.writeframes(bytes(data))
    return frames


def make_set(out: Path, n: int, tiles: int, rate: int) -> None:
    root = out / f"Board {n:02}.farragoset"
    (root / "Sound Files").mkdir(parents=True, exist_ok=True)
    (root / "Metadata").mkdir(exist_ok=True)
    list_mode = n % 5 == 0
    entries = []
    for i in range(tiles):
        fid = str(uuid.uuid5(uuid.NAMESPACE_URL, f"leadstinger-show/{n}/{i}")).upper()
        # A bed every eight tiles runs 30 s, so a countdown has something to show.
        seconds = 30.0 if i % 8 == 7 else 1.0 + (i % 4)
        freq = 220.0 * 2 ** (((n * 7 + i) % 36) / 12)
        frames = tone(root / "Sound Files" / f"{fid}.wav", seconds, freq, rate)
        title = f"B{n:02} Cue {i + 1:02}"
        with open(root / "Metadata" / fid, "wb") as f:
            plistlib.dump({"fileUUID": fid, "tags": {"Title": title}}, f, fmt=plistlib.FMT_BINARY)
        player = {
            "fullVolume": 1.0 if i % 6 else 0.8,
            "fadeInTime": 0.0,
            "fadeOutTime": 2.0 if i % 8 == 7 else 0.3,
            "loop": i % 8 == 7,
            "defaultToPause": False,
            "ducked": i % 8 == 7,
            "duckedVolume": 0.4,
            "startPackets": 0,
            "endPackets": 0,
            "packetCount": frames,
            "duration": seconds,
            "muted": False,
            "channels": [0, 0],
        }
        tile = {
            "title": title,
            "fileUUID": fid,
            "fileName": f"{title}.wav",
            "colorIndex": (n + i) % 8,
            "gridPositionX": float(i % 8),
            "gridPositionY": float(i // 8),
            "listPositionY": float(i),
            "holdToPlay": i % 12 == 5,
            "playbackEnabled": True,
            "solo": i % 12 == 0,
            "notes": "",
            "playerSettings": player,
            "tileUUID": str(uuid.uuid5(uuid.NAMESPACE_URL, f"leadstinger-show/{n}/{i}/tile")).upper(),
        }
        if i % 10 == 3:
            tile["tileIcon"] = [EMOJI[(n + i) % len(EMOJI)]]
        entries.append(tile)
    data = {
        "title": "Sound Set",
        "notes": f"Synthetic board {n}",
        "mode": 1 if list_mode else 0,
        "playbackMode": 2 if list_mode else 1,
        "crossfadeDuration": 1.0 if list_mode else 0.0,
        "formatVersion": 2,
        "formatMinSupportedVersion": 2,
        "tiles": entries,
    }
    with open(root / "Sound Set Data.plist", "wb") as f:
        plistlib.dump(data, f, fmt=plistlib.FMT_BINARY if n % 2 else plistlib.FMT_XML)


def main() -> None:
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("out", type=Path)
    ap.add_argument("--sets", type=int, default=40)
    ap.add_argument("--tiles", type=int, default=24)
    ap.add_argument("--rate", type=int, default=22050)
    a = ap.parse_args()
    a.out.mkdir(parents=True, exist_ok=True)
    for n in range(1, a.sets + 1):
        make_set(a.out, n, a.tiles, a.rate)
    print(f"{a.sets} sets of {a.tiles} tiles in {a.out}")


if __name__ == "__main__":
    main()
