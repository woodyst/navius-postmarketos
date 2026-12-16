**Español** · [English](README.en.md)

# Navius — postmarketOS

Port de [Navius](https://github.com/woodyst/navius) — navegador GPS offline basado
en OpenStreetMap — desde Ubuntu Touch / Lomiri a **postmarketOS con Phosh**.

Misma app y misma lógica de navegación que la versión de Ubuntu Touch; cambia la
capa de plataforma: interfaz sobre QtQuickControls2 en vez de Lomiri.Components,
empaquetado APK (`abuild`/`pmbootstrap`) en vez de click, y motores de voz
recompilados de forma nativa para musl/Alpine.

Probado en un Xiaomi POCO X3 NFC (`qcom-sm7150`) con Phosh. Cualquier dispositivo
aarch64 con postmarketOS y Phosh debería servir.

## Qué trae

- Navegación guiada con voz (Valhalla), rutas offline y online.
- Mapas vectoriales (mapbox-gl-qml) online u offline vía OSM Scout Server.
- Radares fijos y de tramo con caché local persistente — si las fuentes
  online caen, los radares guardados siguen funcionando y se avisa con un
  aviso permanente en la barra de estado («radares de caché» o «no disponibles»).
- Dead reckoning en túneles (posición por shape de ruta, IMU como señal).
- Vista de satélites GNSS (GPS, GLONASS, Galileo, BeiDou) leyendo NMEA
  directamente de ModemManager.
- Precisión de posición real mostrada (±X m): geoclue con la estimación del
  HDOP parcheada y, de respaldo, la precisión del NMEA del módem.
- Modo día/noche automático que se reaplica al instante al cambiar la fuente
  de mapa (conexión/corte, OSM Scout) — sin esperar al siguiente ciclo.
- Recálculo de ruta sin conexión: aviso permanente de «recálculo pendiente»
  y recuperación automática cuando vuelve internet.
- Giro del mapa continuo y exacto: el ángulo se fija con precisión en cada
  posición real y el mapa gira hacia él de forma suave, sin giros a bandos ni
  saltos bruscos en curvas cerradas. Opción «Giro de mapa predictivo» en
  Ajustes: activada, el mapa anticipa el giro siguiendo la ruta (bisectriz);
  desactivada, sigue el rumbo de marcha sin anticipar.
- Voz en 4 motores: Piper (neural), Mimic HTS, PicoTTS y espeak-ng.
- Interfaz en 12 idiomas.

## Compilar

El paquete se construye con [pmbootstrap](https://postmarketos.org/pmbootstrap).
Hacen falta dos aports que no están en pmaports oficial y viven en el árbol local
(`pmaports/temp/`): `navius` (este proyecto) y `piper-tts` (rhasspy/piper
compilado desde fuente para musl — el paquete `piper` de Alpine es libratbag/Piper,
una GUI para ratones gaming sin ninguna relación). `piper-tts` se compila con
`-DFMT_HEADER_ONLY` y sin enlazar `libfmt` (la versión de fmt cambia entre
 releases de Alpine y el binario dejaba de arrancar).

```sh
# iteración rápida: compila desde un árbol de fuentes local sin commitear
pmbootstrap build --src /ruta/a/navius_postmaketos navius

# build reproducible desde el aport
pmbootstrap build navius
```

Instalar el `.apk` resultante en el dispositivo:

```sh
pmbootstrap sideload --host <dispositivo> --user <usuario> navius
# o a mano:
#   scp navius-*.apk usuario@dispositivo:/tmp/
#   sudo apk add --allow-untrusted /tmp/navius-*.apk
```

### Mapas en local

Para rutas y mapas sin conexión hace falta **OSM Scout Server**. En Alpine con
mapas por región está en el repositorio `community`:

```sh
sudo apk add osmscout-server
```

En **postmarketOS edge**, si no está en `community`, se instala como Flatpak:

```sh
flatpak install flathub io.github.rinigus.OSMScoutServer
```

No hay que arrancarlo a mano: Navius lo lanza cuando lo necesita (activación
D-Bus), lo comprueba pasivamente cada 15 s para saber en todo momento si está
disponible, y si marcas «usar OSM Scout» en Ajustes lo levanta directamente al
arrancar — antes había que ir a Opciones → «Detectar» a mano. **La primera vez
hay que descargar los mapas de tu región desde su propia interfaz, y con el motor
de rutas Valhalla activado** — recién instalado no trae mapas, y si descargas la
región sin la parte de Valhalla el buscador funciona pero el cálculo de ruta no
(falta la subcarpeta `valhalla/` con las teselas de enrutado). Si el servidor
local no da rutas, Navius cae al servidor de rutas online como respaldo, y si el
servidor local muere con el modo local activo, avisa y vuelve al online solo.

### Precisión de posición: parche de geoclue (opcional)

Para que la precisión (±X m) llegue por la vía normal de Qt, el aport geoclue de
Alpine trae un parche pequeño: `get_accuracy_from_hdop()` devolvía 0 para HDOP
≤ 1 y el plugin Qt lo trata como «precisión desconocida». El aport parcheado
(fuente 2.8.2 + APKBUILD + instrucciones) vive en el árbol del proyecto,
`geoclue/`. Sin él, Navius igualmente muestra precisión: la saca del NMEA del
módem como respaldo (ver `docs/port.es.md`).

### Dependencias que conviene conocer

El `.apk` declara todo lo que necesita, así que `apk add` lo resuelve solo. Dos que
importan al instalar a mano en un postmarketOS muy recortado:

- **`qt5-qtbase-sqlite`** — controlador SQLite de Qt. Sin él fallan la caché de
  tiles del mapa y el almacenamiento local (`SQLite driver not found`).
- **`pulseaudio-utils`** — aporta `pactl`, que Navius usa para resolver el altavoz
  por defecto. En **postmarketOS edge** (PipeWire reciente), abrir el audio contra
  el «sink por defecto» sin nombrarlo se cuelga (`pa_simple_new` → `Timeout`) pese a
  que `pactl`/`paplay` funcionen; Navius averigua el nombre del altavoz y lo pasa
  explícito. En v26.06 no hacía falta, pero el arreglo vale para ambas versiones.

### Fuentes de terceros no versionadas aquí

Por tamaño, el árbol de Mimic1 (`extras/mimic`, ~320 MB con `lang/`) se
sincroniza desde el repo de la versión de Ubuntu Touch antes de compilar. El
`build()` del APKBUILD lo recompila nativamente para musl/aarch64.

## Diferencias respecto a la versión de Ubuntu Touch

- **UI**: QtQuickControls2 nativo (estilo Material) en lugar de Lomiri.Components,
  con una capa de compatibilidad que reimplementa `units.gu()` e `i18n.tr()`.
- **Escala**: el grid unit se calcula al arrancar a partir de la geometría real de
  la pantalla y del `devicePixelRatio` del compositor, en vez de venir de una
  variable de entorno de la sesión. Ajustable en Preferencias → Escala de interfaz,
  o forzable con `GRID_UNIT_PX`.
- **Mapa**: paquete del sistema `mapbox-gl-qml`, no una librería vendorizada.
- **Google Maps**: no va embebido (QtWebEngine solo existe para Qt6 en postmarketOS
  y esta app es Qt5). El mismo visor (`extras/gmaps/navius-gmaps.qml`) corre como
  proceso aparte con el `qmlscene` de Qt6; requiere `qt6-qtdeclarative` y
  `qt6-qtwebengine` (dependencias del paquete). Sin ellos el botón no aparece.
- **Teclado en pantalla**: API D-Bus propia de Phosh (`sm.puri.OSK0`), porque Qt5
  no trae integración nativa con ella.
- **Satélites**: NMEA vía ModemManager. El plugin `geoclue2` de Qt solo expone la
  posición agregada, sin datos por satélite.
- **Content-Hub** sustituido por el esquema `geo:` para compartir ubicación y por
  un FileDialog nativo para importar música.
- **Empaquetado**: APKBUILD/abuild en vez de clickable.

Los cambios de lógica "core" (routing, tracking, alertas) se portan a mano desde el
repo de Ubuntu Touch: no hay sincronización automática entre ambos.

## Depuración

```sh
NAVIUS_DEBUG=1 navius        # trazas de GPS/NMEA por stderr
GRID_UNIT_PX=6 navius        # forzar el tamaño del grid unit
```

## Documentación

- [Instalación en postmarketOS](docs/instalacion.es.md) — [English](docs/install.en.md)
- [Notas del port](docs/port.es.md) — [English](docs/port.en.md)
- [Depuración y simulación de GPS](docs/depuracion.es.md) — [English](docs/debug.en.md)
- [API de depuración (especificación pública)](docs/API-DEPURACION.md)
- [Empaquetado](packaging/README.md)

## Licencia

GPL-3.0-or-later, igual que la versión de Ubuntu Touch.
