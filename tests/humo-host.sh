#!/usr/bin/env bash
# Humo del canal TLS en el host, sin teléfono (2 min vs 3 min de empaquetado).
#
#   ./tests/humo-host.sh
#
# Demuestra lo que el teléfono va a hacer, en dos pasos que son los dos sitios
# donde se rompió de verdad:
#   0. prev-fichero — la geometría de la previsualización de un Fichero (3.3) con
#      node sobre `qml/PrevFichero.js`, el MISMO fichero que importa Main.qml:
#      cortes del trazo por `has_fix`, huecos con su posición retenida y la
#      decimación de D5 sin comerse los extremos de un hueco. Sin Qt y sin
#      teléfono; el resto de la 3.3 (que se pinte) es pase de pantalla.
#   1. cert_ec_humo  — la misma OpenSSL C API del shim: genera la clave EC y
#      firma el certificado auto-firmado (D14.1).
#   2. escucha_humo  — Qt 5.15 lee ese par certificado/clave y monta la config.
#      Aquí fue donde `QSslKey` devolvió una clave nula con ed25519.
#   3. tls_servidor_humo — se le conecta un cliente de verdad. Escuchar no es
#      apretar el manos: así se coló el `QSocketNotifier` inválido del 20/11
#      (aceptar con `nextPendingConnection()` cerraba el descriptor). Se
#      comprueban las dos formas, y que la mala NO aprieta, para que nadie la
#      dé por buena mirando sólo el `listen() == ok`.
# Las pruebas de la máquina del protocolo y de la cola de emisión (2.4: prioridad
# por canal, topes con descarte declarado, sondas de reloj) viven en rd-core
# (`canal::rol`, `canal::emision`). Aquí sólo se prueba lo que necesita Qt.
set -euo pipefail
cd "$(dirname "$0")/.."
CRTEXE=/tmp/navius-humo-cert
QTEXT=/tmp/navius-humo-qt
CRT=/tmp/navius-tls-humo.crt
KEY=/tmp/navius-tls-humo.key

echo "── 0. geometría de la previsualización de un Fichero (3.3, sin Qt ni teléfono)"
# `qml/PrevFichero.js` es el MISMO fichero que carga la app (Main.qml lo
# importa): aquí se ejecuta con node sobre tandas hechas a mano. Prueba lo que
# una captura no puede decir sin adivinar: que el trazo se corta donde se pierde
# el fix, que el hueco se dibuja aparte con su posición retenida y que la
# decimación de D5 no se come los extremos de un hueco. Si no hay node, se dice
# y se falla: un hueco silencioso en el humo es peor que un rojo.
./tests/prev-fichero.sh | tail -3

echo
echo "── 1. certificado EC del shim"
echo "── 1. certificado EC del shim"g++ -fPIC tests/cert_ec_humo.cpp $(pkg-config --cflags --libs Qt5Core openssl) -o $CRTEXE
$CRTEXE $CRT $KEY
echo "   (el golpe del teléfono se reproduce con: $CRTEXE --bio — ver tests/cert_ec_humo.cpp)"

echo
echo "── 2. Qt 5.15 carga ese certificado y prepara la escucha"
g++ -fPIC tests/escucha_humo.cpp $(pkg-config --cflags --libs Qt5Network Qt5Core) -o $QTEXT
$QTEXT $CRT $KEY 47888

echo
echo "── 3. apretón de manos TLS de verdad (y que la forma mala NO lo aprieta)"
TLSSERV=/tmp/navius-humo-tls
g++ -fPIC tests/tls_servidor_humo.cpp $(pkg-config --cflags --libs Qt5Network) -o $TLSSERV

$TLSSERV --bueno $CRT $KEY 47890 > /tmp/navius-humo-tls-bueno.log 2>&1 &
pid_bueno=$!
sleep 0.8
if timeout 10 openssl s_client -connect 127.0.0.1:47890 -brief < /dev/null > /dev/null 2>&1; then
    echo "   ✔ incomingConnection: manos apretado"
else
    echo "   ✘ incomingConnection: el cliente no pasó del saludo"; cat /tmp/navius-humo-tls-bueno.log
    exit 1
fi
wait $pid_bueno || true
grep -q "HANDSHAKE OK" /tmp/navius-humo-tls-bueno.log || { echo "   ✘ Qt no informó del canal cifrado"; exit 1; }
sed -n 's/^/   /p' /tmp/navius-humo-tls-bueno.log | grep -E "HANDSHAKE|soportado"

# Y la forma que estaba: el cliente se cae antes de hablar. Si esto alguna vez
# pasa, el bug del descriptor volvió.
$TLSSERV --malo $CRT $KEY 47891 > /tmp/navius-humo-tls-malo.log 2>&1 &
pid_malo=$!
sleep 0.8
if timeout 10 openssl s_client -connect 127.0.0.1:47891 -brief < /dev/null > /dev/null 2>&1; then
    echo "   ✘ nextPendingConnection() habría funcionado: ya no hace falta esa forma"
else
    echo "   ✔ nextPendingConnection(): sin manos (como se espera)"
fi
kill $pid_malo 2>/dev/null || true
wait $pid_malo 2>/dev/null || true

echo
echo "── 4. máquina del protocolo (rd-core, desde el repositorio del diseñador)"
RD=${RD:-../route_designer}
if [ -d "$RD" ]; then
    ( cd "$RD" && cargo test -p rd-core --lib enlace::canal 2>&1 | tail -3 )
else
    # Alto y claro: sin el repositorio del diseñador aquí al lado NO se ha
    # ejecutado ni una prueba de la máquina del canal (reserva de §5, cola,
    # reloj). Un verde en este guion no las cubre.
    echo "   ⚠ SIN $RD: las pruebas de la máquina del canal NO se han ejecutado."
    echo "     Este humo queda incompleto; pon el diseñador junto al teléfono o"
    echo "     pasa RD=/ruta/al/route_designer."
fi
