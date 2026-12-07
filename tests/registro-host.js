// Prueba de host del registro de sesiones locales (story 3.5).
//
// Corre `qml/RegistroSesion.js` —el MISMO fichero que carga la app—
// quitándole la línea `.pragma library`, que es una directiva de QML que node
// no entiende (mismo patrón que `tests/prev-fichero.js`). Sin teléfono, sin
// QML: sólo la forma de las líneas del registro.
"use strict";
const fs = require("fs");
const path = require("path");
const vm = require("vm");

const RUTA_JS = path.join(__dirname, "..", "qml", "RegistroSesion.js");
const FUENTE = fs.readFileSync(RUTA_JS, "utf8").replace(/^\.pragma[^\n]*$/m, "");
const ctx = { Date, Math, JSON, Object, console };
vm.createContext(ctx);
vm.runInContext(FUENTE + "\nthis.registro = { construir, nuevo_id };", ctx);
const R = ctx.registro;

let pass = 0, fail = 0;
const ok = (m) => { console.log("  ✔ " + m); pass++; };
const no = (m) => { console.log("  ✘ " + m); fail++; };
const eq = (got, want, m) => (got === want ? ok(m) : no(`${m}: salió ${JSON.stringify(got)}, se esperaba ${JSON.stringify(want)}`));

console.log("── Registro de sesiones locales (3.5)");

// 1. Una línea arranca con evento, ms y session_id, en ese orden.
const l1 = R.construir("arranque", {
    session_id: "local-abc123", fichero: "muestra.gpx", version: "1.0",
    n_ticks: 249, modo: "local", origen: "debug",
});
const j1 = JSON.parse(l1);
eq(j1.evento, "arranque", "el evento viaja en la línea");
eq(j1.session_id, "local-abc123", "el session_id casa arranque con cierre");
eq(typeof j1.ms, "number", "el instante va en ms");
eq(j1.n_ticks, 249, "el recuento previsto viaja");
eq(j1.modo, "local", "el modo se declara");
ok(Object.keys(j1)[0] === "evento" && Object.keys(j1)[1] === "ms"
   && Object.keys(j1)[2] === "session_id" ? "la línea empieza por evento, ms, session_id"
                                          : "orden de claves: " + Object.keys(j1).join(","));

// 2. Sin session_id no hay línea: mejor una menos que una sin dueño.
eq(R.construir("arranque", { fichero: "x.gpx" }), "", "sin session_id no se escribe nada");
eq(R.construir("fin", null), "", "sin datos no se escribe nada");
eq(R.construir("fin", {}), "", "datos vacíos no se escribe nada");

// 3. El cierre lleva lo entregado y el motivo, y el arranque no se pisa.
const l2 = R.construir("fin", { session_id: "local-abc123", entregados: 249, motivo: "terminada" });
const j2 = JSON.parse(l2);
eq(j2.evento, "fin", "el cierre se declara fin");
eq(j2.entregados, 249, "lo entregado de verdad viaja");
eq(j2.motivo, "terminada", "el motivo viaja");
eq(j2.session_id, j1.session_id, "el cierre casa con el arranque por session_id");

// 4. Dos sesiones entrelazadas no se mezclan.
const a = JSON.parse(R.construir("arranque", { session_id: "s1", fichero: "a.gpx" }));
const b = JSON.parse(R.construir("arranque", { session_id: "s2", fichero: "b.gpx" }));
eq(a.fichero, "a.gpx", "la sesión s1 lleva su fichero");
eq(b.fichero, "b.gpx", "la sesión s2 lleva su fichero");
ok(a.session_id !== b.session_id, "los ids son distintos");

// 5. Los ids nuevos tienen forma de sesión local.
const id = R.nuevo_id();
ok(/^local-[0-9a-z]+-[0-9a-z]{6}$/.test(id) ? `el id nuevo tiene forma (${id})`
                                            : `forma del id: ${id}`);
ok(R.nuevo_id() !== R.nuevo_id(), "dos ids seguidos son distintos");

// 6. Todo lo que se escribe es JSON de una sola línea (el fichero es JSONL).
for (const l of [l1, l2, R.construir("arranque", { session_id: "s3", x: { y: 1 } })]) {
    ok(!l.includes("\n") && JSON.parse(l) !== null ? "una línea, JSON válido"
                                                    : "línea con salto o JSON roto");
}

console.log(`\n  ${pass} ✔ · ${fail} ✘`);
process.exit(fail === 0 ? 0 : 1);
