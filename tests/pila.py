# Pila aproximada por barrido, para núcleos donde gdb no consigue desplegar.
#
# Por qué hace falta: en un núcleo de musl/aarch64 gdb-multiarch no llega a
# cargar las bibliotecas (le falta lo que espera del cargador dinámico), así que
# `bt` se para en el primer frame — justo dentro de memcpy, que es donde estaba
# el golpe. Lo que sí tenemos es el ejecutable con líneas de fuente: barrriendo
# la pila y traduciendo cada valor que caiga dentro del código del binario se
# obtiene, en orden, la cadena de llamadas nuestra que llegó hasta ahí.
#
# El detalle que lo estropea: gdb carga los símbolos de un PIE en las direcciones
# *del fichero* (empezando por 0x0), mientras que el núcleo tiene el binario
# deslizado a 0xaaaa… — hay que quitar esa base antes de preguntar por una
# línea. La base sale de comparar el segmento ejecutable del ELF con el mapeo
# grande de código del núcleo.
#
#   gdb-multiarch -q -batch -ex "set architecture aarch64" \
#       -ex "file <navius-con-símbolos>" -ex "core-file <núcleo>" \
#       -x tests/pila.py
import re
import subprocess  # type: ignore

import gdb  # type: ignore

MAR = 512 * 1024  # hasta dónde se barrea la pila


def binario() -> str:
    for o in gdb.objfiles():
        if o.filename and not o.filename.endswith(".so") and "core" not in o.filename:
            return o.filename
    return "?"


def carga_ejecutable(ruta: str):
    """(vaddr, tamaño en memoria) del LOAD ejecutable del ELF (0x0 en un PIE)."""
    salida = subprocess.run(
        ["readelf", "-lW", ruta], capture_output=True, text=True
    ).stdout
    for linea in salida.splitlines():
        m = re.match(
            r"\s*LOAD\s+\S+\s+(0x[0-9a-f]+)\s+\S+\s+\S+\s+(0x[0-9a-f]+)\s+"
            r"\S+\s+(\S.*?)\s*$",
            linea,
        )
        if m and "E" in m.group(3):
            return int(m.group(1), 16), int(m.group(2), 16)
    return 0, 0


def main() -> None:
    secciones = gdb.execute("maintenance info sections", to_string=True)
    trozos = []
    for linea in secciones.splitlines():
        m = re.search(r"(0x[0-9a-f]+)->(0x[0-9a-f]+).*ALLOC.*CODE", linea)
        if m:
            a, b = int(m.group(1), 16), int(m.group(2), 16)
            trozos.append((b - a, a))
    if not trozos:
        print("el núcleo no tiene mapeos de código")
        return
    ruta = binario()
    v, tam_elf = carga_ejecutable(ruta)
    # El mapeo del ejecutable es el que mide lo mismo que su LOAD ejecutable;
    # si no, la heurística del más grande coge una biblioteca y todo lo demás
    # se queda sin resolver.
    tam, inicio = min(trozos, key=lambda t: abs(t[0] - tam_elf))
    base = inicio - v
    print(f"binario: {ruta}")
    print(f"código: {hex(inicio)}..{hex(inicio + tam)}  base={hex(base)}")

    def linea_de(pc: int):
        try:
            ln = gdb.find_pc_line(pc)
        except Exception:
            return None
        if not ln.symtab:
            return None
        return f"{ln.symtab.filename}:{ln.line}"

    sp = int(gdb.parse_and_eval("$sp"))
    lr = int(gdb.parse_and_eval("$x30"))
    pc = int(gdb.parse_and_eval("$pc"))
    print(f"pc={hex(pc)} lr={hex(lr)} sp={hex(sp)}")
    for nombre, valor in (("pc", pc), ("lr", lr)):
        if inicio <= valor < inicio + tam:
            d = linea_de(valor - base)
            print(f"  {nombre} → {d if d else '(sin línea)'}")
        else:
            print(f"  {nombre} → fuera del binario (biblioteca)")

    # Se lee de página en página: el vuelco termina en medio de la pila, y un
    # `read_memory` grande que la cruce falla entero y no devuelve nada.
    inf = gdb.selected_inferior()
    PAGINA = 4096
    pedazos = []
    for inicio_lectura in range(sp & ~(PAGINA - 1), sp + MAR, PAGINA):
        try:
            pedazos.append(bytes(inf.read_memory(inicio_lectura, PAGINA)))
        except gdb.MemoryError:
            continue  # página no volcada
    mem = b"".join(pedazos)
    vistos = set()
    print("── pila (de dentro hacia fuera) ──")
    for i in range(0, len(mem) - 7, 8):
        valor = int.from_bytes(mem[i:i + 8], "little")
        if not (inicio <= valor < inicio + tam):
            continue
        d = linea_de(valor - base)
        if not d or d in vistos:
            continue
        vistos.add(d)
        print(f"  +{hex(i)}  {hex(valor)}  {d}")


main()
