# X1 Syndicate

Use a **Native Instruments TRAKTOR X1 MK3** with the **Syndicate** DJ app on
Windows and macOS: every button, knob and encoder, LED feedback, and all five
OLED screens.

The app talks to the X1 directly over USB HID and to Syndicate over OSC, so no
MIDI drivers or virtual ports are needed. It's a small native app (a few MB)
written in Rust.

## Setup

1. **X1 in HID mode** (the normal mode, not MIDI mode).
2. **Quit Native Instruments' hardware service.** While `NIHardwareAgent`
   (macOS) or `NIHardwareService` (Windows) runs, the X1 screens stay dark.
   The tray icon turns red and names it when it's running.
3. **Syndicate → Settings → OSC:** turn OSC input on (port 9090), feedback on
   (127.0.0.1:9096), and under **SUBSCRIPTIONS** enable every subscription.
4. Download the latest release and start **X1 Syndicate** (on macOS, move it
   to Applications first). A small window shows the X1, Syndicate and Denon
   player connections, the beatmatching view, sync, **Swap decks**, **Start at
   login**, updates and **Quit**. Closing the window keeps the app running in
   the system tray / menu bar; click the icon to open it again. The icon's dot:
   - green: X1 and Syndicate connected
   - orange: waiting for the X1 or for Syndicate feedback
   - red: an NI service is blocking the screens

**Updates are automatic.** At startup the app installs a newer release by
itself; while running it only offers **Update to … (restart)** in the menu, so
a set is never interrupted. On Windows the app installs itself to
`%LOCALAPPDATA%\X1 Syndicate\app` (with a Start Menu shortcut) so it can update
without admin rights. Starting the app again closes the copy that's running.

## Layout (each side controls its deck)

![X1 MK3 layout for Syndicate](docs/x1-layout-normal.svg)

<details>
<summary>With SHIFT held, and with ≡ (filter) on</summary>

![X1 MK3 layout with SHIFT held](docs/x1-layout-shift.svg)

![X1 MK3 layout with the filter layer on](docs/x1-layout-filter.svg)

</details>

An interactive version with a layer switch is in [`docs/layout.html`](docs/layout.html)
(open it in a browser). After changing the layout, regenerate the images with
`node docs/render-diagram.mjs`.


| Control | Normal | With SHIFT |
|---|---|---|
| Knobs 1–4 | Volume, EQ high / mid / low (≡ on: Volume, Filter, Resonance, Width) | Trim, FX macro 1–3 |
| Round buttons 1–4 | Headphone cue, FX, Mute, Solo | |
| Top ← → | Skip beat back / forward | Browser columns left / right |
| Browse encoder | Scroll list; push loads this deck | **Nudge** (jog-style phase bend); push enter / back |
| Loop encoder | Loop length; push loop on/off | **Master BPM ±0.01** (±0.1 turned fast); push loop in |
| Hot cues 1–4 | Hot cues 1–4 | Hot cues 5–8 |
| Lower ← → | Pitch bend while held | Key down / up |
| CUE / REV | Cue, Backspin | Slip cue |
| PLAY / SYNC | Play/Pause, Sync | Tempo master |
| ≡ | Toggle knobs between EQ and FILTER (lit = filter) | Match master BPM to the SC6000 |

### Syncing Syndicate to the players (Ableton Link)

Turn on **Lock Syndicate to the Denon players** in the window and set
Syndicate's clock to **Ableton Link** once. The app then runs a Link session
that follows the player deck that is **playing and set to MASTER**: tempo and
beat, with bars aligned. While no player deck is MASTER and playing (all
stopped, or a track only loaded and being matched by hand), Syndicate keeps
its own tempo and leads; press MASTER on a playing player deck to follow it
again. Syndicate's engine locks to
it, so decks on SYNC play in time with the SC6000s. The window shows when
Syndicate has joined ("1 Link peer") and what it's locked to; the X1's centre
screen shows **LINK** when Syndicate is locked (outlined **LINK?** while
waiting for Syndicate or a playing deck). If Syndicate's
kick lands slightly off the players' (different audio latency), turn **SHIFT +
browse encoder** on the X1 while locked (1 ms per click, 5 ms turned fast; the
centre screen shows the offset) or drag **Offset** in the window. The offset is
remembered.

### Two X1s (decks 1–4)

Connect a second X1 MK3 and it controls **decks 3/4** and mixer channels 3/4
with the same layout (turn on 4 decks in Syndicate). When a unit connects its
screens show **DECKS 1 / 2** or **DECKS 3 / 4** for two seconds. Each unit is
remembered by its serial number, so it keeps its decks after replugging; use
**Swap X1 decks** in the tray menu to swap them. Both centre screens show the
master BPM and the SC6000 phase meter.

### Beatmatching to Denon SC6000s (StageLinQ)

The app finds Denon / Engine DJ players (SC6000, Prime…) on the local network
over StageLinQ and reads their BPM and live beat position; the tray menu shows
how many it found. The computer must be on the players' network: plug it into
the players' switch (Wi-Fi may or may not carry StageLinQ).

While a player deck is playing, the top centre screen shows its BPM next to
Syndicate's master BPM, the difference, and a **phase meter** (marker right of
centre = Syndicate ahead, a filled block = in phase).

The players and Syndicate reach your ears with different delays (USB audio,
the mixer, the network). Set **Latency offset** in the window once: when the
kicks sound together, move it until the meter is centred. From then on a
centred meter means the kicks land together in the room. It follows the player's
sync-master deck, or else the first playing deck.

Leave Syndicate's decks on SYNC so they follow the master tempo, then:

1. **SHIFT + ≡** sets Syndicate's master BPM to the player's exact BPM (or dial
   it with **SHIFT + loop encoder**, ±0.01).
2. Line up the beat with **SHIFT + browse encoder** (nudge) or the lower
   **← →** (pitch bend while held), watching the phase meter.

Knobs use soft takeover: after switching EQ/FILTER or holding SHIFT, a knob
only takes control once it passes the current value (an arrow on the screen
shows where the knob is until then).

Screens: top left/right show mixer channel 1/2, top centre the master BPM and
beat, the middle screens deck 1/2 (title, BPM, key, remaining time, bar.beat,
loop, progress).

## Customising

The mapping is a JSON file in the settings folder
(`%APPDATA%\X1 Syndicate` or `~/Library/Application Support/X1 Syndicate`).
Each control has a `type` (`trigger`, `momentary`, `toggle`, `step`, `value`,
`hotcue`, `bend`, `absolute_step`, `nudge`, `layer_toggle`) and an OSC
`address` from Syndicate's **OSC API** window; prefix a key with `shift+` for
the SHIFT layer or `filter+` for the ≡ layer. Delete the file to get the
defaults back. Restart the app after editing.

## Licence

X1 Syndicate is free software under the [GNU General Public License v2.0 or
later](LICENSE). It uses [Ableton Link](https://www.ableton.com/link/) (GPL)
through [rusty_link](https://github.com/anzbert/rusty_link).

## Building

```
cargo run -- --console --verbose     # run with the log in the terminal
cargo test                           # also writes target/screens.pgm, a preview of all screens
cargo build --release
cargo run --example link_probe       # joins the Link session and prints its tempo / beat
```

Building needs CMake and a C++ compiler (for Ableton Link).

Pushing to `main` builds the Windows and macOS (universal) apps with GitHub
Actions; pushing a `v*` tag publishes them as a release.

### Protocol notes

- Input report `0x01`: 48 button bits, four 4-bit encoder counters, eight
  12-bit knobs.
- LED report `0x80`: 49 brightness bytes; LED slot = button number + 2
  (SHIFT = slot 0), slots 36–48 are the side light strips.
- Screens `0xE0`–`0xE4` (top left, top centre, top right, middle left, middle
  right): four transfers per frame, header `x=0, y_page, 128, 2` (u16 LE)
  plus 256 column bytes, bit 0 = top pixel, **0 = lit**.
- Never write report `0xA0`; it can leave the screens scrambled until the X1
  is replugged.
