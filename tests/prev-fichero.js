#!/usr/bin/env node
/*
 * Prueba de host de la geometría de la previsualización (story 3.3).
 *
 *   node tests/prev-fichero.js        (o ./tests/prev-fichero.sh, que lo llama)
 *
 * No hay teléfono ni mapa: se carga `qml/PrevFichero.js` —el MISMO fichero que
 * usa la app— quitándole la línea `.pragma library`, que es una directiva de QML
 * y no de JavaScript, y se le dan tandas hechas a mano. Lo que se prueba es lo
 * que no se puede ver en una captura sin adivinar: dónde se corta el trazo, qué
 * es un hueco y qué se lleva por delante la decimación.
 */
"use strict";

const fs = require("fs");
const path = require("path");

const RUTA_JS = path.join(__dirname, "..", "qml", "PrevFichero.js");
const FUENTE = fs.readFileSync(RUTA_JS, "utf8").replace(/^\.pragma[^\n]*\n/, "");
const Prev = new Function(
    FUENTE + "\nreturn {trazar: trazar, decimar: decimar, caja: caja," +
             " encuadre: encuadre, geoLineas: geoLineas, geoPuntos: geoPuntos};")();

let pass = 0, fail = 0;
function ok(cond, texto) {
    if (cond) { console.log("  ✔ " + texto); pass++; }
    else { console.log("  ✘ " + texto); fail++; }
}
function paso(t) { console.log("\n── " + t); }

// Un tick entregado, con la forma exacta de `ticks_json`.
function tick(lat, lon, fix, t) {
    return { t_ms: (t || 0), lat: lat, lon: lon, kmh: fix ? 40 : 0,
             acc: fix ? 5 : -1, has_fix: !!fix };
}

// ── 1. Una traza limpia: un solo tramo, ningún hueco ─────────────────────────
paso("1. Traza con fix de principio a fin");
{
    const t = [tick(40.0, -3.0, true, 0), tick(40.001, -3.0, true, 1000),
               tick(40.002, -3.0, true, 2000)];
    const r = Prev.trazar(t, 2000);
    ok(r.tramos.length === 1, "un solo tramo");
    ok(r.cuenta.tramos === 1 && r.cuenta.puntos === 3, "3 puntos dibujados");
    ok(r.huecos.length === 0 && r.cuenta.huecos === 0, "ningún hueco");
    ok(r.marcas.length === 0, "ninguna posición retenida");
    ok(r.cuenta.fix === 3 && r.cuenta.sinfix === 0, "cuenta 3 con fix y 0 sin fix");
    ok(r.tramos[0][0][0] === -3.0 && r.tramos[0][0][1] === 40.0,
       "el primer punto va en orden GeoJSON [lon, lat]");
}

// ── 2. Un hueco: el trazo se corta, el desplazamiento va aparte ──────────────
paso("2. Hueco entre dos rachas con fix");
{
    // A(40.000) con fix, tres sintéticos retenidos en A, y B(40.010) con fix.
    const t = [tick(40.000, -3.0, true, 0),
               tick(40.000, -3.0, false, 1000),
               tick(40.000, -3.0, false, 2000),
               tick(40.000, -3.0, false, 3000),
               tick(40.010, -3.0, true, 4000),
               tick(40.011, -3.0, true, 5000)];
    const r = Prev.trazar(t, 2000);
    ok(r.tramos.length === 2, "dos tramos con fix (el hueco los parte)");
    ok(r.tramos[0].length === 1, "el primer tramo se queda en el último fix antes del hueco");
    ok(r.tramos[1].length === 2, "el segundo tramo empieza al recuperar el fix");
    ok(r.cuenta.huecos === 1, "un hueco dibujado");
    ok(r.huecos[0].length === 5,
       "el trazo del hueco va del último fix, por los retenidos, al primero que recupera");
    const desde = r.huecos[0][0], hasta = r.huecos[0][4];
    ok(desde[1] === 40.000 && hasta[1] === 40.010, "empieza en A y acaba en B");
    ok(r.marcas.length === 1 && r.marcas[0].lat === 40.000,
       "la posición retenida es la de A (donde se quedó el Reproductor)");
    ok(r.cuenta.sinfix === 3 && r.cuenta.fix === 3, "cuenta 3 sin fix y 3 con fix");
}

// ── 3. Hueco al principio (arranque sin fix) y al final ──────────────────────
paso("3. Sin fix al arrancar y al acabar");
{
    const t = [tick(40.000, -3.0, false, 0),
               tick(40.001, -3.0, false, 1000),
               tick(40.002, -3.0, true, 2000)];
    const r = Prev.trazar(t, 2000);
    ok(r.cuenta.huecos === 1, "el arranque sin fix cuenta como trazo aparte");
    ok(r.huecos[0].length === 3, "sin fix previo, el trazo empieza en el propio tick");
    ok(r.marcas.length === 1, "y deja la marca de dónde estaba");

    // Un arranque sin fix y PARADO en el mismo punto donde luego llega el fix
    // (el caso del Fichero canónico: 42 ticks en el sitio): no hay trazo que
    // pintar, sólo la marca.
    const t2 = [tick(40.002, -3.0, false, 0), tick(40.002, -3.0, false, 1000),
                tick(40.002, -3.0, true, 2000)];
    const r2 = Prev.trazar(t2, 2000);
    ok(r2.cuenta.huecos === 0, "un hueco parado no es una línea: no se cuenta");
    ok(r2.marcas.length === 1, "pero su posición sí se marca");
    ok(JSON.parse(Prev.geoLineas(r2.huecos)).features.length === 0,
       "y no se manda una línea de puntos repetidos al mapa");

    const t3 = [tick(40.000, -3.0, true, 0), tick(40.000, -3.0, false, 1000)];
    const r3 = Prev.trazar(t3, 2000);
    ok(r3.cuenta.huecos === 0, "un hueco de un solo punto tampoco es una línea");
    ok(r3.marcas.length === 1, "pero su posición sí se marca");
}

// ── 4. Decimación: recorta sin tocar los extremos de los huecos ──────────────
paso("4. Decimación con paso fijo (D5)");
{
    const t = [];
    for (let i = 0; i < 5000; i++) t.push(tick(40 + i * 1e-5, -3.0, true, i * 1000));
    const r = Prev.trazar(t, 2000);
    ok(r.cuenta.puntos <= 2001, "5000 puntos se quedan en ~2000 (" + r.cuenta.puntos + ")");
    ok(r.tramos[0].length === r.cuenta.puntos, "un solo tramo, sin inventar cortes");
    ok(r.tramos[0][0][1] === 40 && r.tramos[0][r.tramos[0].length - 1][1] === 40 + 4999 * 1e-5,
       "el primero y el último punto se conservan");

    // Con un hueco en medio: los dos extremos del hueco no se pueden decimar.
    const th = t.slice(0, 3000)
        .concat([tick(40 + 3000 * 1e-5, -3.0, false, 3000000)])
        .concat(t.slice(3000));
    const rh = Prev.trazar(th, 500);
    const primero = rh.tramos[0][0][1];
    const ultimoDelPrimero = rh.tramos[0][rh.tramos[0].length - 1][1];
    const primeroDelSegundo = rh.tramos[1][0][1];
    ok(Math.abs(primero - 40) < 1e-9, "el arranque de la traza no se decima");
    ok(Math.abs(ultimoDelPrimero - (40 + 2999 * 1e-5)) < 1e-9,
       "el último fix antes del hueco no se decima");
    ok(Math.abs(primeroDelSegundo - (40 + 3000 * 1e-5)) < 1e-9,
       "el primer fix después del hueco tampoco");
    ok(rh.cuenta.huecos === 1, "el hueco sigue dibujándose con la traza decimada");
    ok(rh.huecos[0].length === 3, "su trazo conserva sus dos extremos y el retenido");
}

// ── 5. Caja y encuadre ───────────────────────────────────────────────────────
paso("5. Caja y encuadre (D2)");
{
    const t = [tick(40.000, -3.010, true, 0), tick(40.010, -3.000, true, 1000)];
    const caja = Prev.caja(Prev.trazar(t, 2000));
    ok(caja && caja.minLat === 40.0 && caja.maxLat === 40.01, "la caja cubre las latitudes");
    ok(caja.minLon === -3.01 && caja.maxLon === -3.0, "y las longitudes");

    const e = Prev.encuadre(caja, 360, 720, 200, 5.0, 15.0);
    ok(e.zoom >= 3 && e.zoom <= 17, "el zoom queda dentro de los topes (" + e.zoom.toFixed(2) + ")");
    ok(e.lat < (caja.minLat + caja.maxLat) / 2,
       "el centro se corre al sur: la traza sube por encima del cartón");
    ok(Math.abs(e.lon - (caja.minLon + caja.maxLon) / 2) < 1e-9, "en horizontal queda centrada");

    // El alto útil tiene que notarse: con más cartón, menos zoom.
    const sinCarton = Prev.encuadre(caja, 360, 720, 0, 5.0, 15.0);
    ok(e.zoom <= sinCarton.zoom, "un cartón más alto no puede pedir MÁS zoom");
    ok(sinCarton.zoom > 15, "sin cartón y con la caja cerca, el zoom sube");

    const punto = Prev.encuadre({ minLat: 40, maxLat: 40, minLon: -3, maxLon: -3 },
                                360, 720, 200, 5.0, 12.0);
    ok(punto.zoom >= 15, "un solo punto no se queda a zoom de país (" + punto.zoom.toFixed(2) + ")");
}

// ── 6. GeoJSON: lo que come el plugin del mapa ──────────────────────────────
paso("6. GeoJSON");
{
    const t = [tick(40.000, -3.0, true, 0), tick(40.002, -3.0, true, 1000),
               tick(40.002, -3.0, false, 2000), tick(40.004, -3.0, false, 3000),
               tick(40.006, -3.0, true, 4000), tick(40.008, -3.0, true, 5000)];
    const r = Prev.trazar(t, 2000);
    const geo = JSON.parse(Prev.geoLineas(r.tramos));
    ok(geo.type === "FeatureCollection" && geo.features.length === 2,
       "dos tramos → dos LineString en UNA colección (una capa, sin cortes falsos)");
    ok(geo.features[0].geometry.type === "LineString", "son LineString");
    ok(geo.features[0].geometry.coordinates[0].length === 2, "coordenadas [lon, lat]");

    const geoH = JSON.parse(Prev.geoLineas(r.huecos));
    ok(geoH.features.length === 1 && geoH.features[0].geometry.coordinates.length === 4,
       "el hueco es su propia línea (trazo discontinuo)");

    const geoP = JSON.parse(Prev.geoPuntos(r.marcas));
    ok(geoP.features.length === 1 && geoP.features[0].geometry.type === "Point",
       "la marca va como Point");
    ok(JSON.parse(Prev.geoLineas([])).features.length === 0, "sin líneas, colección vacía");
    ok(JSON.parse(Prev.geoPuntos([])).features.length === 0, "sin puntos, colección vacía");

    // Y lo que no se puede pintar no se manda: una línea de un punto no es línea.
    const sola = Prev.trazar([tick(40, -3, true, 0)], 2000);
    ok(JSON.parse(Prev.geoLineas(sola.tramos)).features.length === 0,
       "un único fix no genera una línea imposible");
    ok(sola.cuenta.tramos === 0, "y no se cuenta como tramo dibujado");
}

// ── Resumen ─────────────────────────────────────────────────────────────────
console.log("\n──────────────────────────────────────────────");
console.log("  " + pass + " ✔ · " + fail + " ✘");
process.exit(fail === 0 ? 0 : 1);
