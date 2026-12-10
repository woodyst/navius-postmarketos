**Español** · [English](port.en.md)

# Notas del port a postmarketOS

Navius nació como aplicación de Ubuntu Touch: Qt5/QML sobre el SDK de Lomiri,
empaquetada con clickable. Este repositorio es el mismo programa funcionando
sobre postmarketOS (Alpine, musl) con Phosh. La lógica de navegación es la misma
y se porta a mano desde el repositorio de Ubuntu Touch cuando cambia allí; lo que
cambia es todo lo que tocaba plataforma.

## Capa de compatibilidad en vez de reescritura

El QML usaba `Lomiri.Components`, que fuera de Ubuntu Touch no existe. En lugar
de reescribir 34 ficheros QML se sustituyeron los dos objetos globales que
inyectaba el SDK, implementados en Rust y expuestos como propiedades de contexto
(`src/i18n_units.rs`):

- `units.gu(n)` — la unidad de rejilla con la que está medida toda la interfaz.
- `i18n.tr(texto)` — envoltorio de gettext.

Con eso, los ~2500 usos de `units.gu()` del QML siguen valiendo sin tocar una
línea, y los controles pasaron a QtQuickControls2 con estilo Material.

## Escala de la interfaz

En Ubuntu Touch, Lomiri arrancaba la app con `GRID_UNIT_PX` en el entorno de la
sesión y `devicePixelRatio = 1`: en el teléfono de referencia, 1 gu = 12 px
físicos, o sea 90 unidades de rejilla de ancho en vertical.

En Phosh no existe esa variable, y el compositor sí aplica escalado: con el
sistema al 300 %, Qt ve `devicePixelRatio = 3` y una pantalla de 360×800 px
*lógicos*. Fijar el grid unit a una constante daba el doble de tamaño que en
Ubuntu Touch.

Ahora se calcula al arrancar a partir de la geometría real de la pantalla, con
la referencia de Ubuntu Touch corregida por un factor medido en dispositivo
(1,7×, que es lo que resultó cómodo de leer). Se puede ajustar:

- En **Ajustes → Escala de interfaz**, que multiplica el valor calculado y se
  guarda en `navius.conf`. **No se sincroniza con el servidor**: depende de la
  pantalla y del escalado de cada dispositivo.
- Con `GRID_UNIT_PX=<px>` en el entorno, que lo fuerza (admite decimales).

Los bindings de QML que llaman a `gu()` no se reevalúan solos, así que el cambio
se aplica al reiniciar la aplicación.

## Giro del mapa (bearing)

El mapa gira a la **bisectriz del ángulo** que forman las líneas desde la
posición ajustada a la ruta hasta el punto más a la izquierda y el más a la
derecha alcanzables en `routeAheadSecs` segundos de ruta. Implementation
(`GpsSource._idealBisectorRad` + llamada desde el bloque de bearing de
`Main.qml`):

- **Media circular ponderada** de todos los bearings de los vértices dentro de
  la distancia look-ahead, con peso = distancia al vehículo (los lejanos,
  que describen hacia dónde va la curva, pesan más) y el punto de corte
  read-ahead con peso máximo. Elegir los extremos duros hacía que el target
  saltara de vértice y el mapa «deriveara» de lado a lado en curva.
- Vértices a <8 m del vehículo: su bearing es ruido → aportan la **dirección
  de rodadura**.
- Sin candidatos (fin de ruta, look-ahead corto): rumbo de rodadura, nunca el
  bearing anterior (se quedaba clavado girado al salir de una curva).
- Salto largo de posición (>50 m entre posición mostrada y último fix): el
  mapa va a rodadura y la bisectriz se pausa hasta que la posición se
  recalcule cerca.
- Debajo de ~5 km/h el rumbo se congela salvo giro real sostenido (>25° en
  >2 s).

Debug en pantalla: Opciones → «Debug ángulo de giro del mapa» (punto rojo de
corte a `routeAheadSecs` sobre la vía + líneas roja/azul/verde del ángulo).

## Día/noche y cambio de fuente de mapa

El estilo correcto (día/noche según la hora en modo auto) se reaplica **siempre**
que cambia la fuente de mapa (corte/recuperación de conexión, OSM Scout, caché):
los handlers `onDayUrlChanged`/`onNightUrlChanged`/etc. y el
`Connections { onUsingOsmScoutMapsChanged }` llaman a `applyLightMode()` sin
guardar `_layersInit` — ese flag queda a false justo al recargarse el style y
el relight se perdía, dejando el mapa en día hasta que lo corregía el timer de
60 s. Además, con el servidor de mapas caído el ping proactivo de 60 s sigue
reintentando (antes solo lo hacía el timer de recuperación de 5 min → «tarda
mucho en detectar que volvió la conexión»).

## Voz

Los cuatro motores siguen ahí, pero compilados de otra manera:

| Motor | En Ubuntu Touch | Aquí |
|---|---|---|
| Piper (neural) | binario glibc vendorizado | paquete propio `piper-tts`, compilado nativo para musl |
| Mimic HTS | vendorizado | recompilado desde fuente en el `build()` del APKBUILD |
| PicoTTS | vendorizado | igual, con dos correcciones de portabilidad a musl |
| espeak-ng | del sistema | del sistema |

El binario de Piper se instala como `/usr/bin/piper-tts` porque en Alpine el
nombre `piper` ya lo ocupa libratbag/Piper, una GUI para configurar ratones.

El APKBUILD de `piper-tts` compila con `-DFMT_HEADER_ONLY` y quita con
`patchelf` la dependencia de `libfmt.so`: la versión de fmt cambia entre
releases de Alpine (11 ↔ 12) y el binario enlazado dejaba de arrancar.
Sin este arreglo TODAS las frases no cacheadas caían a espeak (el daemon de
piper moría al iniciar) — de ahí el «salga de la rotonda» en la voz sintética.

Un intento anterior ejecutaba el binario oficial glibc de Piper a través de
`gcompat`. Funcionaba con frases de prueba y se caía con datos reales: el ABI de
excepciones de C++ de glibc no es compatible con la libstdc++ nativa de Alpine
que `gcompat` acaba cargando. Por eso se compila desde fuente.

## Precisión de posición (geoclue)

El plugin `geoclue2` de Qt pedía la precisión horizontal y geoclue 2.8.2 la
daba mal: `get_accuracy_from_hdop()` devolvía **0** para HDOP ≤ 1 (fix bueno),
y el plugin trata 0.0 como «precisión desconocida» — Navius no mostraba nada
(«±0 m» era mentira visual). Se arregla por dos vías complementarias:

1. **Aport geoclue parcheado** (fuente 2.8.2 + APKBUILD en el árbol de este
   proyecto, `~/prog_ia/navius/geoclue`): la estimación pasa a ser continua
   (≈ HDOP × 5 m, acotada). Además, el paquete Alpine no trae la unidad systemd
   de geoclue en el apk base: hay que recrearla (ver el README del árbol).
2. **Vía NMEA del módem** (`src/nmea_sat_source.h` + `src/satellite_source.h`):
   la misma fuente que da los satélites (GGA/GSA/RMC) aporta posición, velocidad
   y precisión del HDOP. Se aplica como **mando blando**: solo si difiere de la
   posición de geoclue menos de 2 km — un fix del chip desfasado no puede clavar
   la posición, pero un geoclue sin atributo de precisión sí se complementa.

El 0 que aún pudiera llegar de geoclue se trata como «sin dato» y la etiqueta
se oculta en vez de mostrar «±0 m».

## Satélites

El plugin `geoclue2` de Qt solo expone la posición agregada, sin datos por
satélite, y el plugin `geoclue` (v1) falla siempre porque ese servicio D-Bus ya
no existe. La vista de satélites lee el **NMEA crudo del módem por
ModemManager** (`src/nmea_sat_source.h`).

La constelación de cada satélite se deduce del *talker* de la frase
(`$GPGSV`, `$GLGSV`…) y, cuando el receptor emite un único `$GNGSV` con todo
mezclado —lo habitual en los módems de Qualcomm—, del rango del PRN según la
numeración de NMEA 0183 v4.10.

## Otras diferencias

- **Teclado en pantalla**: API D-Bus propia de Phosh (`sm.puri.OSK0`), porque
  Qt5 no trae integración con ella. `qml/NavTextInput.qml` sombrea el `TextInput`
  de QtQuick en todo el proyecto para engancharlo.
- **Google Maps**: era lo único que usaba QtWebEngine, que en postmarketOS solo
  existe para Qt6 y esta aplicación es Qt5. Se mantiene como proceso aparte:
  `extras/gmaps/navius-gmaps.qml` (Qt6) lanzado con `qmlscene` desde
  `src/nav_proc.rs`; el destino elegido vuelve por stderr y Navius lo trata como
  una ubicación compartida.
- **Content-Hub**: sustituido por el esquema `geo:` para recibir ubicaciones
  compartidas y por un FileDialog nativo para importar música.
- **Mapa**: paquete del sistema `mapbox-gl-qml` en vez de una librería
  vendorizada. El `pixelRatio` del mapa está calibrado para el
  `devicePixelRatio` que reporta Phosh, que no es el que reportaba Lomiri.

## Compilar

Ver [`packaging/README.md`](../packaging/README.md). En resumen:

```sh
pmbootstrap build --src /ruta/al/checkout navius   # iteración rápida
pmbootstrap build navius                           # reproducible, desde el tag
```

El aviso importante: `pmbootstrap` usa el APKBUILD que vive en el árbol de
pmaports, no el de este repositorio. Si tocas el empaquetado, copia los dos.
