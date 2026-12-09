# Depuración y simulación de GPS en Navius

*(Español; la versión en inglés vive en `docs/debug.en.md`.)*

## ¿Qué es esto?

Navius trae consigo un **simulador de GPS** para desarrollo y pruebas. Lo
uses o no, **viene desactivado por defecto** y no afecta a quien no
desarrolla: sin activarlo, no hay socket de escucha, sin temporizadores
nuevos, sin recolección de datos y sin superficie visible. El coste en
reposo de la build con el simulador apagado es idéntico al de una build sin
él (medido el 9/12/2026 en epo2: CPU y RSS dentro del ruido).

## Qué puede hacer quien lo activa

Con la opción activa (Ajustes → Depuración → «Sim GPS real»), Navius puede:

1. **Recibir una fuente GPS planeada** desde el exterior en vez del hardware:
   una traza reproduce `lat/lon/velocidad/precisión` como si fueran fixes.
2. **Reproducir ficheros GPX** del disco (los Ficheros que exporta el
   Diseñador de rutas de depuración de egpsistemas, o trazas grabadas).
3. **Emparejarse por TLS** con el Diseñador de rutas (misma red local,
   PIN de seis dígitos) para recibir ticks en vivo.
4. **Grabar Telemetría** de la sesión: lo que Navius recibió, retuvo,
   decidió y mostró, tick a tick.

## Qué recoge la Telemetría y dónde se guarda

Cada registro lleva: posición emitida y mostrada, ajuste a ruta, cuenta
muerta, rumbo, navegación (paso, indicación, velocidad, distancias, ETA),
avisos y estado del mapa. La posición es un dato **sensibles**: sólo viaja
por el canal local ya emparejado y se guarda en el dispositivo.

Se guarda en `~/.local/share/navius/ficheros_sim/`:

- `telemetria-<session_id>.jsonl` — el expediente de la sesión (sobrevive a
  reiniciar Navius).
- `registro.jsonl` — el registro de sesiones locales (arranque y cierre,
  casados por `session_id`).

Se puede borrar cualquier expediente desde el Diseñador o borrando el
fichero. No hay envío a terceros, analítica ni nube: todo es local.

## Cómo se activa y se empareja

1. Ajustes → **Depuración** → activa `debugMode` y «Sim GPS real».
2. Para emparejar con el Diseñador: la pantalla de Depuración muestra un
   **PIN de seis dígitos**; introduce el mismo en el Diseñador. La
   identidad se fija por huella + reto firmado: después no vuelve a hacer
   falta el PIN con el mismo par.
3. Para desactivarlo por completo: vuelve a Ajustes → Depuración y apaga
   las opciones. La escucha muere al instante y el dispositivo vuelve a la
   fuente de GPS hardware.

## Qué NO hace

- No cambia el comportamiento de la navegación: la simulación alimenta las
  mismas propiedades GPS que el hardware y la navegación no distingue una
  fuente de otra.
- No deja superficie oculta: con la opción desactivada no existe el socket,
  la cola ni los temporizadores del simulador (verificable: el puerto 47654
  no escucha).
- No afecta a quien no desarrolla: el simulador no se activa solo, nunca.
