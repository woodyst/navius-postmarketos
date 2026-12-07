/*
 * Registro de sesiones locales (story 3.5). La línea que se escribe en
 * `ficheros_sim/registro.jsonl`, separada del QML para poder probarla con
 * node (mismo patrón que `PrevFichero.js`): el fichero es append-only, una
 * línea JSON por evento, y el `session_id` casa el arranque con el cierre.
 *
 * Eventos: `arranque` (la sesión nace, con lo que se va a reproducir) y
 * `fin` (la sesión terminó, con lo que se entregó de verdad). Se escribe el
 * arranque EN CUANDO nace —no al terminar—, que es cuando más se pierde la
 * sesión (matón, batería, cierre forzado).
 */

.pragma library

/**
 * Construye una línea del registro. `datos` debe traer `session_id`; el
 * resto es lo que cada evento aporte (fichero, version, n_ticks, motivo…).
 * Devuelve la línea JSON (con `evento` y `ms` delante) o cadena vacía si
 * falta lo mínimo —mejor una línea menos que una línea sin dueño.
 */
function construir(evento, datos) {
    if (!datos || !datos.session_id) return ""
    var fila = { evento: evento, ms: Date.now(), session_id: datos.session_id }
    var claves = Object.keys(datos)
    for (var i = 0; i < claves.length; i++) {
        var c = claves[i]
        if (c === "session_id") continue
        fila[c] = datos[c]
    }
    return JSON.stringify(fila)
}

/** El id de una sesión local: no pasa por el canal, así que se inventa aquí
 *  con forma parecida a la del canal (`local-<tiempo>-<azar>`) pero inequívoca. */
function nuevo_id() {
    return "local-" + Date.now().toString(36) + "-" + Math.random().toString(36).slice(2, 8)
}
