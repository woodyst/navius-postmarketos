# Debugging and GPS simulation in Navius

*(Spanish version: `docs/depuracion.es.md`.)*

## What is this?

Navius ships with a **GPS simulator** for development and testing. Whether
you use it or not, it is **off by default** and does not affect anyone who
does not develop: while it is off there is no listening socket, no new
timers, no data collection and no visible surface. The idle cost of a build
with the simulator off is identical to a build without it (measured on
2026-12-09 on epo2: CPU and RSS within measurement noise).

## What enabling it allows

With the option on (Settings → Debug → "Sim GPS real"), Navius can:

1. **Receive a planned GPS source** instead of the hardware: a trace
   replays `lat/lon/speed/accuracy` as if they were fixes.
2. **Replay GPX files** from disk (the Ficheros exported by the egpsistemas
   debug Route Designer, or recorded traces).
3. **Pair over TLS** with the Route Designer (same local network, six-digit
   PIN) to receive ticks live.
4. **Record Telemetry** of the session: what Navius received, retained,
   decided and showed, tick by tick.

## What the Telemetry records and where it is stored

Each record carries: emitted and shown position, route snapping, dead
reckoning, heading, navigation (step, instruction, speed, distances, ETA),
alerts and map state. Position is **sensitive** data: it only travels over
the already-paired local channel and stays on the device.

It is stored in `~/.local/share/navius/ficheros_sim/`:

- `telemetria-<session_id>.jsonl` — the session's expediente (survives a
  Navius restart).
- `registro.jsonl` — the local session register (start and close, matched
  by `session_id`).

Any expediente can be deleted from the Route Designer or by removing the
file. Nothing is sent to third parties, no analytics, no cloud: it is all
local.

## How to enable and pair

1. Settings → **Debug** → enable `debugMode` and "Sim GPS real".
2. To pair with the Route Designer: the Debug screen shows a **six-digit
   PIN**; enter the same one in the Designer. Identity is fixed by
   fingerprint + signed challenge: the PIN is not needed again for the same
   pair.
3. To disable it completely: go back to Settings → Debug and turn the
   options off. The listener dies instantly and the device returns to the
   hardware GPS source.

## Map-rotation debugging (1.0.19)

The map bearing works like this: on every **real fix** a target angle is
latched, and a 10 Hz timer eases the map rotation toward it (duration =
interval between fixes, smoothstep). The target depends on "Predictive map
rotation" (Settings → Navigation):

- **On**: bisector = distance-weighted circular mean of the route vertices
  ahead (front cone ±90°, smooth attenuation between 60° and 90°,
  vertices closer than 8 m replaced by the driving direction) plus the
  read-ahead point at `routeAheadSecs`. A missing extreme is replaced by a
  virtual line along the driving direction. The target never turns more
  than 12° relative to the previous one (per-fix limit; the following fixes
  cover the rest).
- **Off**: driving direction = exact angle between the last two raw fixes
  (recomputed only when the fix advances ≥2 m).

The debug plane (`showAheadArcDebug`, on with `debugMode`) draws, anchored
to the vehicle marker in the rotated map frame:

- **Yellow**: the applied target angle (`tgt − bearing`).
- **Green**: the real computed bisector (what the algorithm asks for before
  caps and fallbacks; if it diverges from the yellow line, a cap, the
  anticipation or a fallback substituted the bisector).
- **Red/blue**: the angular extremes of the vertex cone.
- **Cyan "f-1" and green "f0"**: the two raw fixes that define the driving
  direction, with their white segment.

In simulation/replay (including `reproduce`) the raw fix owns the display:
the vehicle is drawn on the received position, interpolated ticks do not
move it, and the latency lead (`gpsLeadS`) is disabled — there is no real
latency to compensate. Real driving keeps the 1 s lead (HAL→LLS→D-Bus
compensation, commit 29c3e60).

Related debug commands:

- `cargarruta <gpx>` — loads a GPX from disk as a navigation route (shape +
  destinations), so route snapping and the bisector work during playback.
- `reproduce <gpx>` — feeds the GPS with the GPX trace.

The ack (`navius_ack`) publishes rotation diagnostics: `tgt=` (target),
`bb=` (current bearing), `dd=` (driving direction), `fa=` (angle between
the two debug fixes), `pb=` (predictive on) and `isR=` (real tick).

## What it does NOT do

- It does not change navigation behaviour: the simulation feeds the same
  GPS properties as the hardware and navigation cannot tell the sources
  apart.
- It leaves no hidden surface: with the option off the simulator's socket,
  queue and timers do not exist (verifiable: port 47654 is not listening).
- It does not affect anyone who does not develop: the simulator never
  turns itself on.
