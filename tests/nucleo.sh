#!/usr/bin/env bash
# Saca la pila de un núcleo del teléfono sin depurador en el teléfono.
#
#   ./tests/nucleo.sh                      último núcleo de navius
#   ./tests/nucleo.sh core.navius.12345    uno concreto (nombre en el teléfono)
#   MAX_NUCLEOS=3 ./tests/nucleo.sh        los N más recientes, uno tras otro
#
# Por qué en el host y no en el teléfono: el dispositivo no tiene gdb ni apk
# para instalarlo (repos vacíos), y un núcleo son ~800 MB descomprimidos — el
# sitio donde hay disco y donde vive gdb-multiarch es el ordenador.
#
# Tres cosas tienen que cuadrar para que la pila diga algo:
#  1. El binario con símbolos. `abuild` despoja el binario del paquete; sin
#     `options="!strip"` y `CARGO_PROFILE_RELEASE_DEBUG=line-tables-only` en el
#     APKBUILD no hay líneas de fuente (queda al menos el nombre de la función).
#  2. Las bibliotecas del teléfono: gdb las busca por la ruta que consta en el
#     núcleo, así que se copian a un sysroot con esa misma estructura. Se hace
#     una sola vez y se reutiliza (/tmp/sysroot-<dispositivo>).
#  3. `set architecture aarch64`: el host es x86_64 y gdb-multiarch no adivina
#     el arquitectura desde un núcleo sin ejecutable asociado.
set -uo pipefail

DEVICE=${DEVICE:-epo2lan}
SYSROOT=${SYSROOT:-/tmp/sysroot-$DEVICE}
TRABAJO=${TRABAJO:-/tmp/navius-nucleo}
MAX_NUCLEOS=${MAX_NUCLEOS:-1}
PAQUETE=${PAQUETE:-$(ls -t "$HOME"/.local/var/pmbootstrap/packages/*/aarch64/navius-*.apk 2>/dev/null | head -1)}

s() { ssh -o ConnectTimeout=8 "$DEVICE" "$@"; }

if ! command -v gdb-multiarch >/dev/null; then
    echo "falta gdb-multiarch:  sudo apt install gdb-multiarch" >&2
    exit 2
fi
if ! command -v unzstd >/dev/null; then
    echo "falta zstd (paquete zstd)" >&2
    exit 2
fi
if [ -z "$PAQUETE" ] || [ ! -r "$PAQUETE" ]; then
    echo "no hay .apk de navius compilado; el núcleo sin binario no dice nada" >&2
    exit 2
fi

# ── 1. los núcleos del teléfono ──────────────────────────────────────────────
mapfile -t nucleos < <(s "ls -t /var/lib/systemd/coredump/core.navius.* 2>/dev/null" | head -"$MAX_NUCLEOS")
if [ "${#nucleos[@]}" -eq 0 ]; then
    echo "el teléfono no tiene núcleos de navius (/var/lib/systemd/coredump)" >&2
    exit 1
fi
echo "núcleos: ${#nucleos[@]}"

mkdir -p "$TRABAJO"

# ── 2. el binario con símbolos, del paquete ──────────────────────────────────
BIN=$TRABAJO/navius
if [ ! -x "$BIN" ] || [ "$PAQUETE" -nt "$BIN" ]; then
    rm -rf "$TRABAJO/apk" && mkdir -p "$TRABAJO/apk"
    tar xf "$PAQUETE" -C "$TRABAJO/apk" 2>/dev/null
    cp "$TRABAJO/apk/usr/bin/navius" "$BIN"
fi
echo "binario: $PAQUETE"
file "$BIN" | sed 's/^/  /'

# ── 3. sysroot con las bibliotecas del teléfono ──────────────────────────────
if [ ! -d "$SYSROOT/usr/lib" ] || [ -z "$(ls -A "$SYSROOT/usr/lib" 2>/dev/null)" ]; then
    echo "copiando las bibliotecas del teléfono a $SYSROOT (una sola vez)"
    # Lista de las bibliotecas realmente mapeadas: se saca de un primer paso de
    # gdb sobre el núcleo (los avisos «Can't open file» son justo esa lista).
    s 'rm -rf /tmp/sl; mkdir -p /tmp/sl'
    # Sin `ldd` útil en musl, se copian todas las .so de /usr/lib (nivel 1) y
    # los plugins de gstreamer que aparezcan mapeados: ~300 MB, una vez.
    s 'for f in /usr/lib/*.so*; do cp -L "$f" /tmp/sl/ 2>/dev/null; done; du -sh /tmp/sl; tar cf /tmp/sl.tar -C /tmp/sl .' >/dev/null
    scp -q "$DEVICE:/tmp/sl.tar" "$TRABAJO/sl.tar"
    mkdir -p "$SYSROOT/usr/lib"
    tar xf "$TRABAJO/sl.tar" -C "$SYSROOT/usr/lib"
    s 'rm -f /tmp/sl.tar; rm -rf /tmp/sl'
fi

# ── 4. pila ──────────────────────────────────────────────────────────────────
for n in "${nucleos[@]}"; do
    zst=$TRABAJO/$(basename "$n")
    nucleo="${zst%.zst}"
    if [ ! -f "$nucleo" ]; then
        echo
        echo "── trayendo $(basename "$n")"
        scp -q "$DEVICE:$n" "$zst" && unzstd -f -q "$zst" && rm -f "$zst"
    fi
    [ -f "$nucleo" ] || { echo "  no se pudo descomprimir"; continue; }
    echo
    echo "════ $(basename "$n")"
    timeout 900 gdb-multiarch -q -batch \
        -ex "set architecture aarch64" \
        -ex "set sysroot $SYSROOT" \
        -ex "set auto-load safe-path $SYSROOT/usr/lib" \
        -ex "file $BIN" \
        -ex "core-file $nucleo" \
        -ex 'printf "pc=%p lr=%p sp=%p\n", $pc, $x30, $sp' \
        -ex "bt 30" \
        -ex 'echo \n── hilos ──\n' \
        -ex "info threads" \
        2>&1 | grep -vE "^aviso|Can't open file|Nuevo LWP"

    # Y la pila nuestra, por barrido: en musl gdb no despliega, pero el
    # binario tiene líneas de fuente y con eso la cadena de llamadas sale.
    if [ -f tests/pila.py ]; then
        echo
        echo "── pila por barrido ──"
        timeout 900 gdb-multiarch -q -batch \
            -ex "set architecture aarch64" \
            -ex "file $BIN" \
            -ex "core-file $nucleo" \
            -x tests/pila.py 2>&1 | grep -vE "^aviso|Can't open file|Nuevo LWP"
    fi
done
