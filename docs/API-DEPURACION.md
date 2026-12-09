# API de depuración de Navius — especificación pública (v1)

Superficie propia: un tercero puede construir su propio productor de ticks
siguiendo sólo este documento (FR-43). Versionado: **aditivo** — los tipos
nuevos se añaden al final del registro y los mensajes antiguos no cambian de
significado; un cliente antiguo con un Navius nuevo recibe tipos que ignora,
y un cliente nuevo con un Navius antiguo recibe un `error` de protocolo
ante un tipo que no conoce (nunca se entregan a medias).

## 1. Transporte y sesión

- TCP sobre TLS (rustls 1.2/1.3) en el puerto **47654**, sólo con la opción
  de depuración activa. Certificado auto-firmado: la identidad la da el
  protocolo, no la PKI.
- Cuadros con cabecera `version(1) tipo canal secuencia` + carga JSON.
- Sesión única por dispositivo; la reserva de reconexión dura 30 s (§5 del
  contrato interno).
- Canales: `tick`(0) ticks, `ctl`(1) control, `tel`(2) telemetría,
  `file`(3) ficheros, `mirror`(4) espejo. Colas con tope: tick/ctl 1 MiB,
  tel/file 4 MiB, mirror 8 MiB; al llenarse se descartan los viejos y
  `tel` señala `tel_dropped`.

## 2. Registro de tipos (congelado 1..22, acumulativo desde 23)

| # | Tipo | Canal | Sentido | Payload |
|---|---|---|---|---|
| 1 | hello | ctl | ambos | `{canal_version, producto, version, dispositivo_id, ts, huella_disenador}` |
| 2 | pair_begin | ctl | diseñador→teléfono | PIN + material de emparejamiento |
| 3 | pair_ok | ctl | teléfono→diseñador | — |
| 4 | pair_rechazado | ctl | teléfono→diseñador | motivo |
| 5 | auth_challenge | ctl | diseñador→teléfono | reto firmado |
| 6 | auth_responde | ctl | teléfono→diseñador | firma |
| 7 | session_end | ctl | ambos | motivo |
| 8 | error | ctl | ambos | `{code, mensaje}` |
| 9 | estado_req | ctl | diseñador→teléfono | `{}` |
| 10 | estado | ctl | teléfono→diseñador | estado del dispositivo |
| 11 | clock_probe | ctl | ambos | `{t1}` |
| 12 | clock_reply | ctl | ambos | `{t1,t2,t3}` |
| 13 | relleno | mirror | banco | carga de prueba |
| 14 | tick | **tick** | diseñador→teléfono | `{n, t_modelo_ms, lat, lon, spd_ms, acc_m, ok}` |
| 15 | session_progress | ctl | teléfono→diseñador | `{sesion_id, n_entregado, entregados, retardo_emision_ms, reloj_offset_ms, ticks_perdidos[], en_pausa, factor_x100}` |
| 16 | emision_fin | ctl | diseñador→teléfono | motivo |
| 17 | reproduccion | ctl | diseñador→teléfono | `{op: pause|resume|speed|seek|stop, …}` |
| 18 | file_push | ctl | diseñador→teléfono | `{nombre, tamaño, sha256, version}` |
| 19 | file_trozo | **file** | diseñador→teléfono | `{nombre, offset, datos(base64)}` |
| 20 | file_ready | ctl | teléfono→diseñador | `{nombre, estado, desde, …}` |
| 21 | panel_decision | ctl | teléfono→diseñador | decisión del humano |
| 22 | session_start | ctl | diseñador→teléfono | `{sesion_id, modo:"local", fichero, fichero_hash, …}` |
| 23 | tel_lote | **tel** | teléfono→diseñador | `{datos}` — JSON del drenaje de Telemetría |
| 24 | tel_orden | ctl | diseñador→teléfono | `{orden: "suspend"|"resume"}` |
| 25 | snapshot_req | ctl | diseñador→teléfono | `{}` |
| 26 | snapshot | ctl | teléfono→diseñador | `{datos}` — estado corriente + accionables |

## 3. Telemetría (esquema ver 1)

Cada línea del expediente `telemetria-<session_id>.jsonl` es un lote:
`{"ver":1,"sesion":"<8hex>","build":"<versión>","sens":["lat","lon"],"n_reg":N,"reg":[…]}`.

Campos por registro (todos numéricos salvo los indicados; los **sensibles**
marcados): flags de grupo en `flags` (bit 0 GPS, 1 navegación, 2 aviso,
3 mapa, 4 evento):

| Campo | Tipo/unidad | Origen |
|---|---|---|
| `t` | i64, ms monótonos | reloj del proceso |
| `n` | i32, nº de tick (−1 = evento sin tick) | feed |
| `lat`,`lon` | f64, **sensibles** — emitida y mostada | puerto GPS / navegación |
| `kmh`,`acc` | f32 | puerto GPS |
| `fix` | bool | puerto GPS |
| `fuente` | u8: 0 feed, 1 canal, 2 hardware | — |
| `paso`,`dist_paso`,`restante`,`eta`,`kmh_mostrada`,`ruta_id`,`rumbo_via`,`dist_ruta`,`dr_desde` | navegación (grupo 1) | navegación |
| `mapa_*` | mapa (grupo 3) | visor |
| `evento`,`magnitud` | evento de UI (grupo 4): 1 radar, 2 quita, 3 indicación, 4 recálculo, 5/6 cuenta muerta | UI |

## 4. Códigos de error (cerrados)

`protocolo` (cuadro mal formado o tipo fuera de registro — corta),
`control_rechazado` (orden imposible — no corta), `fuera_de_sesion`,
`origen_no_local`. La lista completa vive en
`rd-core/src/enlace/canal/rechazo.rs` (misma fuente para los dos extremos).

## 5. Productor de ticks mínimo (guion publicado)

```text
1. TCP+TLS a <teléfono>:47654 (acepta el certificado auto-firmado).
2. hello → pair_begin(PIN de la pantalla) → pair_ok → auth_challenge →
   auth_responde (reto firmado con tu clave) → sesión abierta.
3. tick cada 1000 ms con n consecutivo desde 0 y t_modelo_ms creciente.
4. Escucha session_progress (1/s) y emision_fin; reproduce las órdenes
   `reproduccion` que mande el consumidor.
```

Ejemplo funcional en el repo del Diseñador: `core/examples/canal_cable.rs`
(`emitir` emite una secuencia; `emitir_fichero` emite un GPX exportado).

## 6. Umbrales del comparador y política de revisión

Los umbrales del informe FR-45 (separación 30 m sostenida 3 ticks; cuenta
muerta > 15 s; ETA +25 %) son los del PRD y su condición de revisión es el
catálogo de incidentes **M3 / OQ-5** (dueño: Edu). No se cambian sin
registrarlo allí.

## 7. Compatibilidad entre versiones

- Diseñador nuevo + Navius viejo: los tipos 23–26 llegan como `error
  protocolo` si el Navius viejo no los conoce; el resto funciona. El
  Diseñador lo declara en su `hello` (`canal_version`) y degrada con aviso.
- Navius nuevo + diseñador viejo: el Navius nuevo sólo emite 23–26 si se lo
  piden (`snapshot_req`, drenaje de telemetría); un diseñador que no los
  espera nunca los recibe salvo el drenaje activo, que el diseñador viejo
  ignora como tipos desconocidos **sin cortar** (el receptor los trata como
  contenido de `tel`, no de protocolo).
- Política: aditivo. Tipos 1..22 congelados; cualquier cambio de
  significado es una versión de canal nueva, no un cambio en secreto.

## 8. Capacidades no observables

Señales que sólo existirían alterando el comportamiento se declaran
`capacidad_no_observable` en vez de inventarlas (FR-43): el estado interno
del rasterizador del mapa y el timing exacto del compositor no se publican;
lo que la UI hace (avisos, indicación) sí produce registro (grupo evento).
