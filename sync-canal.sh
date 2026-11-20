#!/usr/bin/env bash
# Sincroniza el núcleo del canal (route_designer/core/src/enlace) hacia el
# árbol de Navius. EL ORIGEN MANDA SIEMPRE: nunca editar vendor/rd-core a
# mano (ver vendor/rd-core/LEEME.txt).
#
# ¿Por qué vendorizado y no un path-dependency? Porque `pmbootstrap build
# --src` copia el árbol con `rsync -a` (los symlinks no viajan) y un
# `path = "../route_designer/core"` sería inalcanzable dentro del chroot.
# El recorte viaja commiteado: si el codec cambia, `git diff` lo dice.
set -euo pipefail
AQUI=$(cd "$(dirname "$0")" && pwd)
ORIGEN="${RD_CORE_SRC:-$AQUI/../route_designer/core}"
DESTINO="$AQUI/vendor/rd-core"
[ -d "$ORIGEN/src/enlace/canal" ] || { echo "ERROR: no hay núcleo del canal en $ORIGEN" >&2; exit 1; }
rm -rf "$DESTINO/src/enlace"
mkdir -p "$DESTINO/src"
cp -r "$ORIGEN/src/enlace" "$DESTINO/src/enlace"
cat > "$DESTINO/src/lib.rs" << 'RS'
//! Núcleo Route Designer, recorte para Navius: solo el canal (ver LEEME.txt).
pub mod enlace {
    pub mod canal;
}
RS
sed -e 's/version.workspace = true/version = "0.1.0"/' \
    -e 's/edition.workspace = true/edition = "2021"/' \
    -e 's/authors.workspace = true//' \
    -e '/^ureq = /d' -e '/^urlencoding = /d' -e '/^rand_chacha = /d' \
    "$ORIGEN/Cargo.toml" > "$DESTINO/Cargo.toml"
echo "vendor/rd-core sincronizado desde $ORIGEN ($(find "$DESTINO/src" -name '*.rs' | wc -l) ficheros rs)"
