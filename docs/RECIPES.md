# Recipes

Short how-tos for wiring LeadStinger into the rest of a show, a stream or a podcast. Each
one uses only what the app already has: system-wide keys, the command line, OSC and
outputs. Commands are `leadstinger-cli`; see [CLI.md](CLI.md) for every option.

- [Moving a show from Farrago](#moving-a-show-from-farrago)
- [A Stream Deck key](#a-stream-deck-key)
- [Bitfocus Companion, with countdowns](#bitfocus-companion-with-countdowns)
- [OBS: LeadStinger on its own track](#obs-leadstinger-on-its-own-track)
- [A virtual microphone](#a-virtual-microphone)
- [Event hooks with `watch`](#event-hooks-with-watch)
- [Vamp until cue](#vamp-until-cue)

Key binds on Hyprland and other Wayland compositors are in the README
([Hyprland and other Wayland compositors](../README.md#hyprland-and-other-wayland-compositors)),
and the Bitfocus Companion, TouchOSC and Open Stage Control layouts are in
[`examples/`](../examples/).

## Moving a show from Farrago

A show built in Farrago, say forty boards played from several Stream Decks through
Bitfocus Companion, with the sound coming out of another machine, moves across in five
steps: export the boards, import them, check them, turn on OSC for the other machine, and
import the Companion pages. The last part is [a ten-minute test](#the-ten-minute-test) you
can run start to finish before trusting it with a show.

**1. Export.** In Farrago, export each board as a set file (`.farragoset`). Name the files
the way you want the sets called, since the file name becomes the set's name; a number in
front keeps them in order: `01 Open.farragoset`, `02 News.farragoset`, …

**2. Import.** Drop the files on LeadStinger's window, use File ▸ Import Set…, or import a
whole folder of them from a shell:

```bash
for f in ~/Show/*.farragoset; do leadstinger-cli set.import "$f"; done
```

Each board becomes a set at the end of the setlist with its sounds, titles, colours,
layout, fades, loops, hold, solo and ducked beds; what maps to what is in
[FARRAGO-IMPORT.md](FARRAGO-IMPORT.md). If tiles in Farrago play on other output channels,
add those outputs first (Settings ▸ Outputs) so the import can match them. The sounds are
copied into LeadStinger's library, so the export folder can go afterwards.

**3. Check.** Each import says what it brought in, what it skipped (a sound missing from
the export) and what has no counterpart (favourites, automations). `leadstinger-cli sets`
lists the sets with their tile counts. Play a few tiles in each set, and look at the long
ones' fades. LeadStinger keeps every sound in memory, decoded to stereo at the file's own
sample rate and ready to play: allow about 1.4 GB of memory per hour of sound in the
library at 48 kHz (about 0.6 GB at 22 kHz), so a library of mostly short stingers stays
small and one full of songs gets big.

What a show of this size measured on an Apple-silicon Mac, with a synthetic show of 40
boards of 24 sounds each (960 sounds, 92 minutes of 22 kHz mono tones, made as WAV by
[`scripts/make-farrago-show.py`](../scripts/make-farrago-show.py), and a copy converted
to AAC `.m4a`, which is what Farrago usually exports, with macOS's `afconvert`):
importing all 40 took about a second, a set switch over OSC reached the keys in about
50 ms, the app started with the 40 sets in a fraction of a second and had every sound
decoded within 1.5 seconds, and it held them in about 1.1 GB.

**4. OSC for another machine.** On the machine that plays the sound, turn on OSC so it
listens to the network, and send its state back to the machine running Companion
(here `192.168.1.20`):

```bash
leadstinger-cli osc.enable --port 9000 --lan true --feedback 192.168.1.20:9001
```

(or Settings ▸ OSC, with "from other machines too" ticked; feedback is set from the
command line). OSC has no password: anyone on that network can fire sounds and switch
sets, though nothing over OSC can delete or change files, so keep it to a network you
trust. A firewall on the sound machine has to let UDP port 9000 in. With Companion on the
same machine as LeadStinger, leave out `--lan` and send feedback to `127.0.0.1:9001`.

**5. Companion.** [`examples/companion/`](../examples/companion/) has two pages for an
8 × 4 Stream Deck XL; on a smaller deck, move keys or page through them. Import both
(Import / Export ▸ Import), and point their connection at the sound machine: generic
OSC, target its address port 9000, listening on 9001.

- **LeadStinger** plays the set that's up: 24 tile keys, each showing its tile's title,
  colour and countdown, white while it plays, and GO, Stop All, talk-over, volume, a big
  countdown and Sync.
- **LeadStinger Sets** jumps between sets: 24 set keys, each showing a set's name and lit
  while it's up, previous and next, the set that's up, GO, Stop All and the big
  countdown.

Make a Companion key that changes page beside the set keys, and a Stream Deck goes from
choosing a board to playing it. With several decks, give each its own page: one for the
sets, one or two for the board that's up, one for GO and the countdowns.

**Keys that jump between sets.** A key that sends `/ls/set` with a number goes to that
set in the setlist (the generic OSC module's integer action; 3 is the third set), with a
string it goes by name (`"News"`) or position (`"#3"`), and `/ls/set/next` and
`/ls/set/prev` step through them, stopping at the last and the first set (they don't
wrap round). The tile keys follow: `/ls/tile/N/...` is always the set
that's up. A key that should always play the same sound whichever set is up sends
`/ls/set/S/tile/N/trigger` (set S's tile N, by position) with 1 on press and 0 on
release, or `/ls/trigger` with `"News/#3"` (that set's third tile) or `"News/Sting"` (by
title). Playing a tile from another set doesn't change the set that's up, and a sound keeps
playing when the set changes.

**Feedback on keys.** LeadStinger sends what's happening as it changes, and everything
every five seconds (or at once when a key sends `/ls/resync`):

| Address | Use it for |
|---|---|
| `/ls/tile/N/title`, `/ls/tile/N/color`, `/ls/tile/N/rgb` | a tile key's label and colour |
| `/ls/tile/N/state` | 1 while it plays, 2 paused: light the key |
| `/ls/tile/N/time` | its countdown, such as `0:12`, empty when stopped |
| `/ls/now/title`, `/ls/now/time` | one big countdown of what's playing |
| `/ls/set`, `/ls/set/position`, `/ls/sets` | the set that's up, its position and how many there are |
| `/ls/set/S/name` | set S's name, for a set key's label |
| `/ls/cue/next/title` | what GO plays next |

Every address is in [CLI.md](CLI.md#osc).

### The ten-minute test

For someone with Companion 5 (with the generic OSC module 3.0 or later) and a Stream Deck
XL, on a machine of their own or the sound machine. It needs a LeadStinger with at least
two sets of a few tiles each, one of them set to Hold and one to **Bed (gets ducked)**
(both in the inspector): your imported show, or two sets made with New Set and a few
sounds dragged in. Turn the sound down a little: tiles play.

1. **Turn on OSC** on the sound machine (step 4 above). With Companion on another
   machine, give its address (here `192.168.1.20`):

   ```bash
   leadstinger-cli osc.enable --port 9000 --lan true --feedback 192.168.1.20:9001
   ```

   With Companion on the same machine, leave out `--lan true` and use `127.0.0.1:9001`.
   Settings ▸ OSC then says it's listening.
2. **Import the pages** into Companion: `leadstinger.companionconfig` and
   `leadstinger-sets.companionconfig` from `examples/companion/`. Map their connection to
   one generic OSC connection with target the sound machine's address, port 9000, and
   listening port 9001.
3. **Keys fill in.** Within five seconds (or at once after **SYNC**), the tile page's keys
   show the titles and colours of the set that's up, and the sets page's keys show the
   set names, with the set that's up lit. Keys past the last tile or set have nothing to
   show and read `null`, Companion's empty value.
4. **Jump.** On the sets page, press the second set's key: it lights, the key showing the
   set that's up changes, and the tile page now shows that set's tiles. Press the first
   set's key, then **SET ▶**: the lit key moves to the second set; **◀ SET** moves it
   back. They stop at the ends: **SET ▶** on the last set does nothing (LeadStinger says
   it's the last set).
5. **Play.** On the tile page, press a key: the sound plays, the key goes white and
   counts down, and the big countdown shows its title and time. Press a Hold tile's key
   and let go: it stops when you let go.
6. **Stop All.** Start two or three tiles and press **STOP ALL**: they stop and every
   key goes dark. By default that is at once; set Settings ▸ Stop All fade (say 2 s) and
   try again, and they fade out over it.
7. **From another set.** Make a key of your own that sends `/ls/set/1/tile/1/trigger`
   (integer 1 on press, 0 on release), switch to the second set, and press it: the first
   set's first tile plays, and the set that's up stays the second.
8. **Talk-over and volume.** Start the bed and hold
   **TALK**: the bed dips and the key turns orange. **VOL −** and **VOL +** move the master
   by 3 dB.

What to report: any step whose key didn't change as described, and how long the keys
took to follow a press. Without Companion to hand,
[`scripts/osc-show-check.py`](../scripts/osc-show-check.py) sends what steps 3 to 7 send
to a running LeadStinger and checks the feedback, from this machine or another; with
`--layout` it presses a page's keys (those within the library's sets and the set's
tiles) and checks every value they show arrives. It plays tiles and switches sets, so
point it at a scratch library or turn the sound down.

## A Stream Deck key

There are three ways, from simplest to richest.

**A system-wide key** (macOS, and Linux under X11). Bind a key combination nobody else
uses to the tile, then make the Stream Deck key press it:

```bash
leadstinger-cli bind.add key:Ctrl+Alt+Cmd+1 --tile "Air Horn"   # Ctrl+Alt+Super+1 on Linux
```

(or select the tile and click **Key…** on the inspector's Control tab). In the Stream Deck
app, drag **System ▸ Hotkey** onto a key and press the same combination. The key works
while another app has focus. Hold-to-play tiles follow the key: the Stream Deck sends the
press and the release.

**A command.** Every action is a `leadstinger-cli` command, so anything that can run a
program can fire a tile. On macOS, save this as `air-horn.command`, make it executable
(`chmod +x air-horn.command`) and point a **System ▸ Open** key at it:

```bash
#!/bin/sh
exec /Applications/LeadStinger.app/Contents/MacOS/leadstinger-cli trigger "Air Horn"
```

On Linux, Stream Deck apps such as StreamController and streamdeck-ui have a command
action: `leadstinger-cli trigger "Air Horn"`, `leadstinger-cli go`,
`leadstinger-cli stop-all`. A command starts a process per press, so it reacts a few
milliseconds later than a key; that's fine for most cues.

**Live keys with Companion.** For keys that show the tile's title, light up while it
plays and count down its remaining time, drive the Stream Deck from Bitfocus Companion
(next recipe).

## Bitfocus Companion, with countdowns

[Companion](https://bitfocus.io/companion) runs Stream Decks and other button surfaces and
talks OSC. LeadStinger listens for OSC and sends its state back (titles, colours,
playing state, remaining time), so a Companion key can fire a tile and show its
countdown.

1. Turn on OSC with feedback to Companion. Both run on this machine, so nothing listens
   on the network:

   ```bash
   leadstinger-cli osc.enable --port 9000 --feedback 127.0.0.1:9001
   ```

2. In Companion, import the page in
   [`examples/companion/`](../examples/companion/) (see its README for which version and
   module it is made for), or build your own keys with the generic OSC connection:
   target `127.0.0.1` port `9000`, listening on `9001`.
3. A key sends `/ls/tile/1/trigger` with 1 on press and 0 on release. It shows
   `/ls/tile/1/title`, and while `/ls/tile/1/state` is 1 it lights and shows
   `/ls/tile/1/time` (a countdown such as `0:12`). `/ls/now/time` counts down whatever
   the window's counter shows, for one big countdown key.
4. When Companion starts after LeadStinger, its keys fill in within five seconds, or at
   once if a key sends `/ls/resync`.

For a show of many sets, with keys that jump between them, see
[Moving a show from Farrago](#moving-a-show-from-farrago). Every address is listed in [CLI.md](CLI.md#osc). The same addresses drive the
[TouchOSC](../examples/touchosc/) and [Open Stage Control](../examples/open-stage-control/)
layouts.

## OBS: LeadStinger on its own track

Recording or streaming with the sound effects on their own track lets you fix their
level afterwards, or leave them out of a clip.

**macOS 13 and later.** In OBS 30 or later, add a **macOS Audio Capture** source, choose
**Application Audio Capture** and pick LeadStinger. Then, in **Edit ▸ Advanced Audio
Properties**, tick only track 2 for that source (and untick track 2 for the
microphone). In **Settings ▸ Output ▸ Recording**, record tracks 1 and 2. LeadStinger
still plays through your speakers or headphones as usual.

**Linux (PipeWire).** Make a virtual output for LeadStinger (as in the next recipe),
send it there, and add an **Audio Output Capture (PulseAudio)** source in OBS with the
device set to that virtual output's monitor. Assign it to its own track as above. To hear
it too, connect the virtual output's monitor to your speakers in a patchbay such as
qpwgraph or Helvum.

**With an output of its own.** If your interface has spare channels, add an Output on
channels 3-4 (Settings ▸ Outputs, or `leadstinger-cli output.add`) and route the stream's
tiles to it; OBS then captures those channels from the interface.

## A virtual microphone

To play clips into Zoom, Discord, a browser call or a game, LeadStinger plays into a
virtual audio device that the other app uses as its microphone.

**macOS: BlackHole.** Install [BlackHole](https://existential.audio/blackhole/) (2ch is
enough; `brew install blackhole-2ch`). Add an Output for it, and send the tiles callers
should hear there:

```bash
leadstinger-cli output.add Calls --device "BlackHole 2ch"
leadstinger-cli tile.set "Air Horn" --output Calls
```

(or Settings ▸ Outputs ▸ Add Output, and the tile's Output in the inspector). In the call
app, choose **BlackHole 2ch** as the microphone. That sends only the clips: to send your
voice as well, make an **Aggregate Device** in Audio MIDI Setup with your microphone and
BlackHole and pick that in the call app. To hear the clips yourself, make a
**Multi-Output Device** with BlackHole and your headphones in Audio MIDI Setup and use it
as the Output's device instead.

**Linux: a PipeWire null sink.** Create a virtual output that lasts across reboots, in
`~/.config/pipewire/pipewire.conf.d/leadstinger-stream.conf`:

```
context.objects = [
    { factory = adapter
      args = {
          factory.name     = support.null-audio-sink
          node.name        = "leadstinger-stream"
          node.description = "LeadStinger stream"
          media.class      = Audio/Sink
          audio.position   = [ FL FR ]
      }
    }
]
```

and restart PipeWire (`systemctl --user restart pipewire`). LeadStinger lists PipeWire's
sinks by name, so the new one shows up as **LeadStinger stream** (press Refresh list in
Settings if it was open). Add an Output on it and route tiles there:

```bash
leadstinger-cli output.add Stream --device "LeadStinger stream"
leadstinger-cli tile.set "Air Horn" --output Stream
```

(`--device leadstinger-stream`, the node name, works too.)

The AppImage and the tarball play through ALSA (as does `LEADSTINGER_AUDIO=alsa`), so
they don't list PipeWire's sinks. For them, give the sink an ALSA name it can choose, in
`~/.asoundrc`:

```
pcm.leadstinger-stream {
    type pipewire
    playback_node "leadstinger-stream"
    hint { show on description "LeadStinger stream (PipeWire)" }
}
```

and add the Output with `--device leadstinger-stream` after restarting LeadStinger.

Call apps list **Monitor of LeadStinger stream** among
their microphones; where an app hides monitors, pick it with `pavucontrol` (Recording
tab) while the call runs. For your voice and the clips together, add a second null sink,
link your microphone and the stream's monitor into it with `pw-link`, and use that.

## Event hooks with `watch`

`leadstinger-cli watch` prints one JSON line per event while the app runs:
`tile.started`, `tile.stopped`, `tile.finished`, `tile.paused`, `tile.resumed`,
`cue.changed`, `set.selected`, `master.changed`, `library.changed`, `mode.changed`.
Piped into a small script, it's a hook for anything:

```bash
leadstinger-cli watch | while read -r event; do
    kind=$(printf '%s' "$event" | jq -r .event)
    title=$(printf '%s' "$event" | jq -r '.title // empty')
    case "$kind" in
        tile.started)  echo "$(date +%T) on air: $title" >> ~/show-log.txt ;;
        tile.finished) [ "$title" = "Intro Theme" ] && obs-cmd scene switch "Main" ;;
    esac
done
```

(`obs-cmd` is one of several small OBS remote-control tools; any command works there.)
In fish:

```fish
leadstinger-cli watch | while read -l event
    set title (echo $event | jq -r '.title // empty')
    test (echo $event | jq -r .event) = tile.started; and echo "on air: $title"
end
```

For lights or video that should follow a tile exactly, a tile can also send OSC or MIDI
itself when it starts and stops: see **Messages** in the [README](../README.md).

## Vamp until cue

Walk-in music that loops until the host is ready, then plays out its ending: give the
tile a **vamp**, a section that loops until it's let go.

```bash
leadstinger-cli tile.set "Walk-in" --vamp-start 12 --vamp-end 28
```

(or tick **Vamp** on the inspector's Cue tab and drag its handles on the waveform). Start
it as usual. While it loops, the pad says **VAMPING**; the next press (a double-click, its
key or pad, or GO in the cue list) lets it go, and the pad says **PLAYING ON** while it
plays to the end. The press after that stops it. A Hold pad vamps while it's held and
plays on when it's let go.

In the cue list, GO lets a vamping cue play on and starts nothing else; the next GO
plays the next cue. To have the next cue start by itself when the music ends, set the
vamping cue's **Next cue** to Follow:

```bash
leadstinger-cli tile.set "Walk-in" --link follow
```

From another device, `leadstinger-cli tile.playOn "Walk-in"`, a Stream Deck key bound to
that command, or OSC `/ls/playon "Walk-in"` lets it go without touching the pad.
