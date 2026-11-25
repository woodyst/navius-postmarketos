//! Constantes compartidas del Fichero de simulación (CONTRATO-FICHERO §1).
//!
//! **Una sola fuente de verdad.** La versión que se escribe, los elementos
//! `navius:` reconocidos, dónde vive cada uno y qué obligatoriedad tiene según
//! el estado del fix viven aquí y sólo aquí; el dispositivo los toma de
//! `vendor/rd-core` (`sync-canal.sh` copia este módulo tal cual, byte a byte,
//! como hizo con el canal en 2.3/D1). Copiar la tabla a mano en el lector del
//! teléfono sería dos fuentes que derivan: el escritor emitiría `navius:speed`
//! y el lector lo llamaría «desconocido» el día que alguien añada un campo.
//!
//! Lo que esta tabla **no** decide: cómo se escribe el GPX (`exportar`) ni cómo
//! se lee (`gps_reproductor` en Navius). Decide qué es contrato y qué es
//! aditivo, que es lo que las dos orillas tienen que contestar igual.

/// Versión del Fichero que este código escribe y sabe leer.
pub const VERSION_SOPORTADA: &str = "1.0";

/// Namespace de las extensiones del contrato.
pub const NS_NAVIUS: &str = "https://navius.egpsistemas.com/gpx";

/// Namespace de GPX 1.1 (lo estándar: `time`, `lat`, `lon` y el envoltorio).
pub const NS_GPX: &str = "http://www.topografix.com/GPX/1/1";

/// Dónde vive un elemento dentro del `<gpx>`.
///
/// La misma etiqueta puede significar dos cosas según el sitio y hay que
/// distinguirlas: `<navius:speed mps="…"/>` dentro de un `trkpt` es la
/// velocidad declarada (entrada de comportamiento), y `<navius:speed
/// vmin_kmh="…"/>` dentro de `metadata/extensions` es la horquilla de la
/// cinemática (informativa).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Sitio {
    /// Hijo directo de `<gpx>` (`trk`, `metadata`).
    Raiz,
    /// Hijo directo de `<metadata>` (`name`, `time`, `extensions`).
    Metadata,
    /// Dentro de `<metadata><extensions>`.
    MetadataExtensiones,
    /// Hijo directo de `<trkpt>` (`time` y las extensiones).
    Trkpt,
    /// Dentro de `<trkpt><extensions>`.
    TrkptExtensiones,
}

/// Cuándo es obligatorio un elemento o atributo.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Exigencia {
    /// Siempre (v1.0): sin él, el Fichero se rechaza.
    Siempre,
    /// Sólo con `navius:fix@ok="1"`. Con `ok="0"` la coordenada se entrega
    /// igual pero la velocidad y la precisión **no** se inventan (cero sería
    /// una velocidad declarada falsa; el centinela de «desconocida» es del
    /// puerto, no del contrato).
    ConFixValido,
    /// Opcional: si falta, no pasa nada; si está, se lee como dice `lectura`.
    Nunca,
}

/// Para qué se lee el campo.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Lectura {
    /// Entra en el comportamiento (versión, cadencia nominal, fix, velocidad,
    /// precisión y el instante de entrega).
    Entrada,
    /// Se lee para informar al humano (nombre, semilla, horquilla de
    /// velocidades, huecos declarados).
    Informativo,
    /// Sólo evaluación: **prohibida** su lectura como entrada (la posición
    /// limpia no puede mover la simulada).
    Evaluacion,
}

/// Un atributo del contrato.
#[derive(Clone, Copy, Debug)]
pub struct AtributoContrato {
    pub nombre: &'static str,
    pub exigencia: Exigencia,
    pub lectura: Lectura,
}

/// Un elemento `navius:` del contrato.
#[derive(Clone, Copy, Debug)]
pub struct ElementoContrato {
    /// Nombre local sin prefijo (`sim`, `speed`, `acc`, `fix`, `sol`…).
    pub nombre: &'static str,
    pub sitio: Sitio,
    pub exigencia: Exigencia,
    pub lectura: Lectura,
    pub atributos: &'static [AtributoContrato],
}

const fn atr(nombre: &'static str, exigencia: Exigencia, lectura: Lectura) -> AtributoContrato {
    AtributoContrato {
        nombre,
        exigencia,
        lectura,
    }
}

/// La tabla de §1.1, con la errata del 2026-11-23 ya aplicada (la velocidad
/// viaja en `navius:speed@mps`, dentro de `trkpt/extensions`).
pub const ELEMENTOS: &[ElementoContrato] = &[
    // ── metadata/extensions: la cabecera del Fichero ───────────────────────
    ElementoContrato {
        nombre: "sim",
        sitio: Sitio::MetadataExtensiones,
        // Sin versión no se reproduce nada (FR-17): es el único rechazo que
        // pide reexportar.
        exigencia: Exigencia::Siempre,
        lectura: Lectura::Entrada,
        atributos: &[
            atr("version", Exigencia::Siempre, Lectura::Entrada),
            // D1 (3.1): la cadencia nominal con la que se rellenan los huecos
            // sin `trkpt`. Si falta, se toma el intervalo modal de los `time`.
            atr("cadence_hz", Exigencia::Nunca, Lectura::Entrada),
            atr("seed", Exigencia::Nunca, Lectura::Informativo),
            atr("costing", Exigencia::Nunca, Lectura::Informativo),
            atr("designer", Exigencia::Nunca, Lectura::Informativo),
        ],
    },
    ElementoContrato {
        nombre: "speed",
        sitio: Sitio::MetadataExtensiones,
        exigencia: Exigencia::Nunca,
        lectura: Lectura::Informativo,
        atributos: &[
            atr("vmin_kmh", Exigencia::Nunca, Lectura::Informativo),
            atr("vmax_kmh", Exigencia::Nunca, Lectura::Informativo),
            atr("accel_max", Exigencia::Nunca, Lectura::Informativo),
            atr("brake_max", Exigencia::Nunca, Lectura::Informativo),
        ],
    },
    ElementoContrato {
        nombre: "start",
        sitio: Sitio::MetadataExtensiones,
        exigencia: Exigencia::Nunca,
        lectura: Lectura::Informativo,
        atributos: &[atr("time", Exigencia::Nunca, Lectura::Informativo)],
    },
    // ── trkpt/extensions: lo que mueve el puerto ───────────────────────────
    ElementoContrato {
        nombre: "fix",
        sitio: Sitio::TrkptExtensiones,
        exigencia: Exigencia::Siempre,
        lectura: Lectura::Entrada,
        atributos: &[atr("ok", Exigencia::Siempre, Lectura::Entrada)],
    },
    ElementoContrato {
        nombre: "speed",
        sitio: Sitio::TrkptExtensiones,
        // Con `ok="0"` no: la velocidad de un corte es 0 explícita y la pone
        // el lector, no el fichero ajeno que aún la escriba.
        exigencia: Exigencia::ConFixValido,
        lectura: Lectura::Entrada,
        atributos: &[atr("mps", Exigencia::ConFixValido, Lectura::Entrada)],
    },
    ElementoContrato {
        nombre: "acc",
        sitio: Sitio::TrkptExtensiones,
        exigencia: Exigencia::ConFixValido,
        lectura: Lectura::Entrada,
        atributos: &[atr("m", Exigencia::ConFixValido, Lectura::Entrada)],
    },
    ElementoContrato {
        nombre: "sol",
        sitio: Sitio::TrkptExtensiones,
        exigencia: Exigencia::Nunca,
        lectura: Lectura::Evaluacion,
        atributos: &[
            atr("lat", Exigencia::Nunca, Lectura::Evaluacion),
            atr("lon", Exigencia::Nunca, Lectura::Evaluacion),
            atr("hdg", Exigencia::Nunca, Lectura::Evaluacion),
        ],
    },
    ElementoContrato {
        nombre: "gap",
        sitio: Sitio::TrkptExtensiones,
        exigencia: Exigencia::Nunca,
        lectura: Lectura::Informativo,
        atributos: &[
            atr("start", Exigencia::Nunca, Lectura::Informativo),
            atr("end", Exigencia::Nunca, Lectura::Informativo),
            atr("reason", Exigencia::Nunca, Lectura::Informativo),
        ],
    },
    ElementoContrato {
        nombre: "hdg",
        sitio: Sitio::TrkptExtensiones,
        exigencia: Exigencia::Nunca,
        lectura: Lectura::Evaluacion,
        atributos: &[
            atr("deg", Exigencia::Nunca, Lectura::Evaluacion),
            atr("value", Exigencia::Nunca, Lectura::Evaluacion),
        ],
    },
];

/// El elemento `nombre` en el sitio `sitio`, si el contrato lo reconoce.
pub fn elemento(sitio: Sitio, nombre: &str) -> Option<&'static ElementoContrato> {
    ELEMENTOS
        .iter()
        .find(|e| e.sitio == sitio && e.nombre == nombre)
}

/// El atributo `nombre` de un elemento del contrato.
pub fn atributo(e: &ElementoContrato, nombre: &str) -> Option<&'static AtributoContrato> {
    e.atributos.iter().find(|a| a.nombre == nombre)
}

/// ¿Es un elemento `navius:` conocido en ese sitio? Lo desconocido se ignora
/// y se lista (aditivo = compatible), nunca se rechaza por sí solo.
pub fn reconocido(sitio: Sitio, nombre: &str) -> bool {
    elemento(sitio, nombre).is_some()
}

/// ¿Es obligatorio el elemento en ese estado del fix?
pub fn exigido(e: &ElementoContrato, has_fix: bool) -> bool {
    match e.exigencia {
        Exigencia::Siempre => true,
        Exigencia::ConFixValido => has_fix,
        Exigencia::Nunca => false,
    }
}

/// ¿Es obligatorio el atributo en ese estado del fix?
///
/// Existe para que el lector del teléfono no reescriba la obligatoriedad: la
/// pregunta a la tabla («¿este `navius:speed@mps` se exige con `ok=1`?») en vez
/// de tener su propia copia de la regla. Cambiar una `Exigencia` aquí cambia lo
/// que el lector rechaza.
pub fn exigido_atributo(a: &AtributoContrato, has_fix: bool) -> bool {
    match a.exigencia {
        Exigencia::Siempre => true,
        Exigencia::ConFixValido => has_fix,
        Exigencia::Nunca => false,
    }
}

/// Cómo se lleva este código con la versión que declara un Fichero.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Compatibilidad {
    /// La misma versión mayor: se lee tal cual.
    Igual,
    /// Versión mayor más nueva: se reproduce lo entendido y se avisa de la
    /// incompatibilidad parcial, con la lista de lo ignorado (FR-17).
    Mayor { major: u32, minor: u32 },
    /// Versión mayor más antigua: se intenta hacia arriba, avisando.
    Anterior { major: u32, minor: u32 },
    /// No es `MAYOR.MENOR` numérica: el Fichero está malformado y se rechaza.
    Malformada,
}

/// Compara la `version` declarada con [`VERSION_SOPORTADA`].
///
/// Se admite `1` y `1.0` (la forma del contrato); cualquier otra cosa —tres
/// componentes, letras, vacío, comas— es malformada. El contrato dice
/// «malformado ⇒ rechazo», así que aquí no se adivina: se dice que no.
pub fn compatibilidad(version: &str) -> Compatibilidad {
    let v = version.trim();
    let mut partes = v.split('.');
    let Some(mayor) = partes.next().and_then(numero) else {
        return Compatibilidad::Malformada;
    };
    let menor = match partes.next() {
        Some(m) => match numero(m) {
            Some(n) => n,
            None => return Compatibilidad::Malformada,
        },
        None => 0,
    };
    if partes.next().is_some() {
        return Compatibilidad::Malformada;
    }
    let (mio_mayor, mio_menor) = version_soportada();
    if mayor > mio_mayor {
        Compatibilidad::Mayor {
            major: mayor,
            minor: menor,
        }
    } else if mayor < mio_mayor {
        Compatibilidad::Anterior {
            major: mayor,
            minor: menor,
        }
    } else {
        let _ = mio_menor;
        Compatibilidad::Igual
    }
}

/// `MAYOR.MENOR` de [`VERSION_SOPORTADA`] ya parseada.
pub fn version_soportada() -> (u32, u32) {
    // La constante es nuestra y está en este fichero: si no parsea, es un
    // error de programación, no de datos, y el test lo caza.
    let mut p = VERSION_SOPORTADA.split('.');
    let mayor = p.next().and_then(numero).unwrap_or(0);
    let menor = p.next().and_then(numero).unwrap_or(0);
    (mayor, menor)
}

fn numero(s: &str) -> Option<u32> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse().ok()
}

