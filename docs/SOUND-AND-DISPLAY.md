# Sound, screen modes and picture

How the parts work, what they need, and how to try them on real devices.

## Supported versions

| | Picture, touch, keys | The Mac's sound |
|---|---|---|
| macOS 11 and 12 | yes | **no** |
| macOS 13 and newer | yes | yes |
| Android 9 (API 28) and newer | yes | yes (AAudio) |

macOS 11 and 12 offer apps no way to record what the Mac plays. Doing it needs an
audio driver that is installed into the system, which SideScreen does not ship
and does not use. There the phone says *Audio unavailable* and why. The
microphone is never recorded, on any version.

## Sound

**Mac.** ScreenCaptureKit delivers the system's sound
(`apps/macos-host/src/audio.rs`). It is covered by the *Screen Recording*
permission. SideScreen's own sound is left out. It arrives in the system's sample
rate and channel count and is converted to 48 kHz, stereo, 16 bit.

**Cable.** Pieces of at most 100 ms travel inside the same encrypted connection
as the picture (message `AudioData`). At most 20 pieces wait to be sent; what
the cable cannot take in time is left out. The phone refuses a flood of pieces.

**Phone.** AAudio plays from a buffer of at most 400 ms
(`apps/android-client/src/sound.rs`). Volume and mute come on top of the phone's
media volume. The output is closed two seconds after the sound stops, when the
app leaves the screen and when the connection ends, and is opened again after
headphones are plugged in or out.

A capture that breaks, for example when the Mac sleeps, is tried again up to
three times, and again whenever the picture starts anew.

*Audio active* is only shown while sound arrives and the output takes it. It
does not prove that anything is audible: the phone's media volume may be zero.

## Keeping sound and picture together

The Mac stamps both from one clock. When the phone shows a picture, it notes the
difference between that picture's stamp and its own clock (`VideoClock`). Sound
is played 50 ms after the picture of its stamp, counting what still waits in the
phone's output.

- Up to 10 ms off is left alone.
- Up to 60 ms off is closed by dropping or repeating one frame at a time.
- Further off, the buffer jumps: late sound is dropped, early sound waits.

A still picture sends no new frames; the last measurement stays valid. Automated
tests simulate half an hour with a sound card that is a little fast or slow and
uneven delivery. They do not measure the delay of a real phone's speaker, which
can be large with Bluetooth headphones and is only partly known to the app.

## Screen modes

| Choice on the phone | What it does |
|---|---|
| As on Mac | What *Phone shows* says in the Mac's window |
| Extend | A real second desktop (`CGVirtualDisplay`), listed in the Mac's display settings |
| Mirror | A copy of what the Mac's main screen shows |

A choice made in the Mac's window while a phone is connected wins, and the phone
says so.

## Resolution and frame rate

*Native* (the phone's screen), *720p*, *1080p*, *1440p*, *4K* (offered only where
the phone or the Mac has that many pixels) and *Custom*. A custom size has a
longer side of 640 to 3840 and a shorter side of 360 to 2160, both even;
otherwise 1080p is used and the page says so.

- With **Extend** the Mac makes a desktop of that size. If macOS refuses it, the
  size chosen on the Mac is used and the page says so.
- Otherwise the size is only the largest picture to send. The Mac keeps its
  screen's shape and never makes the picture larger than the screen.
- Frame rate: the Mac's choice, 30 or 60 at most. A still screen sends fewer.

The page shows what the Mac reports it shows, not only what was asked for. A size
that the phone's decoder refuses is replaced by the last one that worked.

## Rendered-frame confirmation

The phone's retry and fallback logic (above) must know that a picture was
actually *shown*, not merely that a compressed frame reached the decoder's
input queue — accepting input proves nothing about what, if anything, came
out the other side. `sidescreen-session`'s `VideoSink` trait has two methods
for this: `generation(u64)`, called once whenever the decoder is (re)configured
(including on every resolution change and reconnect), and `rendered() ->
Vec<Rendered>`, polled without blocking from the same loop that reads the
cable, each `Rendered` tagged with the generation it is evidence for. Evidence
for any generation but the current one — a decoder already replaced by a
resolution change or a reconnect — is ignored, so a slow or delayed signal
from a decoder that no longer exists can never be mistaken for proof that the
current one works.

Two strengths of evidence exist, both available from every output buffer the
decoder actually releases with `render = true` after producing real output:

- **Every supported Android version (9, API 28, and up):** the decoder's own
  output thread treats a successful release of a real (non-empty) output
  buffer as evidence a picture was handed to the surface. This alone is
  enough to clear a stuck "waiting for a first picture" state and stop the
  retry/fallback timer.
- **Android 13 (API 33) and up:** additionally, the real platform confirmation
  (`AMediaCodec_setOnFrameRenderedCallback`) is asked for. It reports a
  picture rendered onto the output surface, not a picture seen on a display. This callback is
  resolved at runtime (`dlsym`) rather than linked, specifically so that the
  native library still loads on API 28, where the symbol does not exist.
  When it answers, the evidence is marked *confirmed*; confirmed evidence is
  remembered once seen and is never downgraded by a later, weaker signal for
  the same generation.

**Limitation:** even the "confirmed" signal is Android's word that the
decoder's buffer reached the `AImageReader`-backed virtual surface this app
renders to — not proof of real, vsync-timed composition onto a physical
display, since there is no physical display here. No stronger guarantee than
that exists through the public NDK for this kind of consumer.

A second, older and unrelated mechanism (`apps/android-client/src/app.rs`,
`Played::confirm`) also exists: it records, for the long-lived
*remembered working size* feature, the first time `AImageReader`'s own image
consumer successfully receives a picture after a resolution change. It is
genuine output-side evidence too, but answers a different, longer-lived
question ("has this size ever worked, across restarts") than the
protocol-level retry/timeout logic above ("is the decoder currently
configured still producing pictures"), so the two are kept deliberately
separate rather than merged.

When the phone sends a fresh-stream request (`StreamReset`, used when its own
retry/fallback logic gives up on the decoder), the reason it gives now also
reaches the Mac's status line, next to the picture size, when there is no more
pressing display-lifecycle problem to show instead.

## Picture size

| Choice | Result |
|---|---|
| Fit | All of the picture, shape kept, black bars |
| Fill | Covers the screen, shape kept, edges cut |
| 1:1 | One picture pixel on one screen pixel, centred |
| Custom | Zoom 25 to 400 % of Fit, moved across and down, shape kept or stretched |

Touches are converted back to places in the picture, so they hit what is under
the finger in all four. *Reset picture* returns to Fit.

## Testing on a real Mac and phone

These have **not** been done. Automated tests use stand-ins for the Mac's capture,
and the Mac code for sound and screen modes has only been type-checked.

1. Install both apps from the same build. On the Mac allow *Screen Recording* and
   *Accessibility*, then reopen SideScreen.
2. Connect, then play a video on the Mac. On macOS 13 or newer the phone should
   play it, and *Menu → Settings → Audio* should say *Audio active*. On macOS 11
   or 12 it should say *Audio unavailable* and why.
3. Watch someone speaking for ten minutes. Lips and words should stay together.
4. Try Quieter, Louder, Mute, Off and On. Plug headphones in and out.
5. Choose Extend. A second display should appear in the Mac's display settings;
   drag a window to the phone. Choose Mirror, then As on Mac.
6. Try each resolution, a custom one, and 30 and 60 frames. Compare what the page
   says with the Mac's display settings.
7. Try each picture size and click small buttons near the corners.
8. Put the Mac to sleep and wake it, pull the cable and plug it in again, and
   leave the phone app and come back. Picture, sound and settings should return.
9. After closing the connection, check that the Mac's displays are arranged as
   before.
