#!/usr/bin/env bash
# Humo del canal TLS en el host, sin teléfono (2 min vs 3 min de empaquetado).
#
#   ./tests/humo-host.sh
#
# Demuestra lo que el teléfono va a hacer, en dos pasos que son los dos sitios
# donde se rompió de verdad:
#   1. cert_ec_humo  — la misma OpenSSL C API del shim: genera la clave EC y
#      firma el certificado auto-firmado (D14.1).
#   2. escucha_humo  — Qt 5.15 lee ese par certificado/clave y monta la config.
#      Aquí fue donde `QSslKey` devolvió una clave nula con ed25519.
# Las pruebas de la máquina del protocolo viven en rd-core (`canal::rol`).
set -euo pipefail
cd "$(dirname "$0")/.."
CRTEXE=/tmp/navius-humo-cert
QTEXT=/tmp/navius-humo-qt
CRT=/tmp/navius-tls-humo.crt
KEY=/tmp/navius-tls-humo.key

echo "── 1. certificado EC del shim"
g++ -fPIC tests/cert_ec_humo.cpp $(pkg-config --cflags --libs Qt5Core openssl) -o $CRTEXE
$CRTEXE $CRT $KEY
echo "   (el golpe del teléfono se reproduce con: $CRTEXE --bio — ver tests/cert_ec_humo.cpp)"

echo
echo "── 2. Qt 5.15 carga ese certificado y prepara la escucha"
g++ -fPIC tests/escucha_humo.cpp $(pkg-config --cflags --libs Qt5Network Qt5Core) -o $QTEXT
$QTEXT $CRT $KEY 47888

echo
echo "── 3. máquina del protocolo (rd-core, desde el repositorio del diseñador)"
RD=${RD:-../route_designer}
if [ -d "$RD" ]; then
    ( cd "$RD" && cargo test -p rd-core --lib enlace::canal 2>&1 | tail -3 )
else
    echo "   (sin $RD: nada de qué quejarse)"
fi
