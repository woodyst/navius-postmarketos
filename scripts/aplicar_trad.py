#!/usr/bin/env python3
"""Aplica /tmp/trad19/<lang>.json a po/<lang>.po.

- Valida: 89 claves == master_ids.json; sin traducciones vacías; placeholders
  %1..%N preservados; espacios inicial/final preservados.
- Escribe msgstr escapando como .po (\" y \\n) y quita el flag '#, fuzzy'.
- Verifica con msgfmt y cuenta pendientes tras aplicar.
Uso: aplicar_trad.py <lang> [<lang> ...]
"""
import json, re, subprocess, sys, os

RAIZ = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
os.chdir(RAIZ)
IDS = json.load(open('/tmp/trad19/master_ids.json', encoding='utf-8'))

def validar(lang, trad):
    errs = []
    if set(trad.keys()) != set(IDS):
        faltan = [s for s in IDS if s not in trad]
        sobran = [s for s in trad if s not in IDS]
        errs.append(f"claves: faltan {len(faltan)} sobran {len(sobran)}")
        for s in faltan[:3]: errs.append(f"  falta: {s[:60]}")
        for s in sobran[:3]: errs.append(f"  sobra: {s[:60]}")
    for k, v in trad.items():
        if not isinstance(v, str) or v.strip() == '':
            errs.append(f"vacía: {k[:60]}"); continue
        ph_k = sorted(re.findall(r'%\d', k)); ph_v = sorted(re.findall(r'%\d', v))
        if ph_k != ph_v:
            errs.append(f"placeholders {k[:40]}: {ph_k} vs {ph_v}")
        if (k[:1] == ' ') != (v[:1] == ' '):
            errs.append(f"espacio inicial: {k[:40]!r} vs {v[:40]!r}")
        if '\\n' in k and v.count('\\n') != k.count('\\n'):
            errs.append(f"\\n: {k[:40]!r}")
    return errs

def aplicar(lang):
    po = f'po/{lang}.po'
    trad = json.load(open(f'/tmp/trad19/{lang}.json', encoding='utf-8'))
    errs = validar(lang, trad)
    if errs:
        print(f'{lang}: VALIDACION FALLA')
        for e in errs[:12]: print('  ', e)
        return False
    lines = open(po, encoding='utf-8').read().split('\n')
    out = []
    i = 0
    n_apl = 0
    while i < len(lines):
        l = lines[i]
        if l.startswith('#,') and 'fuzzy' in l:
            # mirar si la entrada siguiente tiene msgid traducible: quitar fuzzy
            # solo se aplica a las de nuestra lista; se decide más abajo al
            # ver el msgstr — estrategia simple: quitar SIEMPRE el fuzzy y
            # rellenar msgstr si el msgid está en la lista.
            rest = l.replace('fuzzy', '').strip()
            out.append(rest if rest else None)  # None = borra la línea
            i += 1
            continue
        if l.startswith('msgid '):
            # capturar el msgid completo (puede ser multi-línea)
            mid_lines = [l]
            j = i + 1
            while j < len(lines) and (lines[j].startswith('"') or lines[j].strip() == ''):
                if lines[j].startswith('"'):
                    mid_lines.append(lines[j]); j += 1
                else:
                    break
            msgid = ''.join(re.findall(r'"((?:[^"\\]|\\.)*)"', ' '.join(mid_lines)))
            # des-escapar para comparar con la lista cruda
            msgid_raw = msgid.replace('\\n', '\n').replace('\\"', '"')
            # buscar msgstr de la entrada
            k = j
            while k < len(lines) and not lines[k].startswith('msgstr'):
                k += 1
            if k < len(lines) and msgid_raw in trad:
                # saltar el msgstr viejo (multi-línea)
                m = k
                m_lines = [lines[m]]
                m += 1
                while m < len(lines) and lines[m].startswith('"'):
                    m_lines.append(lines[m]); m += 1
                # nuevo msgstr: una línea escapada
                esc = trad[msgid_raw].replace('\\', '\\\\').replace('"', '\\"')
                # ojo: el json ya trae \n como salto real si el traductor lo
                # puso así; normalizar a escape .po
                esc = esc.replace('\n', '\\n')
                out.extend(mid_lines)
                out.append(f'msgstr "{esc}"')
                n_apl += 1
                i = m
                continue
            else:
                out.extend(mid_lines)
                i = j
                continue
        out.append(l)
        i += 1
    out = [x for x in out if x is not None]
    open(po, 'w', encoding='utf-8').write('\n'.join(out))
    r = subprocess.run(['msgfmt', '--check-format', '-o', '/dev/null', po],
                       capture_output=True, text=True)
    if r.returncode != 0:
        print(f'{lang}: msgfmt FALLA: {r.stderr[:300]}')
        return False
    t = subprocess.run(['msgattrib', '--untranslated', '--no-obsolete', po],
                       capture_output=True, text=True).stdout
    untr = len([m for m in re.finditer(r'\nmsgid ((?:"(?:[^"\\]|\\.)*"\s*)+)msgstr', t)
                if ''.join(re.findall(r'"((?:[^"\\]|\\.)*)"', m.group(1)))])
    fz = len(re.findall(r'^#, fuzzy', '\n'.join(out), re.M))
    print(f'{lang}: aplicadas {n_apl}, quedan sin traducir {untr}, fuzzy {fz}')
    return untr == 0 and fz == 0

ok = True
for lang in sys.argv[1:]:
    ok = aplicar(lang) and ok
sys.exit(0 if ok else 1)