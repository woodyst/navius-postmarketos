#!/usr/bin/env bash
# Prueba de host de la previsualización de un Fichero (story 3.3).
#
#   ./tests/prev-fichero.sh
#
# Sin teléfono, sin mapa y sin Qt: la geometría de la previsualización vive en
# `qml/PrevFichero.js` (sin QML dentro) y aquí se ejecuta con node sobre el
# MISMO fichero que carga la app. Lo que se demuestra es lo que una captura no
# puede decir sin adivinar: que el trazo con fix se corta donde se pierde la
# cobertura, que el desplazamiento del hueco se pinta aparte, dónde queda la
# posición retenida y que la decimación de D5 no se come los extremos de un
# hueco. Lo que sólo se ve en el cristal (colores, grosores, que el cartón se
# lea) va en la verificación de aparato del spec, no aquí.
set -uo pipefail
cd "$(dirname "$0")/.."

if ! command -v node >/dev/null; then
    echo "falta node (>= 12): la geometría se prueba en el ordenador, no en el teléfono" >&2
    exit 2
fi

node tests/prev-fichero.js
