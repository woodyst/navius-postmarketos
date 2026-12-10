[Español](port.es.md) · **English**

# postmarketOS port notes

Navius started as an Ubuntu Touch application: Qt5/QML on the Lomiri SDK,
packaged with clickable. This repository is the same program running on
postmarketOS (Alpine, musl) with Phosh. The navigation logic is the same and is
ported by hand from the Ubuntu Touch repository whenever it changes there; what
differs is everything that touched the platform.

## A compatibility layer instead of a rewrite

The QML used `Lomiri.Components`, which does not exist outside Ubuntu Touch.
Rather than rewriting 34 QML files, the two global objects the SDK injected were
reimplemented in Rust and exposed as context properties
(`src/i18n_units.rs`):

- `units.gu(n)` — the grid unit the whole interface is measured in.
- `i18n.tr(text)` — a gettext wrapper.

With those, the ~2500 `units.gu()` call sites keep working untouched, and the
controls moved to QtQuickControls2 with the Material style.

## Interface scale

On Ubuntu Touch, Lomiri started the app with `GRID_UNIT_PX` in the session
environment and `devicePixelRatio = 1`: on the reference phone, 1 gu = 12
physical px, i.e. 90 grid units across in portrait.

Phosh has no such variable, and the compositor does apply scaling: with the
system at 300 %, Qt sees `devicePixelRatio = 3` and a 360×800 *logical* pixel
screen. Pinning the grid unit to a constant made everything twice the size it
had on Ubuntu Touch.

It is now computed at startup from the real screen geometry, using the Ubuntu
Touch reference corrected by a factor measured on device (1.7×, which is what
turned out comfortable to read). It can be adjusted:

- Under **Settings → Interface scale**, which multiplies the computed value and
  is stored in `navius.conf`. It is **not synced to the server**: it depends on
  each device's screen and scaling factor.
- With `GRID_UNIT_PX=<px>` in the environment, which forces it (decimals
  allowed).

QML bindings that call `gu()` are not re-evaluated on the fly, so the change
applies when the application restarts.

## Speech

The same four engines, built differently:

| Engine | On Ubuntu Touch | Here |
|---|---|---|
| Piper (neural) | vendored glibc binary | own `piper-tts` package, built native for musl |
| Mimic HTS | vendored | rebuilt from source in the APKBUILD's `build()` |
| PicoTTS | vendored | same, with two musl portability fixes |
| espeak-ng | system | system |

Piper's binary installs as `/usr/bin/piper-tts` because in Alpine the name
`piper` is already taken by libratbag/Piper, a GUI for configuring mice.

The `piper-tts` APKBUILD builds with `-DFMT_HEADER_ONLY` and strips the
`libfmt.so` dependency with `patchelf`: the fmt version changes between Alpine
releases (11 ↔ 12) and the linked binary stopped starting. Without this fix
every non-cached phrase fell back to espeak (the piper daemon died at startup).

## Position accuracy (geoclue)

Qt's `geoclue2` plugin asked for horizontal accuracy and geoclue 2.8.2 gave it
wrong: `get_accuracy_from_hdop()` returned **0** for HDOP ≤ 1 (a good fix), and
the plugin treats 0.0 as "unknown" — Navius showed nothing ("±0 m" was a visual
lie). Fixed on two complementary fronts:

1. **Patched geoclue aport** (2.8.2 source + APKBUILD kept in the project tree):
   the estimate becomes continuous (≈ HDOP × 5 m, bounded). Note the Alpine
   package does not ship geoclue's systemd unit in the base apk — it has to be
   recreated (see the tree's README).
2. **Modem NMEA path** (`src/nmea_sat_source.h` + `src/satellite_source.h`):
   the same source that feeds the satellite view (GGA/GSA/RMC) provides position,
   speed and HDOP-based accuracy. Applied as a **soft override**: only when it
   differs from geoclue's position by less than 2 km — a stale chip fix must not
   pin the position, but a geoclue fix without an accuracy attribute is worth
   complementing.

A 0 that may still arrive from geoclue is treated as "no data" and the label is
hidden instead of showing "±0 m".

## Map rotation (bearing)

The map rotates to the **bisector of the angle** formed by the lines from the
route-snapped position to the farthest reachable point on the left and on the
right within `routeAheadSecs` seconds of route (`GpsSource._idealBisectorRad`
+ the bearing block in `Main.qml`):

- **Circular weighted mean** of all bearings of the vertices within the
  look-ahead distance, weighted by distance to the vehicle (farther points,
  which describe where the curve goes, weigh more), with the read-ahead cutoff
  point weighted maximum. Picking hard min/max extremes made the target jump
  between vertices and the map "drift" side to side in curves.
- Vertices closer than 8 m: their bearing is noise → they contribute the
  **driving direction** instead.
- No candidates (end of route, short look-ahead): driving direction, never the
  previous bearing (it stayed stuck rotated when leaving a curve).
- Long position jump (>50 m between displayed position and last fix): the map
  goes to driving direction and the bisector pauses until the position
  recalculates nearby.
- Below ~5 km/h the heading freezes unless there is a real sustained turn
  (>25° in >2 s).

On-screen debug: Settings → "Debug map rotation angle" (red cutoff point at
`routeAheadSecs` on the road + red/blue/green angle lines).

## Day/night and map source changes

The correct style (day/night by hour in auto mode) is reapplied **whenever**
the map source changes (connection drop/restore, OSM Scout, cache): the
`onDayUrlChanged`/`onNightUrlChanged`/… handlers and the
`Connections { onUsingOsmScoutMapsChanged }` call `applyLightMode()` without
gating on `_layersInit` — that flag is false exactly while the style reloads and
the relight was lost, leaving the map in day until the 60 s timer corrected it.
Also, with the map server down the 60 s proactive ping keeps retrying (before,
only the 5 min recovery timer did → "it takes ages to notice the connection is
back").

An earlier attempt ran Piper's official glibc binary through `gcompat`. It
worked on test phrases and crashed on real data: glibc's C++ exception ABI is
not compatible with Alpine's native libstdc++, which `gcompat` ends up loading.
Hence building from source.

## Satellites

Qt's `geoclue2` plugin only exposes the aggregated position, with no per
satellite data, and the legacy `geoclue` (v1) plugin always fails because that
D-Bus service no longer exists. The satellite view reads **raw NMEA from the
modem through ModemManager** (`src/nmea_sat_source.h`).

Each satellite's constellation comes from the sentence talker (`$GPGSV`,
`$GLGSV`…) and, when the receiver emits a single `$GNGSV` with everything mixed
together — the common case on Qualcomm modems — from the PRN range as numbered
by NMEA 0183 v4.10.

## Other differences

- **On-screen keyboard**: Phosh's own D-Bus API (`sm.puri.OSK0`), since Qt5 has
  no integration with it. `qml/NavTextInput.qml` shadows QtQuick's `TextInput`
  across the project to hook it up.
- **Google Maps**: it was the only user of QtWebEngine, which on postmarketOS
  exists for Qt6 only and this application is Qt5. It survives as a separate
  process: `extras/gmaps/navius-gmaps.qml` (Qt6) launched with `qmlscene` from
  `src/nav_proc.rs`; the chosen destination comes back over stderr and Navius
  handles it like a shared location.
- **Content-Hub**: replaced by the `geo:` scheme for incoming shared locations
  and a native FileDialog for importing music.
- **Map**: the system `mapbox-gl-qml` package instead of a vendored library. The
  map's `pixelRatio` is calibrated for the `devicePixelRatio` Phosh reports,
  which is not the one Lomiri reported.

## Building

See [`packaging/README.md`](../packaging/README.md). In short:

```sh
pmbootstrap build --src /path/to/checkout navius   # fast iteration
pmbootstrap build navius                           # reproducible, from the tag
```

The one gotcha: `pmbootstrap` uses the APKBUILD living in the pmaports tree, not
the one in this repository. If you touch packaging, copy both.
