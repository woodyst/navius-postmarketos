# Esquema de la Telemetría — versión 1

Versión declarada en cada drenaje (`"ver":1`) y en `tel estado`. Los campos
**sensibles** van marcados: la posición (lat/lon) sale de la sesión del
usuario y sólo viaja por el canal local ya emparejado; el drenaje la anuncia
en la cabecera (`"sens":["lat","lon"]`).

## Cabecera del drenaje

```json
{"ver":1,"sesion":"a1b2c3d4","build":"1.0.17","sens":["lat","lon"],"n_reg":3,"reg":[…]}
```

`sesion` son los 4 hex del `session_id` (AD-18). `build` es la versión del
binario que produjo los registros.

## Registro por tick (`anotar_pos`)

| Campo | Tipo | Siempre | Significado |
|---|---|---|---|
| `t` | i64 | ✔ | monótono en ms desde el arranque del proceso |
| `n` | i32 | ✔ | tick que lo generó (`entregados` del feed); −1 si no hay tick |
| `lat`,`lon` | f64 | ✔ | **sensibles** — posición EMITIDA por el puerto GPS |
| `kmh` | f32 | ✔ | velocidad del puerto |
| `acc` | f32 | ✔ | precisión declarada (m) |
| `fix` | bool | ✔ | si hay fix |
| `fuente` | u8 | ✔ | 0 feed · 1 canal · 2 hardware |
| `sesion` | hex8 | ✔ | sesión a la que pertenece |
| `flags` | u32 | ✔ | bit 0 GPS · 1 navegación · 2 aviso · 3 mapa · 4 evento |

### Grupo navegación (sólo si `flags & 2`)

| Campo | Significado |
|---|---|
| `paso` | paso activo de la guía (−1 si no hay) |
| `dist_paso` | distancia al paso siguiente (m) |
| `restante` | distancia restante al destino (m) |
| `eta` | ETA restante (s) |
| `kmh_mostrada` | velocidad que MUESTRA la navegación (puede diferir de la emitida: FR-45 compara ambas) |
| `ruta_id` | id de la ruta activa |
| `rumbo_via` | rumbo real de la vía en el punto ajustado (grados, 0 = norte) |
| `lat_mostrada`,`lon_mostrada` | **sensibles** — posición MOSTRADA (ajustada si está dentro de `snapDistM`) |
| `dist_ruta` | distancia de la posición emitida a la ruta (m) |
| `dr_desde` | cuenta muerta activa desde (ms monótonos); 0 si no |

### Grupo mapa (sólo si `flags & 8`)

`mapa_lat`,`mapa_lon` (**sensibles**, centro del visor), `mapa_zoom`,
`mapa_bearing`, `mapa_pitch`.

## Registro de evento de UI (fuera de tick, `anotar_evento`)

`n = -1`, `flags` con bit 4, y:

| Campo | Significado |
|---|---|
| `evento` | 1 aviso de radar · 2 aviso retirado · 3 cambia la indicación · 4 recálculo · 5 entra cuenta muerta · 6 sale cuenta muerta |
| `magnitud` | lo que cuantifica el cambio (distancia del radar, rumbo nuevo…) |

## Lo que el esquema NO lleva (todavía)

- El árbol de interfaz (geometría/visibilidad/estado): llega con
  `snapshot_req` en la 4.3, sólo bajo demanda, nunca por tick.
- Los incidentes detectados (4.6) y el informe compuesto (4.5) se derivan de
  estos registros; no se graban duplicados.
