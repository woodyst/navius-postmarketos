#!/usr/bin/env bash
# Sincroniza el núcleo compartido con el diseñador (`route_designer/core/src`)
# hacia el árbol de Navius: el canal (`enlace/`) y las constantes del Fichero
# (`contrato/`, historia 3.1). EL ORIGEN MANDA SIEMPRE: nunca editar
# vendor/rd-core a mano (ver vendor/rd-core/LEEME.txt).
#
#   ./sync-canal.sh           copia (lo de siempre)
#   ./sync-canal.sh --check   NO copia: dice si el árbol vendorizado coincide con
#                             el origen y sale con 1 si no. Es lo que se corre en
#                             la verificación: la copia es mecánica y nadie la
#                             mira en un diff de 600 kB, así que la deriva se
#                             detecta comparando, no revisando.
#
# ¿Por qué vendorizado y no un path-dependency? Porque `pmbootstrap build
# --src` copia el árbol con `rsync -a` (los symlinks no viajan) y un
# `path = "../route_designer/core"` sería inalcanzable dentro del chroot.
# El recorte viaja commiteado: si el codec o la tabla del contrato cambian,
# `git diff` lo dice.
set -euo pipefail
AQUI=$(cd "$(dirname "$0")" && pwd)
ORIGEN="${RD_CORE_SRC:-$AQUI/../route_designer/core}"
DESTINO="$AQUI/vendor/rd-core"

MODO=copiar
case "${1:-}" in
    "")          MODO=copiar ;;
    -n|--check)  MODO=comprobar ;;
    -h|--help)   sed -n '2,/^set -euo/p' "$0" | sed '$d'; exit 0 ;;
    *) echo "uso: $0 [--check]" >&2; exit 2 ;;
esac

[ -d "$ORIGEN/src/enlace/canal" ] || { echo "ERROR: no hay núcleo del canal en $ORIGEN" >&2; exit 1; }
[ -d "$ORIGEN/src/contrato" ] || { echo "ERROR: no hay constantes del contrato en $ORIGEN" >&2; exit 1; }

# El módulo del contrato trae su `#[cfg(test)] mod tests`, que compara la tabla
# con el escritor (`crate::exportar`, `crate::escena_canonica`). Nada de eso
# viaja al teléfono: aquí sólo se copia el recorte, así que el bloque de pruebas
# se recorta en la copia. Sin esto `cargo test` dentro de vendor/rd-core no
# compila (y el recorte se quedaba con un módulo de pruebas que no podía correr).
recortar_pruebas() {
    # Desde la marca `#[cfg(test)]` a principio de línea hasta el final.
    awk '/^#\[cfg\(test\)\]$/ { salir = 1 } !salir' "$1"
}

# Construye el recorte en un directorio vacío. Todo lo que se escribe pasa por
# aquí: la copia y la comprobación ven exactamente el mismo resultado.
construir() {
    local destino=$1
    rm -rf "$destino"
    mkdir -p "$destino/src"
    cp -r "$ORIGEN/src/enlace" "$destino/src/enlace"
    cp -r "$ORIGEN/src/contrato" "$destino/src/contrato"
    recortar_pruebas "$ORIGEN/src/contrato/mod.rs" > "$destino/src/contrato/mod.rs"
    # 4.6: la detección de incidentes es pura (sin Qt ni red) y el teléfono
    # la corre sobre lo drenado del anillo: viaja en el recorte.
    recortar_pruebas "$ORIGEN/src/incidentes.rs" > "$destino/src/incidentes.rs"
    # 4.5: el informe FR-45 lo compone el dispositivo (AD-17); misma regla
    # que incidentes: pura y en el recorte.
    recortar_pruebas "$ORIGEN/src/informe.rs" > "$destino/src/informe.rs"
    cat > "$destino/src/lib.rs" << 'RS'
//! Núcleo Route Designer, recorte para Navius: el canal, las constantes del
//! contrato del Fichero y la detección de incidentes (ver LEEME.txt).

/// Constantes del Fichero de simulación (versión, tabla de `navius:`).
pub mod contrato;

/// Detección de incidentes sobre la Telemetría (4.6, FR-38).
pub mod incidentes;

/// Informe de comparación FR-45 (4.5).
pub mod informe;

pub mod enlace {
    pub mod canal;
}
RS
    sed -e 's/version.workspace = true/version = "0.1.0"/' \
        -e 's/edition.workspace = true/edition = "2021"/' \
        -e 's/authors.workspace = true//' \
        -e '/^ureq = /d' -e '/^urlencoding = /d' -e '/^rand_chacha = /d' \
        "$ORIGEN/Cargo.toml" > "$destino/Cargo.toml"
}

TMP=$(mktemp -d "${TMPDIR:-/tmp}/navius-sync-canal.XXXXXX")
trap 'rm -rf "$TMP"' EXIT
construir "$TMP/rd-core"

if [ "$MODO" = comprobar ]; then
    fallos=0
    if ! diff -rq "$TMP/rd-core/src" "$DESTINO/src" > "$TMP/diff.txt" 2>&1; then
        echo "vendor/rd-core/src NO coincide con $ORIGEN:" >&2
        sed 's/^/  /' "$TMP/diff.txt" >&2
        fallos=1
    fi
    if ! diff -q "$TMP/rd-core/Cargo.toml" "$DESTINO/Cargo.toml" > /dev/null 2>&1; then
        echo "vendor/rd-core/Cargo.toml NO coincide con el recorte de $ORIGEN/Cargo.toml" >&2
        diff "$TMP/rd-core/Cargo.toml" "$DESTINO/Cargo.toml" >&2 || true
        fallos=1
    fi
    if [ "$fallos" -ne 0 ]; then
        echo "arréglalo con: ./sync-canal.sh   (el origen manda)" >&2
        exit 1
    fi
    echo "vendor/rd-core sincronizado con $ORIGEN (sin diferencias)"
    exit 0
fi

rm -rf "$DESTINO/src"
mkdir -p "$DESTINO"
cp -r "$TMP/rd-core/src" "$DESTINO/src"
cp "$TMP/rd-core/Cargo.toml" "$DESTINO/Cargo.toml"
echo "vendor/rd-core sincronizado desde $ORIGEN ($(find "$DESTINO/src" -name '*.rs' | wc -l) ficheros rs)"
