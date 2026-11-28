.pragma library

/*
 * Geometría de la previsualización de un Fichero (story 3.3).
 *
 * Aquí NO hay QML ni cadenas de interfaz: sólo el cálculo, para poder probarlo
 * en el ordenador (`tests/prev-fichero.sh`, con node) sin teléfono y sin mapa.
 * La regla que se prueba es la que se rompe callando: que los tramos con fix se
 * corten donde se perdió la cobertura, que el desplazamiento del hueco se pinte
 * aparte y que la decimación no se coma los extremos de un hueco (si se los
 * come, el hueco se dibuja torcido o desaparece).
 *
 * Entrada: la tanda que devuelve `GpsReproductor.ticks_json(0, entregables)`,
 * es decir `[{t_ms, lat, lon, kmh, acc, has_fix}, …]`. Ojo: en esa secuencia
 * `has_fix === false` NO significa siempre «sintético»: un trkpt del fichero
 * con `navius:fix ok="0"` sale igual (kmh 0, acc -1). Por eso el hueco se
 * deriva de la POSICIÓN en la secuencia —un grupo de ticks sin fix entre dos
 * con fix— y no de una marca que el JSON no lleva.
 */

// ── Trazado ──────────────────────────────────────────────────────────────────

/* Parte la secuencia entregada en lo que hay que pintar:
 *
 *   tramos  [[ [lon,lat], … ], …]  trazo con fix; uno por racha ininterrumpida
 *   huecos  [[ [lon,lat], … ], …]  trazo sin fix: empieza en la última posición
 *                                  conocida y acaba en la primera que recupera
 *                                  el fix (el desplazamiento del hueco)
 *   marcas  [{lat, lon}, …]        dónde se queda la posición durante el hueco
 *                                  (una por hueco: es el punto que el
 *                                  Reproductor entrega mientras rellena)
 *
 * `tope` es el máximo de puntos por trazo (D5). Se decima con paso fijo y los
 * extremos de cada trazo SIEMPRE se conservan.
 */
function trazar(ticks, tope) {
    var limite = (tope && tope > 0) ? tope : 2000
    var tramos = []
    var huecos = []
    var marcas = []
    var nFix = 0
    var nSin = 0
    var racha = null          // tramo con fix en construcción
    var hueco = null          // trazo sin fix en construcción
    var ultimoFix = null      // última posición con fix (inicio del desplazamiento)
    var ultimoSin = null      // última posición sin fix (la que se retiene)
    var i

    for (i = 0; i < ticks.length; i++) {
        var t = ticks[i]
        if (t.has_fix) {
            nFix++
            if (hueco !== null) {
                // El hueco se cierra con el primer tick que recupera el fix: esa
                // coordenada es el otro extremo del desplazamiento y se pinta con
                // el trazo discontinuo, no con el continuo.
                hueco.push([t.lon, t.lat])
                marcas.push({ lat: ultimoSin.lat, lon: ultimoSin.lon })
                hueco = null
                ultimoSin = null
            }
            if (racha === null) {
                racha = []
                tramos.push(racha)
            }
            racha.push([t.lon, t.lat])
            ultimoFix = { lat: t.lat, lon: t.lon }
        } else {
            nSin++
            racha = null                       // el trazo con fix se corta aquí
            if (hueco === null) {
                hueco = []
                if (ultimoFix !== null) hueco.push([ultimoFix.lon, ultimoFix.lat])
                huecos.push(hueco)
            }
            hueco.push([t.lon, t.lat])
            ultimoSin = { lat: t.lat, lon: t.lon }
        }
    }
    // Un hueco que llega hasta el final de la traza no tiene tick que lo cierre:
    // la marca se pone igual (la posición que se está entregando ahora mismo).
    if (hueco !== null && ultimoSin !== null)
        marcas.push({ lat: ultimoSin.lat, lon: ultimoSin.lon })

    tramos = decimar(tramos, limite)
    huecos = decimar(huecos, limite)

    return {
        tramos: tramos,
        huecos: huecos,
        marcas: marcas,
        cuenta: {
            ticks: ticks.length,
            fix: nFix,
            sinfix: nSin,
            tramos: _dibujables(tramos),
            puntos: _puntos(tramos),
            huecos: _dibujables(huecos),
            puntosHueco: _puntos(huecos),
            marcas: marcas.length
        }
    }
}

/* Decima cada trazo con un paso fijo calculado sobre el total, conservando el
 * primer y el último punto de CADA trazo: son los extremos de un hueco o el
 * arranque y el final de la traza, y quitarlos cambia lo que se ve. */
function decimar(lineas, tope) {
    var total = _puntos(lineas)
    if (tope <= 0 || total <= tope) return lineas
    var paso = Math.ceil(total / tope)
    var salida = []
    var indice = 0
    for (var i = 0; i < lineas.length; i++) {
        var linea = lineas[i]
        var guardada = []
        for (var j = 0; j < linea.length; j++, indice++) {
            if (j === 0 || j === linea.length - 1 || (indice % paso) === 0)
                guardada.push(linea[j])
        }
        salida.push(guardada)
    }
    return salida
}

function _puntos(lineas) {
    var n = 0
    for (var i = 0; i < lineas.length; i++) n += lineas[i].length
    return n
}

// Una línea de un solo punto no se puede pintar, y una de puntos repetidos (la
// posición retenida durante un hueco de un vehículo parado) es un punto, no un
// trazo: ninguna de las dos cuenta como «tramo dibujado» ni se manda al mapa.
function dibujable(linea) {
    if (!linea || linea.length < 2) return false
    for (var i = 1; i < linea.length; i++)
        if (linea[i][0] !== linea[0][0] || linea[i][1] !== linea[0][1]) return true
    return false
}

function _dibujables(lineas) {
    var n = 0
    for (var i = 0; i < lineas.length; i++)
        if (dibujable(lineas[i])) n++
    return n
}

/* Caja que contiene todo lo dibujado (tramos y huecos), para encuadrar. */
function caja(trazado) {
    var minLat = 90, maxLat = -90, minLon = 180, maxLon = -180, n = 0
    function ver(c) {
        if (c[1] < minLat) minLat = c[1]
        if (c[1] > maxLat) maxLat = c[1]
        if (c[0] < minLon) minLon = c[0]
        if (c[0] > maxLon) maxLon = c[0]
        n++
    }
    var i, j
    for (i = 0; i < trazado.tramos.length; i++)
        for (j = 0; j < trazado.tramos[i].length; j++) ver(trazado.tramos[i][j])
    for (i = 0; i < trazado.huecos.length; i++)
        for (j = 0; j < trazado.huecos[i].length; j++) ver(trazado.huecos[i][j])
    for (i = 0; i < trazado.marcas.length; i++)
        ver([trazado.marcas[i].lon, trazado.marcas[i].lat])
    if (n === 0) return null
    return { minLat: minLat, maxLat: maxLat, minLon: minLon, maxLon: maxLon, puntos: n }
}

// ── Encuadre ─────────────────────────────────────────────────────────────────

var M_POR_GRADO = 111319.49

/* Cámara que deja la caja entera dentro del área visible.
 *
 *   ancho, alto      tamaño del mapa en píxeles lógicos
 *   altoCarton       píxeles que el cartón tapa por abajo (área visible = el
 *                    resto: la trayectoria se centra ahí, no en el mapa entero)
 *   mpp, zoom        los del mapa AHORA (el zoom sale de ellos: mpp ∝ 2^-zoom)
 *
 * Devuelve {lat, lon, zoom} listos para `center` y `setZoomLevel`. La caja se
 * centra en horizontal y en el área que no tapa el cartón.
 */
function encuadre(cajaTrazado, ancho, alto, altoCarton, mpp, zoom) {
    var cLat = (cajaTrazado.minLat + cajaTrazado.maxLat) / 2
    var cLon = (cajaTrazado.minLon + cajaTrazado.maxLon) / 2
    var cosLat = Math.cos(cLat * Math.PI / 180)
    var visible = Math.max(1, alto - Math.max(0, altoCarton || 0))
    var margen = Math.max(8, Math.min(visible, ancho) * 0.06)
    var vH = Math.max(1, visible - margen * 2)
    var vW = Math.max(1, ancho - margen * 2)
    var spanV = (cajaTrazado.maxLat - cajaTrazado.minLat) * M_POR_GRADO
    var spanH = (cajaTrazado.maxLon - cajaTrazado.minLon) * M_POR_GRADO * cosLat

    var zNuevo
    if (spanV <= 0 && spanH <= 0) {
        // Un solo punto (o todos en el mismo): no hay nada que encuadrar; se
        // acerca sin inventarse un zoom de callejón y se centra en él.
        zNuevo = Math.max(zoom, 15)
    } else {
        var mppNecesario = Math.max(spanV / vH, spanH / vW)
        // mpp ∝ 2^-zoom ⇒ zoom = zoom0 + log2(mpp0 / mppNecesario).
        zNuevo = zoom + Math.log(mpp / Math.max(mppNecesario, 1e-9)) / Math.LN2
    }
    zNuevo = Math.max(3, Math.min(17, zNuevo))

    // mpp que de verdad queda tras el recorte del zoom
    var mppFinal = mpp * Math.pow(2, zoom - zNuevo)
    // Y el centro, corrido hacia el sur lo justo para que la caja caiga en el
    // centro del área visible: y = alto/2 - dN/mpp, y se quiere y = visible/2.
    var dN = (alto / 2 - visible / 2) * mppFinal
    return {
        lat: cLat - dN / M_POR_GRADO,
        lon: cLon,
        zoom: zNuevo,
        mpp: mppFinal
    }
}

// ── GeoJSON ──────────────────────────────────────────────────────────────────

/* GeoJSON (como cadena) de una lista de trazos. Cadena y no objeto: el plugin
 * del mapa (`mapbox-gl-qml`) acepta `data` como texto JSON y así no se depende
 * de cómo convierta QML un objeto anidado. */
function geoLineas(lineas) {
    var features = []
    for (var i = 0; i < lineas.length; i++) {
        if (!dibujable(lineas[i])) continue
        features.push({
            type: "Feature",
            properties: {},
            geometry: { type: "LineString", coordinates: lineas[i] }
        })
    }
    return JSON.stringify({ type: "FeatureCollection", features: features })
}

function geoPuntos(puntos) {
    var features = []
    for (var i = 0; i < puntos.length; i++) {
        features.push({
            type: "Feature",
            properties: {},
            geometry: { type: "Point", coordinates: [puntos[i].lon, puntos[i].lat] }
        })
    }
    return JSON.stringify({ type: "FeatureCollection", features: features })
}
