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

## What it does NOT do

- It does not change navigation behaviour: the simulation feeds the same
  GPS properties as the hardware and navigation cannot tell the sources
  apart.
- It leaves no hidden surface: with the option off the simulator's socket,
  queue and timers do not exist (verifiable: port 47654 is not listening).
- It does not affect anyone who does not develop: the simulator never
  turns itself on.
