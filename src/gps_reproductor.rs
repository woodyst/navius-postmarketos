//! Lector del Fichero de simulación (historia 3.1): **el Reproductor GPS**.
//!
//! Lee el GPX del Fichero en streaming pull (`quick-xml`, AD-11) y produce
//! exactamente el formato de tanda que ya come `SimGpsFeed`
//! (`cargar_ticks`/`encolar_tanda`/`recargar`, spec 2.1). **No entrega
//! posiciones**: la cola única del feed es el único productor que emite por el
//! puerto; este módulo sólo convierte un fichero en una tanda planificada.
//! Por eso aquí no hay `pos_*` ni `position_changed`: la superficie congelada
//! del puerto es del feed y no se toca (AD-8).
//!
//! Lo que la historia pide, y dónde está cada cosa:
//!
//! - **Un solo productor de la cola.** No lo decide este módulo, lo decide
//!   `Main.qml` (QML es el único orquestador, AD-8/ENGANCHE): aquí no se sabe
//!   si hay un canal emitiendo, y no se pregunta.
//! - **El instante de entrega es el `time` del trkpt** (AD-4), convertido a
//!   `t_ms` relativo al ancla del feed. El teléfono no pone en hora nada:
//!   `t_ms(i) = time_abs(i) − time_abs(primer trkpt entregado)`.
//! - **Memoria plana** (AD-11, FR-26/27): nunca hay un documento en memoria ni
//!   una lista de ticks guardada. El resumen y la tanda se obtienen con
//!   pasadas pull sobre el mismo fichero, con un buffer de lectura reutilizado.
//!   `abrir` no espera a tener todo para poder iniciar: lo que hace es el
//!   escaneo de resumen, que es contador, suma de distancias, primero y último
//!   `time` y cuenta de huecos.
//! - **Degradar con aviso, nunca en silencio** (FR-17): elemento o atributo
//!   `navius:` desconocido se ignora y se **lista**; versión mayor avisa de
//!   incompatibilidad parcial y reproduce lo entendido; sin versión o
//!   malformado se rechaza con un mensaje que dice qué hacer, sin cerrarse.
//! - **Los huecos sin trkpt se rellenan** con `ok=0` sintéticos al ritmo
//!   nominal (D1 del 25/11), y cada hueco relleno queda listado: el relleno no
//!   se confunde con lo grabado.
//!
//! Un solo hilo, el de QML: cero `std::thread`, cero tokio (AD-10). Sin la
//! puerta de depuración el objeto ni siquiera se instancia (`Main.qml`), y
//! este módulo no crea temporizadores: no tiene ninguno.

use rusqlite::{params, Connection};
use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};

use qmetaobject::*;
use quick_xml::events::{BytesStart, Event};
use quick_xml::name::{QName, ResolveResult};
use quick_xml::reader::NsReader;
use quick_xml::XmlVersion;

// Las constantes del Fichero (versión, tabla de `navius:` y su obligatoriedad
// por estado del fix) NO se copian aquí: vienen de `rd-core`, el mismo texto
// que compila el diseñador (`vendor/rd-core` vía `sync-canal.sh`).
use rd_core::contrato::{self, Compatibilidad, Sitio};

// ---------------------------------------------------------------------------
// Tiempo UTC del contrato.
// ---------------------------------------------------------------------------
/// Copia **deliberada** de `route_designer/core/src/exportar/tiempo.rs`
/// (epic-3-context: «las piezas de contrato compartidas se duplican byte a
/// byte»). El contrato sólo admite `…THH:MM:SS[.mmm]Z`: todo lo que se aleje
/// de esa forma se rechaza, no se «interpreta». Duplicarlo aquí evita que el
/// teléfono dependa del crate del diseñador (que arrastra ureq) y, a la vez,
/// que las dos orillas acepten cosas distintas.
mod tiempo {
    const DIA_MS: i64 = 86_400_000;

    /// Convierte ms UTC (epoch) a la cadena ISO con milisegundos del contrato.
    pub fn iso_utc(ms: i64) -> String {
        let dias = ms.div_euclid(DIA_MS);
        let resto = ms.rem_euclid(DIA_MS);
        let (h, mi, se, mil) = (
            resto / 3_600_000,
            resto % 3_600_000 / 60_000,
            resto % 60_000 / 1000,
            resto % 1000,
        );
        let (y, mo, d) = civil_desde_dias(dias);
        format!("{y:04}-{mo:02}-{d:02}T{h:02}:{mi:02}:{se:02}.{mil:03}Z")
    }

    /// Analiza la cadena exacta del contrato (`…THH:MM:SS.mmmZ` o sin
    /// milisegundos `…THH:MM:SSZ`). Cualquier otra forma es `None`.
    pub fn desde_iso_utc(t: &str) -> Option<i64> {
        let b = t.as_bytes();
        let sin_mil = b.len() == 20;
        if b.len() != 20 && b.len() != 24 {
            return None;
        }
        if b[4] != b'-' || b[7] != b'-' || b[10] != b'T' || b[13] != b':' || b[16] != b':' {
            return None;
        }
        if b[23 - if sin_mil { 4 } else { 0 }] != b'Z' {
            return None;
        }
        // El separador decimal tiene que ser PUNTO: «…00,000Z» tiene la misma
        // longitud y sus tres cifras parsean.
        if !sin_mil && b[19] != b'.' {
            return None;
        }
        let dig = |i: usize, n: usize| -> Option<i64> {
            let mut v = 0i64;
            for &c in &b[i..i + n] {
                if !c.is_ascii_digit() {
                    return None;
                }
                v = v * 10 + i64::from(c - b'0');
            }
            Some(v)
        };
        let (y, mo, d) = (dig(0, 4)?, dig(5, 2)?, dig(8, 2)?);
        let (h, mi, se) = (dig(11, 2)?, dig(14, 2)?, dig(17, 2)?);
        let mil = if sin_mil { 0 } else { dig(20, 3)? };
        if mo < 1 || mo > 12 || d < 1 || d > dias_en_mes(y, mo) || h > 23 || mi > 59 || se > 59 {
            return None;
        }
        Some(dias_desde_civil(y, mo, d) * DIA_MS + h * 3_600_000 + mi * 60_000 + se * 1000 + mil)
    }

    /// Algoritmo civil de Hinnant: día → (año, mes, día) proleptico gregoriano.
    fn civil_desde_dias(z0: i64) -> (i64, u32, u32) {
        let z = z0 + 719_468;
        let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
        let doe = (z - era * 146_097) as u64;
        let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
        let y = yoe as i64 + era * 400;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
        let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
        (if m <= 2 { y + 1 } else { y }, m, d)
    }

    /// Inverso: (año, mes, día) → día desde 1970-01-01.
    fn dias_desde_civil(y0: i64, m: i64, d: i64) -> i64 {
        let y = if m <= 2 { y0 - 1 } else { y0 };
        let era = if y >= 0 { y } else { y - 399 } / 400;
        let yoe = y - era * 400;
        let mp = if m > 2 { m - 3 } else { m + 9 };
        let doy = (153 * mp + 2) / 5 + d - 1;
        let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
        era * 146_097 + doe - 719_468
    }

    fn es_bisiesto(y: i64) -> bool {
        (y % 4 == 0 && y % 100 != 0) || y % 400 == 0
    }

    fn dias_en_mes(y: i64, m: i64) -> i64 {
        match m {
            1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
            4 | 6 | 9 | 11 => 30,
            2 => {
                if es_bisiesto(y) {
                    29
                } else {
                    28
                }
            }
            _ => 0,
        }
    }
}

// ---------------------------------------------------------------------------
// Límites (memoria plana: todo lo que crece con el fichero está acotado)
// ---------------------------------------------------------------------------
/// Buffer de lectura reutilizado en todas las pasadas (AD-11).
const LECTURA_BYTES: usize = 64 * 1024;
/// Cota de la lista de avisos que se devuelve a la pantalla.
const MAX_AVISOS: usize = 200;
/// Cota de los avisos de huecos rellenos. Presupuesto **aparte** del de
/// rarezas: D1 pide que cada hueco relleno quede listado y un fichero con 200
/// elementos `navius:` raros no puede dejar sin lista al relleno (que es lo
/// que evita confundirlo con lo grabado). El detalle por hueco ya lo acota
/// `MAX_HUECOS_LISTADOS`; esto acota el "y N huecos más".
const MAX_AVISOS_HUECOS: usize = 32;
/// Cuántos huecos se detallan uno a uno; el resto se resume en una línea.
const MAX_HUECOS_LISTADOS: usize = 10;
/// Cota del histograma con el que se busca el intervalo modal de los `time`.
const MAX_INTERVALOS: usize = 512;
/// Intervalo de reserva si el fichero no permite deducir ninguno.
const INTERVALO_POR_DEFECTO_MS: i64 = 1000;
/// Techo de ticks de una tanda: **el mismo** `MAX_TICKS` de la cola del feed
/// (2.1), importado, no copiado. 20.000 son más de cinco horas a 1 Hz; un
/// fichero mayor pide entrega por trozos (3.4) y hoy se rechaza diciéndolo, en
/// vez de construir una tanda que el feed iba a tirar.
const MAX_ENTREGABLES: usize = crate::sim_gps_feed::MAX_TICKS;

/// 3.6 (D2): lo que una traza real NO graba se declara, no se inventa en
/// silencio. La BD del tracker y el GPX que exporta no traen precisión: se
/// entrega 5 m en todos los ticks y el cartón lo dice (aviso del Resumen).
pub const ACC_DECLARADO_M: f64 = 5.0;
/// Tope de bytes del Fichero: el tiempo de lectura no puede quedar sin acotar
/// por un fichero de cientos de MB. Una hora a 1 Hz son ~1,2 MB; 64 MiB dan
/// sitio de sobra para los 20.000 ticks del techo (a ~3 KB por trkpt).
///
/// Es **la constante del núcleo** (`fichero::TAM_MAX`), no un segundo 64 MiB
/// escrito aquí: el emisor rechaza el `file_push` con ese mismo número, y si
/// los dos divergieran se transferiría el fichero entero por TLS para
/// rechazarlo al final en el lector, y además con el motivo equivocado
/// (`contenido` en vez de `tam`). La prueba
/// `el_tope_del_fichero_es_el_del_nucleo` fija la igualdad.
const MAX_BYTES_FICHERO: u64 = rd_core::enlace::canal::fichero::TAM_MAX;
/// Radio medio terrestre para la distancia del resumen (idéntico al del core,
/// `modelo::trayecto::RADIO_TIERRA_M`: la misma cifra que muestra el diseñador
/// para el mismo fichero; con 6.371.008,8 m la distancia no coincidía).
const RADIO_TIERRA_M: f64 = 6_371_000.0;

// ---------------------------------------------------------------------------
// Rechazo: las dos piezas del contrato de errores de Navius
// ---------------------------------------------------------------------------
/// `qué pasó` + `qué hacer`. Un Fichero malo nunca cierra Navius: se contesta
/// con esto y la app sigue como estaba.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rechazo {
    pub mensaje: String,
    pub que_hacer: String,
}

impl Rechazo {
    fn nuevo(mensaje: impl Into<String>, que_hacer: impl Into<String>) -> Self {
        Rechazo {
            mensaje: mensaje.into(),
            que_hacer: que_hacer.into(),
        }
    }

    /// `{"ok":false,"error":…,"que_hacer":…}` para la pantalla de Debug.
    fn json(&self) -> String {
        format!(
            "{{\"ok\":false,\"error\":\"{}\",\"que_hacer\":\"{}\"}}",
            esc(&self.mensaje),
            esc(&self.que_hacer)
        )
    }
}

/// Escapado mínimo de una cadena JSON (el móvil no lleva serde, 2.1).
fn esc(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push(' '),
            c => out.push(c),
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Resumen del Fichero (lo que 3.3 dibujará sin releer el fichero)
// ---------------------------------------------------------------------------
/// Resultado del escaneo de `abrir`. Nada de ticks guardados: contadores y
/// agregados, que es lo que se puede tener con memoria plana.
#[derive(Clone, Debug)]
pub struct Resumen {
    /// Versión declarada en `navius:sim@version` (ya validada).
    pub version: String,
    /// Tamaño del fichero en bytes cuando se abrió. Sirve para no entregar una
    /// tanda calculada sobre otro contenido: si el fichero cambió entre
    /// `abrir` y la tanda, se rechaza en vez de dar por buena una tanda corta.
    pub bytes: u64,
    /// Nº de `trkpt` reales del fichero.
    pub n: usize,
    /// Ticks que saldrán de verdad por la cola: reales + sintéticos de hueco.
    pub entregables: usize,
    /// `time` del último trkpt menos el del primero.
    pub duracion_ms: i64,
    /// Suma de haversines entre trkpts consecutivos (m).
    pub distancia_m: f64,
    /// Instante del primer trkpt (UTC ms).
    pub hora_inicio_ms: i64,
    /// Instante del último trkpt (UTC ms).
    pub hora_fin_ms: i64,
    /// Huecos rellenados (deltas > 2× el intervalo nominal).
    pub huecos: usize,
    /// Ritmo nominal usado para rellenar (ms).
    pub intervalo_nominal_ms: i64,
    /// Avisos de la degradación (lista de lo ignorado + huecos rellenados).
    pub avisos: Vec<String>,
    /// 3.6: true cuando la fuente es una traza real (BD o GPX exportado)
    /// abierta en modo crudo: sin sintéticos, sin relleno de huecos.
    pub crudo: bool,
}

impl Resumen {
    /// `{"ok":true, n, ticks_entregables, duracion_ms, distancia_m,
    /// hora_inicio, hora_fin, huecos, ticks_sinteticos, cadencia_hz,
    /// intervalo_nominal_ms, avisos:[…]}`.
    ///
    /// Las claves van en el idioma del contrato (`n`, `duracion_ms`…) porque
    /// las consumen las historias siguientes y la consola de Debug, no una API
    /// pública.
    fn json(&self) -> String {
        let avisos: Vec<String> = self
            .avisos
            .iter()
            .map(|a| format!("\"{}\"", esc(a)))
            .collect();
        format!(
            "{{\"ok\":true,\"version\":\"{}\",\"n\":{},\"ticks_entregables\":{},\
             \"duracion_ms\":{},\"distancia_m\":{:.1},\"hora_inicio\":\"{}\",\
             \"hora_fin\":\"{}\",\"huecos\":{},\"ticks_sinteticos\":{},\"cadencia_hz\":{:.3},\
             \"intervalo_nominal_ms\":{},\"crudo\":{},\"avisos\":[{}]}}",
            esc(&self.version),
            self.n,
            self.entregables,
            self.duracion_ms,
            self.distancia_m,
            tiempo::iso_utc(self.hora_inicio_ms),
            tiempo::iso_utc(self.hora_fin_ms),
            self.huecos,
            self.sinteticos(),
            if self.intervalo_nominal_ms > 0 {
                1000.0 / self.intervalo_nominal_ms as f64
            } else {
                0.0
            },
            self.intervalo_nominal_ms,
            self.crudo,
            avisos.join(",")
        )
    }

    /// Ticks sintéticos de hueco (entregables menos los reales). 3.3 lo usa
    /// para dibujar los huecos sin releer el fichero.
    pub fn sinteticos(&self) -> usize {
        self.entregables.saturating_sub(self.n)
    }
}

// ---------------------------------------------------------------------------
// Escaneo streaming (una sola implementación para resumen y tanda)
// ---------------------------------------------------------------------------
/// Un `trkpt` ya validado por el escáner: lo único que ven los visitantes.
#[derive(Clone, Copy, Debug)]
struct TickLeido {
    t_abs: i64,
    lat: f64,
    lon: f64,
    /// km/h a entregar. Con `ok="0"` es 0 **explícito** (AD-3).
    kmh: f64,
    /// Precisión a entregar. Con `ok="0"` es el centinela «desconocida».
    acc: f64,
    has_fix: bool,
}

/// Lo que se pide a un consumidor del escaneo. Devolver `false` en `tick`
/// corta la lectura: la tanda ya tiene lo que le tocaba.
trait Visitante {
    fn tick(&mut self, t: TickLeido) -> bool;
    /// El fichero ya declaró su cabecera (versión y cadencia nominal). Se llama
    /// antes del primer tick, así que un visitante puede usar el ritmo nominal
    /// desde el principio.
    fn cabecera(&mut self, _cab: &Cabecera) {}
}

/// Cabecera leída del `metadata/extensions` (la única parte del fichero que no
/// es un tick y sí se necesita).
#[derive(Default, Clone, Debug)]
struct Cabecera {
    version: Option<String>,
    cadence_hz: Option<f64>,
}

/// Avisos con dedupe y cota: un fichero con miles de elementos raros no puede
/// llenar la memoria de la pantalla (ni la del teléfono).
///
/// Dos presupuestos separados: las rarezas del contrato (`push`) y los huecos
/// rellenos (`push_hueco`). El segundo sobrevive al primero — D1 exige que el
/// relleno quede listado, y con un solo presupuesto un fichero de terceros con
/// 200 rarezas se quedaba sin lista de huecos, que es justo la que evita
/// confundir lo sintetizado con lo grabado.
#[derive(Default)]
struct Avisos {
    todos: Vec<String>,
    huecos: Vec<String>,
}

impl Avisos {
    fn push(&mut self, texto: String) {
        if self.todos.len() >= MAX_AVISOS || self.todos.contains(&texto) {
            return;
        }
        self.todos.push(texto);
    }

    /// Aviso del relleno de huecos: presupuesto propio (ver `MAX_AVISOS_HUECOS`).
    fn push_hueco(&mut self, texto: String) {
        if self.huecos.len() >= MAX_AVISOS_HUECOS || self.huecos.contains(&texto) {
            return;
        }
        self.huecos.push(texto);
    }

    /// La lista que se publica: primero lo del contrato, después el relleno.
    /// El relleno va al final a propósito: es la parte que se lee cuando la
    /// traza tiene huecos, y se busca ahí.
    fn terminar(mut self) -> Vec<String> {
        self.todos.append(&mut self.huecos);
        self.todos
    }
}

/// Dónde estamos dentro del documento. Sin DOM: una pila de contextos
/// (profundidad acotada por el propio GPX) y nada más.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Ctx {
    Raiz,
    Metadata,
    MetadataExt,
    Trk,
    Trkseg,
    Trkpt,
    TrkptExt,
    Tiempo,
    /// 3.6: `<speed>` estándar del GPX (m/s), el que exporta el tracker de
    /// Navius. El contrato v1.0 usa `navius:speed@mps`; este es el de las
    /// trazas reales y sólo se lee en modo crudo.
    Velocidad,
    Ignorado,
}

/// Lo que se acumula de un `trkpt` entre su apertura y su cierre.
#[derive(Default)]
struct EnCurso {
    t_abs: Option<i64>,
    lat: Option<f64>,
    lon: Option<f64>,
    ok: Option<bool>,
    mps: Option<f64>,
    acc: Option<f64>,
}

/// Recorre el GPX en pull y valida el contrato. Devuelve la cabecera o el
/// rechazo; los ticks validados se van al visitante, uno a uno (nunca se
/// acumulan).
fn escanear<R: Read>(
    fuente: R,
    v: &mut dyn Visitante,
    avisos: &mut Avisos,
    crudo: bool,
) -> Result<Cabecera, Rechazo> {
    let mut lector = NsReader::from_reader(BufReader::with_capacity(LECTURA_BYTES, fuente));
    {
        let cfg = lector.config_mut();
        cfg.trim_text(true);
        // `<navius:fix ok="1"/>` como Start+End: una sola forma de recorrer.
        cfg.expand_empty_elements = true;
    }
    let mut buf: Vec<u8> = Vec::with_capacity(8 * 1024);
    let mut pila: Vec<Ctx> = Vec::with_capacity(8);
    let mut cab = Cabecera::default();
    let mut en_curso = EnCurso::default();
    let mut indice = 0usize;
    let mut t_prev: Option<i64> = None;
    let mut donde = String::from("el principio del fichero");

    loop {
        let (res, ev) = match lector.read_resolved_event_into(&mut buf) {
            Ok(par) => par,
            Err(e) => {
                return Err(Rechazo::nuevo(
                    format!(
                        "el XML se cortó o está mal formado en {donde} (byte {}): {e}",
                        lector.error_position()
                    ),
                    "el fichero no se puede reproducir entero; vuelve a copiarlo o expórtalo \
                     otra vez desde el diseñador",
                ))
            }
        };
        match ev {
            Event::Start(e) => {
                let nombre = e.local_name().into_inner();
                let padre = pila.last().copied();
                let ctx = if es_navius(&res, e.name()) {
                    match padre {
                        Some(Ctx::MetadataExt) => {
                            leer_navius_metadata(&e, nombre, &mut cab, avisos)?;
                            Ctx::Ignorado
                        }
                        Some(Ctx::TrkptExt) => {
                            leer_navius_trkpt(&e, nombre, indice + 1, &mut en_curso, avisos)?;
                            Ctx::Ignorado
                        }
                        _ => {
                            avisos.push(format!(
                                "elemento navius:{nombre} en un sitio que el contrato no \
                                 reconoce: se ignora"
                            ));
                            Ctx::Ignorado
                        }
                    }
                } else {
                    contexto_estandar(padre, nombre, &e, indice + 1, &mut en_curso)?
                };
                if donde.as_str() != nombre {
                    donde.clear();
                    donde.push_str(nombre);
                }
                pila.push(ctx);
            }
            Event::Text(t) => {
                if pila.last() == Some(&Ctx::Velocidad) {
                    let texto = quick_xml::escape::unescape(t.as_ref())
                        .map(|c| c.into_owned())
                        .unwrap_or_else(|_| t.as_ref().to_string());
                    if let Ok(v) = texto.trim().parse::<f64>() {
                        if v.is_finite() && v >= 0.0 {
                            en_curso.mps = Some(v);
                        }
                    }
                } else if pila.last() == Some(&Ctx::Tiempo) {
                    let crudo = t.as_ref();
                    let limpio = quick_xml::escape::unescape(crudo)
                        .map(|c| c.into_owned())
                        .unwrap_or_else(|_| crudo.to_string());
                    let Some(ms) = tiempo::desde_iso_utc(limpio.trim()) else {
                        return Err(Rechazo::nuevo(
                            format!(
                                "el <time> del trkpt {} no es un instante ISO-8601 UTC del \
                                 contrato («{}»)",
                                indice + 1,
                                limpio.trim()
                            ),
                            "el contrato sólo admite AAAAMMDDTHH:MM:SS[.mmm]Z; corrige el \
                             fichero o expórtalo de nuevo desde el diseñador",
                        ));
                    };
                    en_curso.t_abs = Some(ms);
                }
            }
            Event::End(e) => {
                let ctx = pila.pop().unwrap_or(Ctx::Ignorado);
                let nombre = e.local_name().into_inner();
                if ctx == Ctx::Trkpt && nombre == "trkpt" {
                    indice += 1;
                    // Aborto temprano: un fichero de cientos de MB no se lee
                    // entero para decir al final que no cabe en la cola. En
                    // cuanto el recuento de trkpts pasa del techo, se rechaza
                    // con el mismo mensaje que el cierre de `abrir`.
                    if indice > MAX_ENTREGABLES {
                        return Err(demasiado_grande(indice, indice, 0));
                    }
                    let t = cerrar_trkpt(indice, &en_curso, t_prev, avisos, crudo)?;
                    t_prev = Some(t.t_abs);
                    if !v.tick(t) {
                        // El visitante ya tiene lo que pedía (rango cubierto):
                        // no se sigue leyendo el fichero.
                        return Ok(cab);
                    }
                } else if ctx == Ctx::Metadata && nombre == "metadata" {
                    // La cabecera se le dice al visitante en cuanto se cierra:
                    // así la pasada de resumen ya puede contar huecos con el
                    // ritmo nominal del fichero sin una segunda pasada (D1).
                    v.cabecera(&cab);
                    // Rechazo temprano: sin versión no hay nada que reproducir
                    // y no hace falta leer 1,2 MB para decirlo. En modo crudo
                    // (3.6) la cabecera del contrato no existe: se salta.
                    if !crudo {
                        exigir_version(&cab)?;
                    }
                }
            }
            Event::Eof => break,
            _ => {}
        }
        // El buffer de eventos lo pone el llamador y quick-xml 0.42 sólo le
        // AÑADE: sin vaciarlo, crece hasta el tamaño del documento entero y la
        // memoria deja de ser plana (lo cazó la prueba de coste). Se reutiliza
        // la misma capacidad toda la lectura.
        buf.clear();
    }
    if !pila.is_empty() {
        return Err(Rechazo::nuevo(
            format!("el fichero termina sin cerrar <{donde}>"),
            "está cortado a la mitad; cópialo otra vez entero",
        ));
    }
    if !crudo {
        exigir_version(&cab)?;
    }
    Ok(cab)
}

/// Los elementos estándar del GPX que el contrato necesita. Lo que no está
/// aquí (nombre, ele, sat, hdop, magvar…) se ignora sin aviso: es GPX de
/// verdad que el contrato no lee, y avisar de todo lo estándar sería ruido.
fn contexto_estandar(
    padre: Option<Ctx>,
    nombre: &str,
    e: &BytesStart<'_>,
    indice: usize,
    en_curso: &mut EnCurso,
) -> Result<Ctx, Rechazo> {
    Ok(match (padre, nombre) {
        (None, "gpx") => Ctx::Raiz,
        (Some(Ctx::Raiz), "metadata") => Ctx::Metadata,
        (Some(Ctx::Metadata), "extensions") => Ctx::MetadataExt,
        (Some(Ctx::Raiz), "trk") => Ctx::Trk,
        (Some(Ctx::Trk), "trkseg") => Ctx::Trkseg,
        (Some(Ctx::Trkseg) | Some(Ctx::Trk), "trkpt") => {
            *en_curso = EnCurso::default();
            en_curso.lat = coordenada(e, "lat", indice, 90.0)?;
            en_curso.lon = coordenada(e, "lon", indice, 180.0)?;
            Ctx::Trkpt
        }
        (Some(Ctx::Trkpt), "time") => Ctx::Tiempo,
        // 3.6 (D4): el exportador del tracker escribe `<speed>` dentro de
        // `<extensions>`; el GPX 1.1 estándar lo pone como hijo directo del
        // trkpt. Las dos formas cuentan en modo crudo.
        (Some(Ctx::Trkpt), "speed") | (Some(Ctx::TrkptExt), "speed") => Ctx::Velocidad,
        (Some(Ctx::Trkpt), "extensions") => Ctx::TrkptExt,
        _ => Ctx::Ignorado,
    })
}

/// `lat`/`lon` de un `trkpt`: si están pero no son coordenadas, es rechazo
/// (no se puede entregar una posición inventada).
fn coordenada(
    e: &BytesStart<'_>,
    nombre: &str,
    indice: usize,
    limite: f64,
) -> Result<Option<f64>, Rechazo> {
    let Some(texto) = atributo(e, nombre) else {
        return Ok(None);
    };
    match texto.trim().parse::<f64>() {
        Ok(v) if v.is_finite() && v.abs() <= limite => Ok(Some(v)),
        _ => Err(Rechazo::nuevo(
            format!(
                "el trkpt {indice} tiene {nombre}=\"{}\", que no es una coordenada válida",
                texto.trim()
            ),
            "corrige las coordenadas o exporta de nuevo desde el diseñador",
        )),
    }
}

/// `navius:` de verdad: por namespace resuelto, y —tolerante— por prefijo
/// cuando el fichero no declara la cabecera `xmlns:navius` que debería.
fn es_navius(res: &ResolveResult, nombre: QName) -> bool {
    match res {
        ResolveResult::Bound(ns) => ns.0 == contrato::NS_NAVIUS,
        _ => nombre
            .prefix()
            .map(|p| p.into_inner() == "navius")
            .unwrap_or(false),
    }
}

/// `abrir` no puede seguir sin saber con qué versión habla (FR-17).
///
/// Si el contrato dejara de exigir `navius:sim@version` (hoy es
/// `Exigencia::Siempre`), la falta no sería rechazo: se pregunta a la tabla.
fn exigir_version(cab: &Cabecera) -> Result<(), Rechazo> {
    let obligatoria = contrato::elemento(Sitio::MetadataExtensiones, "sim")
        .and_then(|e| contrato::atributo(e, "version"))
        .map(|a| contrato::exigido_atributo(a, true))
        .unwrap_or(false);
    if cab.version.is_none() && !obligatoria {
        return Ok(());
    }
    let Some(v) = &cab.version else {
        return Err(Rechazo::nuevo(
            "el fichero no declara su versión (falta navius:sim@version)",
            "exporta de nuevo desde el diseñador: sin versión no se sabe qué contrato sigue",
        ));
    };
    match contrato::compatibilidad(v) {
        Compatibilidad::Malformada => Err(Rechazo::nuevo(
            format!("la versión del fichero («{v}») no es del contrato (MAYOR.MENOR)"),
            "exporta de nuevo desde el diseñador con una versión que se pueda leer",
        )),
        _ => Ok(()),
    }
}

/// Atributo de un elemento como texto (el primero con ese nombre local).
fn atributo(e: &BytesStart<'_>, nombre: &str) -> Option<String> {
    e.attributes().flatten().find_map(|a| {
        if a.key.local_name().into_inner() == nombre {
            a.normalized_value(XmlVersion::Implicit1_0)
                .ok()
                .map(|v| v.into_owned())
        } else {
            None
        }
    })
}

/// Lista los atributos `navius:` que la tabla del contrato no conoce en ese
/// elemento (aditivo = compatible: se ignoran y se dicen).
fn revisar_atributos(e: &BytesStart<'_>, sitio: Sitio, elemento: &str, avisos: &mut Avisos) {
    let Some(def) = contrato::elemento(sitio, elemento) else {
        return;
    };
    for a in e.attributes().flatten() {
        let (local, prefijo) = a.key.decompose();
        // Las declaraciones de namespace no son atributos del contrato.
        if prefijo.map(|p| p.into_inner() == "xmlns").unwrap_or(false) {
            continue;
        }
        let nombre = local.into_inner();
        if contrato::atributo(def, nombre).is_none() {
            avisos.push(format!(
                "atributo navius:{elemento}@{nombre} desconocido: se ignora"
            ));
        }
    }
}

/// `metadata/extensions`: la cabecera del Fichero.
fn leer_navius_metadata(
    e: &BytesStart<'_>,
    nombre: &str,
    cab: &mut Cabecera,
    avisos: &mut Avisos,
) -> Result<(), Rechazo> {
    match nombre {
        "sim" => {
            if let Some(v) = atributo(e, "version") {
                cab.version = Some(v.trim().to_string());
            }
            if let Some(c) = atributo(e, "cadence_hz") {
                match c.trim().parse::<f64>() {
                    Ok(hz) if hz.is_finite() && hz > 0.0 && hz <= 1000.0 => {
                        cab.cadence_hz = Some(hz)
                    }
                    _ => avisos.push(format!(
                        "navius:sim@cadence_hz=\"{}\" no es una cadencia válida: el relleno de \
                         huecos usará el intervalo de los time",
                        c.trim()
                    )),
                }
            }
        }
        // Conocidos y sin efecto sobre el comportamiento (1.1).
        "speed" | "start" => {}
        otro => avisos.push(format!(
            "elemento navius:{otro} desconocido en metadata: se ignora (¿de una versión mayor?)"
        )),
    }
    revisar_atributos(e, Sitio::MetadataExtensiones, nombre, avisos);
    Ok(())
}

/// `trkpt/extensions`: lo que mueve el puerto.
fn leer_navius_trkpt(
    e: &BytesStart<'_>,
    nombre: &str,
    indice: usize,
    k: &mut EnCurso,
    avisos: &mut Avisos,
) -> Result<(), Rechazo> {
    match nombre {
        "fix" => match atributo(e, "ok").as_deref().map(str::trim) {
            Some("1") | Some("true") => k.ok = Some(true),
            Some("0") | Some("false") => k.ok = Some(false),
            Some(otro) => {
                return Err(Rechazo::nuevo(
                    format!("el trkpt {indice} declara navius:fix@ok=\"{otro}\", que no es 0 ni 1"),
                    "el estado del fix es obligatorio y tiene dos valores; corrige el fichero",
                ))
            }
            None => return Err(falta_fix(indice)),
        },
        // Con `ok="0"` el contrato no pide velocidad ni precisión: si un
        // fichero ajeno las escribe, se ignoran (la velocidad del corte es 0
        // explícita) y se dice, para que el relleno no se confunda con lo
        // grabado.
        "speed" => {
            k.mps = atributo_f64(e, "mps", "navius:speed@mps", indice)?;
        }
        "acc" => {
            k.acc = atributo_f64(e, "m", "navius:acc@m", indice)?;
        }
        // Conocidos y nunca entrada de comportamiento: `sol` es de evaluación,
        // `gap` es la anotación del diseñador (el lector rellena por el `time`),
        // `hdg` tampoco mueve la superficie congelada.
        "sol" | "gap" | "hdg" => {}
        otro => avisos.push(format!(
            "elemento navius:{otro} desconocido en un trkpt: se ignora (¿de una versión mayor?)"
        )),
    }
    revisar_atributos(e, Sitio::TrkptExtensiones, nombre, avisos);
    Ok(())
}

/// Atributo numérico obligatorio-opcional: ausente = `None`, ilegible =
/// rechazo (nunca un 0 inventado: la historia lo prohíbe expresamente).
fn atributo_f64(
    e: &BytesStart,
    nombre: &str,
    etiqueta: &str,
    indice: usize,
) -> Result<Option<f64>, Rechazo> {
    let Some(texto) = atributo(e, nombre) else {
        return Ok(None);
    };
    match texto.trim().parse::<f64>() {
        Ok(v) if v.is_finite() && v >= 0.0 => Ok(Some(v)),
        _ => Err(Rechazo::nuevo(
            format!(
                "el trkpt {indice} declara {etiqueta}=\"{}\", que no es un número válido",
                texto.trim()
            ),
            "corrige el valor o expórtalo otra vez desde el diseñador",
        )),
    }
}

fn falta_fix(indice: usize) -> Rechazo {
    // La etiqueta sale de la tabla (si alguien renombra el atributo, el mensaje
    // no miente); la obligatoriedad también la dice la tabla, no este módulo.
    let etiqueta = contrato::elemento(Sitio::TrkptExtensiones, "fix")
        .and_then(|e| contrato::atributo(e, "ok").map(|a| format!("navius:{}@{}", e.nombre, a.nombre)))
        .unwrap_or_else(|| "navius:fix@ok".to_string());
    Rechazo::nuevo(
        format!("el trkpt {indice} no declara {etiqueta}"),
        "el estado del fix es obligatorio en el contrato v1.0; expórtalo de nuevo desde el diseñador",
    )
}

/// El valor que el lector ya tiene de un campo `navius:` del trkpt. Si la tabla
/// del contrato pide un campo que no está en esta lista, el lector lo declarará
/// **ausente** (rechazo con su nombre) en vez de ignorarlo en silencio: la
/// dirección del fallo es la segura.
fn valor_de(k: &EnCurso, elemento: &str, atributo: &str) -> Option<f64> {
    match (elemento, atributo) {
        ("speed", "mps") => k.mps,
        ("acc", "m") => k.acc,
        _ => None,
    }
}

/// Los campos de `trkpt/extensions` que la tabla marca como obligatorios en
/// este estado del fix y que el fichero no trae, como `navius:<el>@<at>`.
fn faltan_en_trkpt(k: &EnCurso, ok: bool) -> Vec<String> {
    let mut faltan = Vec::new();
    for e in contrato::ELEMENTOS.iter().filter(|e| e.sitio == Sitio::TrkptExtensiones) {
        for a in e.atributos {
            // `fix@ok` ya está resuelto antes de llegar aquí (es lo que fija
            // `ok`); los demás se preguntan a la tabla.
            if e.nombre == "fix" && a.nombre == "ok" {
                continue;
            }
            if contrato::exigido_atributo(a, ok) && valor_de(k, e.nombre, a.nombre).is_none() {
                faltan.push(format!("navius:{}@{}", e.nombre, a.nombre));
            }
        }
    }
    faltan
}

/// «a», «a y b», «a, b y c»: el mensaje del rechazo se lee, no se parsea.
fn enumerar(items: &[String]) -> String {
    match items {
        [] => String::new(),
        [uno] => uno.clone(),
        [a, b] => format!("{a} y {b}"),
        resto => {
            let (ultimo, previos) = resto.split_last().expect("no vacío");
            format!("{} y {ultimo}", previos.join(", "))
        }
    }
}

/// Cierra el `trkpt` en curso: valida lo obligatorio según el fix y devuelve el
/// tick que verá el puerto. Todo lo que falta se dice con el nº de trkpt.
fn cerrar_trkpt(
    indice: usize,
    k: &EnCurso,
    t_prev: Option<i64>,
    avisos: &mut Avisos,
    crudo: bool,
) -> Result<TickLeido, Rechazo> {
    let Some(t_abs) = k.t_abs else {
        return Err(Rechazo::nuevo(
            format!("el trkpt {indice} no lleva <time>"),
            "el `time` de cada trkpt ES el instante de entrega; sin él no hay nada que \
             reproducir: expórtalo de nuevo desde el diseñador",
        ));
    };
    let (Some(lat), Some(lon)) = (k.lat, k.lon) else {
        return Err(Rechazo::nuevo(
            format!("el trkpt {indice} no lleva lat/lon legibles"),
            "corrige las coordenadas o exporta de nuevo desde el diseñador",
        ));
    };
    // El estado del fix no se supone: lo declara el fichero y la tabla del
    // contrato dice si es obligatorio. Si la tabla dejara de exigirlo (no es el
    // caso en v1.0), un trkpt sin `navius:fix` se entrega como corte (`ok=0`):
    // no se inventa un fix válido.
    let ok = match k.ok {
        Some(ok) => ok,
        None if crudo => {
            // 3.6 (D4): una traza real no lleva `navius:fix`; se declara fix
            // válido y se dice una vez (el aviso se deduplica por texto).
            avisos.push(
                "traza real sin navius:fix: se declara fix válido en todos los \
                 puntos (una grabación se hizo conduciendo)"
                    .to_string(),
            );
            true
        }
        None if contrato::elemento(Sitio::TrkptExtensiones, "fix")
            .map(|e| contrato::exigido(e, true))
            .unwrap_or(false) =>
        {
            return Err(falta_fix(indice));
        }
        None => false,
    };
    // §1.2: orden estricto y monótono. Un `time` repetido (o hacia atrás) es
    // rechazo: la cola del feed ordenaría por su cuenta y la traza mentiría.
    if let Some(p) = t_prev {
        if t_abs <= p {
            return Err(Rechazo::nuevo(
                format!(
                    "el time del trkpt {indice} ({}) no es posterior al del trkpt {} ({}): el \
                     contrato exige orden estricto",
                    tiempo::iso_utc(t_abs),
                    indice - 1,
                    tiempo::iso_utc(p)
                ),
                "el fichero está desordenado o repite instantes; expórtalo de nuevo desde el \
                 diseñador",
            ));
        }
    }
    let (kmh, acc) = if ok {
        // Qué es obligatorio con fix lo dice la **tabla del contrato**
        // (`rd_core::contrato`), no una lista escrita aquí: subir la versión o
        // cambiar una `Exigencia` en `core/src/contrato` cambia lo que el lector
        // rechaza, sin tocar este fichero.
        let faltan = if crudo { Vec::new() } else { faltan_en_trkpt(k, ok) };
        if !faltan.is_empty() {
            return Err(Rechazo::nuevo(
                format!(
                    "el trkpt {indice} tiene fix válido (ok=\"1\") pero le falta {}",
                    enumerar(&faltan)
                ),
                "con fix son obligatorias; corrige el fichero o expórtalo de nuevo desde el \
                 diseñador",
            ));
        }
        if crudo && k.mps.is_none() {
            // D4: un GPX de otro origen sin `<speed>` sale con 0 km/h
            // declarado (no se inventa velocidad).
            avisos.push(
                "velocidad no grabada en la traza: se declara 0 km/h en los puntos \
                 sin <speed>"
                    .to_string(),
            );
        }
        let mps = k.mps.unwrap_or(0.0);
        let a = match (k.acc, crudo) {
            // 3.6 (D2): lo que la traza no grabó se declara con la constante
            // y el aviso lo dice en el cartón. Dedupe por texto: una vez.
            (None, true) => {
                avisos.push(format!(
                    "precisión no grabada en la traza: se declara {ACC_DECLARADO_M} m en \
                     todos los ticks"
                ));
                ACC_DECLARADO_M
            }
            (_, _) => k.acc.unwrap_or(0.0),
        };
        (mps * 3.6, a)
    } else {
        // Con ok="0": coordenada leída, velocidad 0 explícita y sin fix (AD-3).
        // Si el fichero (de terceros) trae velocidad o precisión, se ignoran y
        // se dice: el corte no se disfraza con lo que el diseñador no escribe.
        if k.mps.is_some() || k.acc.is_some() {
            avisos.push(
                "trkpts con navius:fix ok=\"0\" que declaran navius:speed/navius:acc: se \
                 ignoran (en un corte la velocidad entregada es 0 explícita y no hay precisión)"
                    .to_string(),
            );
        }
        (0.0, -1.0)
    };
    Ok(TickLeido {
        t_abs,
        lat,
        lon,
        kmh,
        acc,
        has_fix: ok,
    })
}

// ---------------------------------------------------------------------------
// Relleno de huecos (D1 del 25/11): `ok=0` sintéticos al ritmo nominal
// ---------------------------------------------------------------------------
/// Hueco = delta de `time` por encima de 2× el intervalo nominal.
fn es_hueco(delta_ms: i64, nominal_ms: i64) -> bool {
    nominal_ms > 0 && delta_ms > 2 * nominal_ms
}

/// Los sintéticos que caben entre dos trkpts: empiezan un nominal después del
/// anterior y dejan al siguiente real su propio hueco. Devuelve
/// `(instante del primero, cuántos)`. Un hueco no se «recupera»: si el fichero
/// dice que pasaron 10 s, la cola espera 10 s y en medio se declaran 9 sin-fix.
///
/// La cuenta es **aritmética**, no un bucle nominal a nominal: dos trkpts
/// separados un año con `cadence_hz=1000` son ~31.000 millones de vueltas, y
/// eso corre en el hilo de QML antes de que nadie pueda rechazar nada. Con la
/// división el coste es constante y el resultado, el mismo (el tope de ticks de
/// la tanda lo pone `MAX_ENTREGABLES`, que se evalúa antes de construirla).
fn relleno(t_prev: i64, t_next: i64, nominal_ms: i64) -> (i64, usize) {
    if nominal_ms <= 0 || t_next <= t_prev {
        return (t_prev, 0);
    }
    let delta = t_next - t_prev; // positivo: `t_next > t_prev` (orden estricto)
    if delta <= nominal_ms {
        return (t_prev + nominal_ms, 0);
    }
    // `t = t_prev + k*nominal` con `k >= 1` y `t + nominal <= t_next`
    // ⇒ k <= (delta - nominal) / nominal.
    let n = usize::try_from((delta - nominal_ms) / nominal_ms).unwrap_or(usize::MAX);
    (t_prev + nominal_ms, n)
}

/// El rechazo por pasarse del techo de la cola, con los números en la mano.
/// Lo comparten el escaneo (aborta en cuanto lo sabe) y el cierre de `abrir`
/// (cuando el exceso lo ponen los huecos rellenos).
fn demasiado_grande(total: usize, n: usize, sinteticos: usize) -> Rechazo {
    Rechazo::nuevo(
        format!(
            "el fichero pide {total} ticks ({n} trkpts y {sinteticos} de relleno) y la cola \
             admite {MAX_ENTREGABLES}"
        ),
        "reproduce un tramo más corto; la entrega por trozos llega con los controles locales",
    )
}

// ---------------------------------------------------------------------------
// Cuenta de huecos (la comparten la pasada de resumen y la de huecos)
// ---------------------------------------------------------------------------
/// Cuenta los huecos de la traza y los `ok=0` sintéticos que los rellenan.
/// Con `nominal_ms == 0` no cuenta nada: el ritmo aún no se conoce.
#[derive(Default)]
struct CuentaHuecos {
    nominal_ms: i64,
    /// 3.6 (D5): en crudo se CUENTAN los saltos (el cartón los dice) pero no
    /// se suma ningún sintético.
    crudo: bool,
    indice: usize,
    t_prev: Option<i64>,
    huecos: usize,
    sinteticos: usize,
    /// `(trkpt anterior, t anterior, t siguiente, sintéticos)`, acotado: un
    /// fichero con miles de huecos no puede llenar la lista de avisos.
    detalle: Vec<(usize, i64, i64, usize)>,
}

impl CuentaHuecos {
    fn con_nominal(nominal_ms: i64) -> Self {
        CuentaHuecos {
            nominal_ms,
            ..Default::default()
        }
    }

    fn con_nominal_crudo(nominal_ms: i64) -> Self {
        CuentaHuecos {
            nominal_ms,
            crudo: true,
            ..Default::default()
        }
    }

    fn observar(&mut self, t_abs: i64) {
        self.indice += 1;
        if let Some(p) = self.t_prev {
            if es_hueco(t_abs - p, self.nominal_ms) {
                let (_, n) = if self.crudo {
                    (p, 0)
                } else {
                    relleno(p, t_abs, self.nominal_ms)
                };
                self.huecos += 1;
                self.sinteticos = self.sinteticos.saturating_add(n);
                if self.detalle.len() < MAX_HUECOS_LISTADOS {
                    self.detalle.push((self.indice, p, t_abs, n));
                }
            }
        }
        self.t_prev = Some(t_abs);
    }
}

// ---------------------------------------------------------------------------
// Pasada 1: resumen (contadores y agregados, sin guardar ticks)
// ---------------------------------------------------------------------------
#[derive(Default)]
struct ResumenV {
    n: usize,
    primero: Option<i64>,
    ultimo: Option<i64>,
    lat_prev: f64,
    lon_prev: f64,
    distancia_m: f64,
    huecos: CuentaHuecos,
    /// Algún tick se contó **sin** ritmo nominal conocido (la cabecera llegó
    /// después del `<trk>`, que la XSD no permite pero un fichero de terceros
    /// puede traer). Entonces el conteo de huecos de esta pasada no vale y
    /// hace falta la pasada de huecos: si no, la entrega sale truncada sin
    /// aviso (la cuenta diría 0 huecos y 0 sintéticos).
    huecos_sin_ritmo: bool,
    /// Histograma de deltas en buckets de 10 ms (el jitter del `time` hace que
    /// dos deltas nunca coincidan al milisegundo: sin bucket no hay modal).
    /// Cada entrada es `(bucket, cuántos, suma de los deltas)`.
    intervalos: Vec<(i64, u32, i64)>,
}

impl ResumenV {
    fn anotar_delta(&mut self, delta: i64) {
        if delta <= 0 {
            return;
        }
        // Bucket de 10 ms: con cadencia 1 Hz y jitter del ±5 % los deltas
        // caen en 4-5 buckets vecinos y la moda sale sola.
        let bucket = ((delta + 5) / 10) * 10;
        if let Some(e) = self.intervalos.iter_mut().find(|(b, _, _)| *b == bucket) {
            e.1 += 1;
            e.2 += delta;
            return;
        }
        if self.intervalos.len() < MAX_INTERVALOS {
            self.intervalos.push((bucket, 1, delta));
        }
    }

    /// Intervalo modal observado, medido como la media de los deltas que caen
    /// en el bucket más poblado (el bucket sólo redondea a 10 ms; la media
    /// devuelve el ritmo real del fichero). `None` si no hubo dos ticks que
    /// comparar.
    fn moda(&self) -> Option<i64> {
        self.intervalos
            .iter()
            .max_by_key(|(b, n, _)| (*n, std::cmp::Reverse(*b)))
            .map(|(_, n, suma)| (suma / i64::from(*n)).max(1))
    }
}

impl Visitante for ResumenV {
    fn cabecera(&mut self, cab: &Cabecera) {
        // D1: la cadencia declarada en los metadatos manda para el relleno.
        self.huecos.nominal_ms = cab
            .cadence_hz
            .map(|hz| ((1000.0 / hz).round() as i64).max(1))
            .unwrap_or(0);
    }

    fn tick(&mut self, t: TickLeido) -> bool {
        if self.huecos.nominal_ms == 0 {
            self.huecos_sin_ritmo = true;
        }
        if let Some(p) = self.ultimo {
            self.anotar_delta(t.t_abs - p);
            self.distancia_m += haversine_m(self.lat_prev, self.lon_prev, t.lat, t.lon);
        } else {
            self.primero = Some(t.t_abs);
        }
        self.ultimo = Some(t.t_abs);
        self.lat_prev = t.lat;
        self.lon_prev = t.lon;
        self.n += 1;
        self.huecos.observar(t.t_abs);
        true
    }
}

/// Distancia entre dos coordenadas (idéntica a `modelo::trayecto::haversine_m`
/// del core: el resumen tiene que decir lo mismo que dice el diseñador).
fn haversine_m(lat1: f64, lon1: f64, lat2: f64, lon2: f64) -> f64 {
    let d2r = std::f64::consts::PI / 180.0;
    let dlat = (lat2 - lat1) * d2r;
    let dlon = (lon2 - lon1) * d2r;
    let av = (dlat / 2.0).sin().powi(2)
        + (lat1 * d2r).cos() * (lat2 * d2r).cos() * (dlon / 2.0).sin().powi(2);
    RADIO_TIERRA_M * 2.0 * av.sqrt().atan2((1.0 - av).max(0.0).sqrt())
}

// ---------------------------------------------------------------------------
// Pasada 2: huecos, cuando el ritmo nominal hay que deducirlo de los `time`
// ---------------------------------------------------------------------------
struct HuecosV {
    huecos: CuentaHuecos,
}

impl Visitante for HuecosV {
    fn tick(&mut self, t: TickLeido) -> bool {
        self.huecos.observar(t.t_abs);
        true
    }
}

// ---------------------------------------------------------------------------
// Pasada de tanda: el JSON que come `SimGpsFeed`
// ---------------------------------------------------------------------------
struct TandaV {
    nominal_ms: i64,
    /// 3.6: en crudo los huecos NO se rellenan (D5): el feed espera el
    /// siguiente `t_ms` real, que es lo que pasó de verdad.
    crudo: bool,
    desde: usize,
    hasta: usize,
    /// Contador de la secuencia ENTREGADA (reales + sintéticos), que es sobre
    /// la que se indexa `desde`/`hasta`.
    entregados: usize,
    t0: Option<i64>,
    previo: Option<(i64, f64, f64)>,
    salida: String,
    primero: bool,
}

impl TandaV {
    fn nuevo(nominal_ms: i64, desde: usize, hasta: usize, crudo: bool) -> Self {
        TandaV {
            nominal_ms,
            crudo,
            desde,
            hasta,
            entregados: 0,
            t0: None,
            previo: None,
            salida: String::with_capacity(64 + 96 * hasta.saturating_sub(desde)),
            primero: true,
        }
    }

    /// Un tick a la tanda si le toca el turno. Devuelve `false` cuando el
    /// rango pedido ya está completo (deja de leer el fichero).
    fn entregar(&mut self, t_abs: i64, lat: f64, lon: f64, kmh: f64, acc: f64, fix: bool) -> bool {
        let i = self.entregados;
        self.entregados += 1;
        if i < self.desde {
            return true;
        }
        if i >= self.hasta {
            return false;
        }
        // El ancla del feed es el primer tick, no la hora del teléfono (AD-4).
        let t0 = *self.t0.get_or_insert(t_abs);
        let t_ms = t_abs - t0;
        if !self.primero {
            self.salida.push(',');
        }
        self.primero = false;
        self.salida.push_str(&format!(
            "{{\"t_ms\":{t_ms},\"lat\":{lat:.9},\"lon\":{lon:.9},\"kmh\":{kmh:.3},\
             \"acc\":{acc:.2},\"has_fix\":{fix}}}"
        ));
        true
    }
}

impl Visitante for TandaV {
    fn tick(&mut self, t: TickLeido) -> bool {
        // El hueco se declara antes del tick real que lo cierra: la última
        // coordenada conocida, velocidad 0 y sin fix.
        if let Some((tp, lat_p, lon_p)) = self.previo {
            if !self.crudo && es_hueco(t.t_abs - tp, self.nominal_ms) {
                let (inicio, n) = relleno(tp, t.t_abs, self.nominal_ms);
                for k in 0..n {
                    let ts = inicio + (k as i64) * self.nominal_ms;
                    if !self.entregar(ts, lat_p, lon_p, 0.0, -1.0, false) {
                        return false;
                    }
                }
            }
        }
        self.previo = Some((t.t_abs, t.lat, t.lon));
        self.entregar(t.t_abs, t.lat, t.lon, t.kmh, t.acc, t.has_fix)
    }
}

// ---------------------------------------------------------------------------
// Cara pública (Rust puro, testeable sin Qt)
// ---------------------------------------------------------------------------
/// Abre el Fichero y devuelve el fichero listo para releer más el resumen.
///
/// Un fallo de apertura o de contrato sale como [`Rechazo`]: nunca un pánico y
/// nunca un `File` a medias.
pub fn abrir_fichero(ruta: &str) -> Result<(File, Resumen), Rechazo> {
    abrir_fichero_con(ruta, false)
}

/// 3.6: abre en modo crudo (D1/D4): sin sintéticos, sin exigir la cabecera
/// del contrato, y declarando lo que la traza real no graba (D2).
#[allow(dead_code)]  // lo usan los tests de reproducción cruda
pub fn abrir_fichero_crudo(ruta: &str) -> Result<(File, Resumen), Rechazo> {
    abrir_fichero_con(ruta, true)
}

fn abrir_fichero_con(ruta: &str, crudo: bool) -> Result<(File, Resumen), Rechazo> {
    let limpia = normalizar_ruta(ruta);
    let fichero = File::open(&limpia).map_err(|e| {
        Rechazo::nuevo(
            format!("no se pudo abrir «{limpia}»: {e}"),
            "comprueba que la ruta existe, que es un fichero y que Navius puede leerla",
        )
    })?;
    // El tiempo de lectura tiene que estar acotado ANTES de leer nada: un
    // fichero de cientos de MB se escaneaba entero (y a veces dos veces) para
    // rechazarlo al final. La memoria era plana, pero el tiempo no.
    let bytes = fichero.metadata().map(|m| m.len()).map_err(|e| {
        Rechazo::nuevo(
            format!("no se pudo mirar el tamaño de «{limpia}»: {e}"),
            "comprueba que es un fichero normal y que Navius puede leerlo",
        )
    })?;
    if bytes > MAX_BYTES_FICHERO {
        return Err(Rechazo::nuevo(
            format!(
                "el fichero ocupa {:.1} MB y el lector admite hasta {} MB",
                bytes as f64 / (1024.0 * 1024.0),
                MAX_BYTES_FICHERO / (1024 * 1024)
            ),
            "reproduce un tramo más corto: expórtalo en varios Ficheros desde el diseñador",
        ));
    }
    let mut avisos = Avisos::default();
    let mut fichero = fichero;
    // Cada pasada empieza en el byte 0: el `File` guarda la posición y una
    // pasada que se dejó el cursor al final haría que la siguiente viera un
    // fichero vacío (y lo rechazara por «sin versión», que es mentira).
    let rebobinar = |f: &mut File| -> Result<(), Rechazo> {
        f.seek(SeekFrom::Start(0)).map(|_| ()).map_err(|e| {
            Rechazo::nuevo(
                format!("no se pudo releer el fichero: {e}"),
                "vuelve a abrirlo (el fichero pudo moverse o desmontarse)",
            )
        })
    };

    // Pasada 1: resumen y cabecera.
    rebobinar(&mut fichero)?;
    let mut v1 = ResumenV::default();
    let cab = escanear(&fichero, &mut v1, &mut avisos, crudo)?;
    let Some(primero) = v1.primero else {
        return Err(Rechazo::nuevo(
            "el fichero no tiene ningún punto",
            "un Fichero de simulación sin trkpts no reproduce nada; revisa la exportación",
        ));
    };
    let version = cab.version.clone().unwrap_or_default();
    match contrato::compatibilidad(&version) {
        Compatibilidad::Mayor { major, minor } => avisos.push(format!(
            "el fichero declara la versión {major}.{minor} y este Navius lee la {}: \
             incompatibilidad parcial, se reproduce lo entendido",
            contrato::VERSION_SOPORTADA
        )),
        Compatibilidad::Anterior { major, minor } => avisos.push(format!(
            "el fichero es de una versión anterior ({major}.{minor}): se intenta reproducir con \
             lo conocido de la {}",
            contrato::VERSION_SOPORTADA
        )),
        _ => {}
    }

    // Ritmo nominal del relleno (D1): el declarado en los metadatos manda; si
    // no está, el intervalo modal de los `time`.
    let (nominal_ms, de_metadatos) = match cab.cadence_hz {
        Some(hz) => (((1000.0 / hz).round() as i64).max(1), true),
        None => (v1.moda().unwrap_or(INTERVALO_POR_DEFECTO_MS).max(1), false),
    };
    if !de_metadatos && v1.n > 1 {
        avisos.push(format!(
            "el fichero no declara cadence_hz: el ritmo nominal se deduce de los time \
             ({nominal_ms} ms)"
        ));
    }

    // Los huecos: si el fichero declara su cadencia **y la cabecera llegó antes
    // del primer trkpt**, ya se contaron en la pasada 1 (el ritmo nominal se
    // conoce antes de mirar ningún `time`). Si la cabecera llegó tarde
    // (`<metadata>` detrás del `<trk>`, que la XSD no permite pero un fichero
    // de terceros puede traer) o hay que deducir el ritmo del intervalo modal,
    // hace falta la segunda pasada: si no, el conteo diría 0 huecos y la
    // entrega saldría truncada sin aviso.
    let cuenta = if de_metadatos && !v1.huecos_sin_ritmo {
        v1.huecos
    } else {
        rebobinar(&mut fichero)?;
        let mut v2 = HuecosV {
            huecos: if crudo {
                CuentaHuecos::con_nominal_crudo(nominal_ms)
            } else {
                CuentaHuecos::con_nominal(nominal_ms)
            },
        };
        escanear(&fichero, &mut v2, &mut avisos, crudo)?;
        v2.huecos
    };
    let entregables = v1.n.saturating_add(cuenta.sinteticos);
    if entregables > MAX_ENTREGABLES {
        return Err(demasiado_grande(entregables, v1.n, cuenta.sinteticos));
    }
    for (indice, tp, ts, n) in &cuenta.detalle {
        if crudo {
            // D5: en crudo el hueco NO se rellena; se cuenta y se dice.
            avisos.push_hueco(format!(
                "salto sin rellenar entre el trkpt {} ({}) y el {} ({}): la traza real se \
                 perdió ahí {} ms (modo crudo: no se inventa nada)",
                indice - 1,
                tiempo::iso_utc(*tp),
                indice,
                tiempo::iso_utc(*ts),
                ts - tp
            ));
        } else {
            avisos.push_hueco(format!(
                "hueco relleno entre el trkpt {} ({}) y el {} ({}): {n} ticks ok=0 sintéticos \
                 al ritmo nominal de {nominal_ms} ms",
                indice - 1,
                tiempo::iso_utc(*tp),
                indice,
                tiempo::iso_utc(*ts)
            ));
        }
    }
    if cuenta.huecos > MAX_HUECOS_LISTADOS {
        avisos.push_hueco(format!(
            "y {} huecos más rellenados ({} en total, {} ticks sintéticos)",
            cuenta.huecos - MAX_HUECOS_LISTADOS,
            cuenta.huecos,
            cuenta.sinteticos
        ));
    }

    let ultimo = v1.ultimo.unwrap_or(primero);
    Ok((
        fichero,
        Resumen {
            version,
            n: v1.n,
            entregables,
            bytes,
            duracion_ms: ultimo - primero,
            distancia_m: v1.distancia_m,
            hora_inicio_ms: primero,
            hora_fin_ms: ultimo,
            huecos: cuenta.huecos,
            intervalo_nominal_ms: nominal_ms,
            avisos: avisos.terminar(),
            crudo,
        },
    ))
}

// ---------------------------------------------------------------------------
// 3.6 (D3): la traza real vive en `gps_tracks.db` (la graba el NavTracker).
// Se lee con rusqlite (ya en el árbol) y se sirve re-consultando: la memoria
// del Reproductor no depende del tamaño de la traza, igual que con el GPX.
// ---------------------------------------------------------------------------

/// Una traza de la BD ya contada y validada, lista para abrir.
pub struct BdTraza {
    pub track_id: String,
    #[allow(dead_code)]  // nombre de la traza; lo leen consumidores del BD
    pub nombre: String,
    pub n: usize,
}

/// Lista las trazas grabadas, más recientes primero. `[{"id":…,"nombre":…,/// "fecha":…,"puntos":…}]` o `[]`.
pub fn tracks_json() -> String {
    let Ok(conn) = Connection::open(crate::nav_tracker::tracks_db()) else {
        return String::from("[]");
    };
    let Ok(mut stmt) = conn.prepare(
        "SELECT t.id, t.name, t.date_ts, t.point_count FROM tracks t \
         ORDER BY t.date_ts DESC",
    ) else {
        return String::from("[]");
    };
    let mut salida = String::from("[");
    let mut primero = true;
    if let Ok(rows) = stmt.query_map([], |r| Ok((
        r.get::<_, String>(0)?,
        r.get::<_, String>(1)?,
        r.get::<_, i64>(2)?,
        r.get::<_, i64>(3)?,
    ))) {
        for (id, nombre, date_ts, puntos) in rows.flatten() {
            if !primero {
                salida.push(',');
            }
            primero = false;
            salida.push_str(&format!(
                "{{\"id\":\"{}\",\"nombre\":\"{}\",\"fecha\":\"{}\",\"puntos\":{}}}",
                esc(&id),
                esc(&nombre),
                tiempo::iso_utc(date_ts.saturating_mul(1000)),
                puntos.max(0)
            ));
        }
    }
    salida.push(']');
    salida
}

/// Abre una traza de la BD y devuelve su resumen (el mismo JSON que el del
/// fichero, con `crudo:true` y los avisos de lo declarado).
pub fn abrir_bd(track_id: &str) -> Result<(BdTraza, Resumen), Rechazo> {
    abrir_bd_en(crate::nav_tracker::tracks_db(), track_id)
}

/// Variante con ruta: la usan las pruebas con una BD temporal.
pub fn abrir_bd_en(ruta_db: &str, track_id: &str) -> Result<(BdTraza, Resumen), Rechazo> {
    let conn = Connection::open(ruta_db).map_err(|e| {
        Rechazo::nuevo(
            format!("no se pudo abrir la BD de trazas: {e}"),
            "graba una traza primero: la BD se crea al empezar a grabar",
        )
    })?;
    let (nombre, n): (String, i64) = conn
        .query_row(
            "SELECT name, point_count FROM tracks WHERE id=?1",
            params![track_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .map_err(|_| {
            Rechazo::nuevo(
                format!("la traza «{track_id}» no está en la BD"),
                "mira el listado con `trazas` y usa uno de esos ids",
            )
        })?;
    let n = n.max(0) as usize;
    if n == 0 {
        return Err(Rechazo::nuevo(
            format!("la traza «{nombre}» no tiene puntos"),
            "graba una traza con movimiento: una grabación vacía no se reproduce",
        ));
    }
    if n > MAX_ENTREGABLES {
        return Err(demasiado_grande(n, n, 0));
    }

    // Pasada 1: agregados (la misma cuenta que el GPX: n, primero, último,
    // distancia y ritmo nominal por moda de los deltas).
    let mut v1 = ResumenV::default();
    let mut stmt = conn
        .prepare(
            "SELECT lat, lon, spd_kmh, ts FROM track_points WHERE track_id=?1 ORDER BY seq",
        )
        .map_err(|e| {
            Rechazo::nuevo(
                format!("no se pudieron leer los puntos de la traza: {e}"),
                "la BD puede estar dañada; graba una traza nueva",
            )
        })?;
    let filas = stmt
        .query_map(params![track_id], |r| Ok((
            r.get::<_, f64>(0)?,
            r.get::<_, f64>(1)?,
            r.get::<_, f64>(2)?,
            r.get::<_, i64>(3)?,
        )))
        .map_err(|e| {
            Rechazo::nuevo(
                format!("no se pudieron leer los puntos de la traza: {e}"),
                "la BD puede estar dañada; graba una traza nueva",
            )
        })?;
    let mut avisos = Avisos::default();
    for (lat, lon, spd_kmh, ts) in filas.flatten() {
        v1.tick(TickLeido {
            t_abs: ts,
            lat,
            lon,
            // La velocidad grabada es la que se entrega (D3): la traza real
            // la trajo el GPS, no la cinemática del diseñador.
            kmh: spd_kmh,
            // D2: la BD no graba precisión; se declara y se dice.
            acc: ACC_DECLARADO_M,
            // Una grabación se hizo conduciendo: el tracker sólo guarda
            // puntos con fix. Se declara (D4) y el aviso lo dice una vez.
            has_fix: true,
        });
    }
    avisos.push(format!(
        "traza real «{}»: {} puntos de la BD del tracker",
        nombre, n
    ));
    avisos.push(format!(
        "precisión no grabada en la traza: se declara {ACC_DECLARADO_M} m en todos los ticks"
    ));
    avisos.push(
        "traza real sin navius:fix: se declara fix válido en todos los puntos \
         (una grabación se hizo conduciendo)"
            .to_string(),
    );

    let nominal_ms = v1.moda().unwrap_or(INTERVALO_POR_DEFECTO_MS).max(1);
    // Pasada 2: los saltos se CUENTAN, no se rellenan (D5).
    let mut cuenta = CuentaHuecos::con_nominal_crudo(nominal_ms);
    let mut stmt2 = conn
        .prepare("SELECT ts FROM track_points WHERE track_id=?1 ORDER BY seq")
        .map_err(|e| {
            Rechazo::nuevo(
                format!("no se pudieron releer los instantes de la traza: {e}"),
                "la BD puede estar dañada; graba una traza nueva",
            )
        })?;
    let ts_filas = stmt2
        .query_map(params![track_id], |r| r.get::<_, i64>(0))
        .map_err(|e| {
            Rechazo::nuevo(
                format!("no se pudieron releer los instantes de la traza: {e}"),
                "la BD puede estar dañada; graba una traza nueva",
            )
        })?;
    for ts in ts_filas.flatten() {
        cuenta.observar(ts);
    }
    for (indice, tp, ts, _) in &cuenta.detalle {
        avisos.push_hueco(format!(
            "salto sin rellenar entre el punto {} y el {} ({}): la traza real se \
             perdió ahí {} ms (modo crudo: no se inventa nada)",
            indice - 1,
            indice,
            tiempo::iso_utc(*ts),
            ts - tp
        ));
    }
    if cuenta.huecos > MAX_HUECOS_LISTADOS {
        avisos.push_hueco(format!(
            "y {} saltos más sin rellenar ({} en total)",
            cuenta.huecos - MAX_HUECOS_LISTADOS,
            cuenta.huecos
        ));
    }

    let primero = v1.primero.unwrap_or(0);
    let ultimo = v1.ultimo.unwrap_or(primero);
    Ok((
        BdTraza {
            track_id: track_id.to_string(),
            nombre: nombre.clone(),
            n,
        },
        Resumen {
            version: String::from("traza-real"),
            n,
            // En crudo no hay sintéticos: entregables == reales (D5).
            entregables: n,
            bytes: 0,
            duracion_ms: ultimo - primero,
            distancia_m: v1.distancia_m,
            hora_inicio_ms: primero,
            hora_fin_ms: ultimo,
            huecos: cuenta.huecos,
            intervalo_nominal_ms: nominal_ms,
            avisos: avisos.terminar(),
            crudo: true,
        },
    ))
}

/// La tanda `[desde, hasta)` de una traza de la BD, en el JSON del feed.
/// `t_ms` es relativo al primer punto de la tanda, igual que en el GPX (el
/// feed ancla al primer tick que recibe).
pub fn tanda_bd(conn: &Connection, track_id: &str, desde: usize, hasta: usize) -> Result<String, Rechazo> {
    let mut stmt = conn
        .prepare(
            "SELECT lat, lon, spd_kmh, ts FROM track_points WHERE track_id=?1 \
             ORDER BY seq LIMIT ?2 OFFSET ?3",
        )
        .map_err(|e| {
            Rechazo::nuevo(
                format!("no se pudo preparar la lectura de la traza: {e}"),
                "vuelve a abrirla",
            )
        })?;
    let filas = stmt
        .query_map(params![track_id, (hasta - desde) as i64, desde as i64], |r| Ok((
            r.get::<_, f64>(0)?,
            r.get::<_, f64>(1)?,
            r.get::<_, f64>(2)?,
            r.get::<_, i64>(3)?,
        )))
        .map_err(|e| {
            Rechazo::nuevo(
                format!("no se pudieron leer los puntos de la traza: {e}"),
                "vuelve a abrirla",
            )
        })?;
    let mut salida = String::from("[");
    let mut t0: Option<i64> = None;
    let mut primero = true;
    for (lat, lon, spd_kmh, ts) in filas.flatten() {
        let ancla = *t0.get_or_insert(ts);
        if !primero {
            salida.push(',');
        }
        primero = false;
        salida.push_str(&format!(
            "{{\"t_ms\":{},\"lat\":{lat:.9},\"lon\":{lon:.9},\"kmh\":{spd_kmh:.3},\
             \"acc\":{:.2},\"has_fix\":true}}",
            ts - ancla,
            ACC_DECLARADO_M
        ));
    }
    salida.push(']');
    Ok(salida)
}

/// La tanda `[desde, hasta)` de la secuencia entregada (reales + sintéticos),
/// como el JSON que come `SimGpsFeed::cargar_ticks`/`encolar_tanda`.
///
/// Vuelve a leer el fichero desde el principio en lugar de guardar los ticks:
/// la memoria no depende del tamaño del fichero (FR-26/27). Los `t_ms` son
/// relativos al primer tick **de esta tanda**, que es el ancla que el feed
/// fija al cargarla.
pub fn tanda(
    fichero: &mut File,
    resumen: &Resumen,
    desde: usize,
    hasta: usize,
) -> Result<String, Rechazo> {
    // El contenido pudo cambiar entre `abrir` y la tanda (el diseñador
    // reescribe el fichero, el usuario lo sustituye). Si el tamaño no es el
    // mismo, la tanda que saldría no es la del resumen: se rechaza en vez de
    // entregar un tramo corto como si fuera el rango pedido.
    let bytes_ahora = fichero.metadata().map(|m| m.len()).map_err(|e| {
        Rechazo::nuevo(
            format!("no se pudo releer el fichero: {e}"),
            "vuelve a abrirlo (el fichero pudo moverse o desmontarse)",
        )
    })?;
    if bytes_ahora != resumen.bytes {
        return Err(Rechazo::nuevo(
            format!(
                "el fichero cambió desde que se abrió ({} bytes entonces, {bytes_ahora} ahora)",
                resumen.bytes
            ),
            "vuelve a abrirlo para que el resumen y la tanda hablen del mismo contenido",
        ));
    }
    fichero.seek(SeekFrom::Start(0)).map_err(|e| {
        Rechazo::nuevo(
            format!("no se pudo releer el fichero: {e}"),
            "vuelve a abrirlo (el fichero pudo moverse o desmontarse)",
        )
    })?;
    let hasta = hasta.min(resumen.entregables);
    let mut v = TandaV::nuevo(resumen.intervalo_nominal_ms, desde, hasta, resumen.crudo);
    // Los avisos de esta pasada son los mismos que ya dio `abrir`: se desechan.
    let mut avisos = Avisos::default();
    escanear(&mut *fichero, &mut v, &mut avisos, resumen.crudo)?;
    // Y si el recuento no llega al final pedido, el fichero cambió de contenido
    // sin cambiar de tamaño (mismo byte count, otra traza): tampoco se entrega.
    if hasta > desde && v.entregados < hasta {
        return Err(Rechazo::nuevo(
            format!(
                "la tanda pedida termina en el tick {hasta} y el fichero sólo tiene {} \
                 entregables: cambió desde que se abrió",
                v.entregados
            ),
            "vuelve a abrirlo para que el resumen y la tanda hablen del mismo contenido",
        ));
    }
    let mut salida = String::with_capacity(v.salida.len() + 2);
    salida.push('[');
    salida.push_str(&v.salida);
    salida.push(']');
    Ok(salida)
}

/// Acepta la ruta tal cual y también `file://` (lo que da un selector de
/// ficheros de QML, que la entrega percent-encoded).
///
/// La decodificación se aplica **sólo** a una URL `file://`: una ruta literal
/// puede llevar `%20` de verdad en el nombre y decodificarla abriría otro
/// fichero (o ninguno) donde la ruta existe. Sólo se deshacen el espacio y el
/// `%` (los imprescindibles); el resto de escapes se dejan como están y el
/// `open` dirá que no, en vez de adivinar.
fn normalizar_ruta(ruta: &str) -> String {
    let r = ruta.trim();
    match r.strip_prefix("file://") {
        Some(resto) => {
            // `file:///ruta` (autoridad vacía) es la forma que da QML: la barra
            // inicial de la ruta se conserva. `file://host/ruta` no es de este
            // contrato y se deja tal cual (el `open` lo dirá).
            resto.replace("%20", " ").replace("%25", "%")
        }
        None => r.to_string(),
    }
}

// ---------------------------------------------------------------------------
// Objeto publicado a QML
// ---------------------------------------------------------------------------
/// Superficie mínima para QML: abrir, pedir la tanda y cerrar. **No** expone
/// ninguna `pos_*`: el Reproductor no es un adaptador del puerto, es la fuente
/// de la cola del `SimGpsFeed` (AD-8). Tampoco tiene temporizadores: con la
/// puerta de depuración apagada ni se instancia (`Main.qml`).
#[derive(QObject, Default)]
pub struct GpsReproductor {
    base: qt_base_class!(trait QObject),

    /// Abre un Fichero y devuelve el resumen en JSON (`ok:true` con n,
    /// duración, distancia, hora de inicio, huecos y avisos) o el rechazo
    /// (`ok:false` con `error` y `que_hacer`). Nunca lanza: la app sigue viva.
    pub abrir: qt_method!(fn abrir(&mut self, ruta: QString) -> QString {
        let texto: String = ruta.into();
        match abrir_fichero(&texto) {
            Ok((fichero, resumen)) => {
                let json = resumen.json();
                self.estado = Estado {
                    fichero: Some(fichero),
                    bd: None,
                    resumen: Some(resumen),
                };
                QString::from(json)
            }
            Err(e) => QString::from(e.json()),
        }
    }),

    /// 3.6 (D3): abre una traza real de la BD del tracker y devuelve el
    /// mismo resumen JSON que `abrir` (con `crudo:true` y los avisos de lo
    /// declarado: precisión 5 m, fix válido, saltos sin rellenar).
    pub abrir_bd: qt_method!(fn abrir_bd(&mut self, track_id: QString) -> QString {
        let texto: String = track_id.into();
        match abrir_bd(&texto) {
            Ok((bd, resumen)) => {
                let json = resumen.json();
                self.estado = Estado {
                    fichero: None,
                    bd: Some(bd),
                    resumen: Some(resumen),
                };
                QString::from(json)
            }
            Err(e) => QString::from(e.json()),
        }
    }),

    /// 3.6 (D3): el listado de trazas grabadas para la tabla de la sección
    /// de Debug: `[{id, nombre, fecha, puntos}]`.
    pub tracks_json: qt_method!(fn tracks_json(&self) -> QString {
        QString::from(tracks_json())
    }),

    /// La tanda `[desde, hasta)` de la secuencia entregada, en el JSON del
    /// feed. Contesta un **array** cuando va bien (`[…]`, lo que se le pasa a
    /// `cargar_ticks`) o un **objeto** con `error`/`que_hacer` cuando no: así
    /// el orquestador distingue un fallo de una tanda vacía sin adivinar.
    pub ticks_json: qt_method!(fn ticks_json(&mut self, desde: i32, hasta: i32) -> QString {
        // Los dos campos se piden prestados a la vez y de campos distintos: el
        // resumen se lee, el fichero se rebobina. Nada de clonar el resumen
        // (con 200 avisos, cada tanda pagaría su copia).
        let Estado { fichero, bd, resumen } = &mut self.estado;
        // 3.6 (D3): traza de la BD — se re-consulta con LIMIT/OFFSET, sin
        // cargar la traza entera en memoria.
        if let Some(bd) = bd.as_ref() {
            let desde = desde.max(0) as usize;
            let hasta = if hasta < 0 { bd.n } else { hasta as usize };
            if hasta < desde || desde >= bd.n {
                return QString::from(String::from("[]"));
            }
            let conn = match Connection::open(crate::nav_tracker::tracks_db()) {
                Ok(c) => c,
                Err(e) => {
                    return QString::from(
                        Rechazo::nuevo(
                            format!("no se pudo abrir la BD de trazas: {e}"),
                            "vuelve a abrirla",
                        )
                        .json(),
                    );
                }
            };
            return match tanda_bd(&conn, &bd.track_id, desde, hasta.min(bd.n)) {
                Ok(json) => QString::from(json),
                Err(e) => QString::from(e.json()),
            };
        }
        let Some(resumen) = resumen.as_ref() else {
            return QString::from(
                Rechazo::nuevo(
                    "no hay ningún fichero abierto",
                    "abre un Fichero antes de pedir la tanda",
                )
                .json(),
            );
        };
        let Some(fichero) = fichero.as_mut() else {
            return QString::from(
                Rechazo::nuevo(
                    "el fichero abierto ya no está disponible",
                    "vuelve a abrirlo",
                )
                .json(),
            );
        };
        let desde = desde.max(0) as usize;
        let hasta = if hasta < 0 { resumen.entregables } else { hasta as usize };
        match tanda(fichero, resumen, desde, hasta) {
            Ok(json) => QString::from(json),
            Err(e) => QString::from(e.json()),
        }
    }),

    /// Suelta el fichero. El Reproductor queda como recién creado (y así lo
    /// encuentra la puerta de depuración al cerrarse).
    pub cerrar: qt_method!(fn cerrar(&mut self) {
        self.estado = Estado::default();
    }),

    estado: Estado,
}

/// Fichero abierto + su resumen. `File` cierra el descriptor al soltarse, así
/// que el Reproductor no deja nada abierto cuando la puerta se apaga.
#[derive(Default)]
struct Estado {
    fichero: Option<File>,
    /// 3.6 (D3): traza real abierta de `gps_tracks.db`. Los ticks se sirven
    /// re-consultando la BD (igual que el fichero se re-lee), así que la
    /// memoria no depende del tamaño de la traza.
    bd: Option<BdTraza>,
    resumen: Option<Resumen>,
}

// ---------------------------------------------------------------------------
// Contador de memoria viva (sólo en las pruebas)
// ---------------------------------------------------------------------------
/// Prueba de FR-26/27: lo que de verdad hay que demostrar es que lo que el
/// lector **retiene** no crece con el fichero. El RSS del proceso es un
/// instrumento sucio (el allocator no devuelve todo al sistema, y el propio
/// arnés de pruebas mete ruido), así que se cuenta byte a byte lo asignado y
/// liberado **en este hilo**: al no haber hilos en el lector, la cuenta es
/// exacta.
#[cfg(test)]
mod memoria {
    use std::alloc::{GlobalAlloc, Layout, System};
    use std::cell::Cell;

    thread_local! {
        static VIVO: Cell<isize> = const { Cell::new(0) };
        static PICO: Cell<isize> = const { Cell::new(0) };
    }

    fn anotar(delta: isize) {
        // `try_with`: durante la destrucción del hilo el TLS ya no está y no
        // hay nada que contar (ni se puede entrar en pánico por ello).
        let _ = VIVO.try_with(|v| {
            let nuevo = v.get() + delta;
            v.set(nuevo);
            let _ = PICO.try_with(|p| {
                if nuevo > p.get() {
                    p.set(nuevo)
                }
            });
        });
    }

    pub struct Contador;

    unsafe impl GlobalAlloc for Contador {
        unsafe fn alloc(&self, capa: Layout) -> *mut u8 {
            let p = unsafe { System.alloc(capa) };
            if !p.is_null() {
                anotar(capa.size() as isize);
            }
            p
        }

        unsafe fn dealloc(&self, p: *mut u8, capa: Layout) {
            anotar(-(capa.size() as isize));
            unsafe { System.dealloc(p, capa) }
        }

        unsafe fn realloc(&self, p: *mut u8, capa: Layout, nuevo: usize) -> *mut u8 {
            let q = unsafe { System.realloc(p, capa, nuevo) };
            if !q.is_null() {
                anotar(nuevo as isize - capa.size() as isize);
            }
            q
        }
    }

    /// Bytes vivos ahora mismo en este hilo.
    pub fn vivo() -> isize {
        VIVO.with(|v| v.get())
    }

    /// Marca el pico en lo que va de hilo (se reinicia al empezar a medir).
    pub fn reiniciar_pico() {
        let v = VIVO.with(|v| v.get());
        PICO.with(|p| p.set(v));
    }

    /// Pico de bytes vivos desde `reiniciar_pico`.
    pub fn pico() -> isize {
        PICO.with(|p| p.get())
    }
}

#[cfg(test)]
#[global_allocator]
static CONTADOR_DE_MEMORIA: memoria::Contador = memoria::Contador;

// ---------------------------------------------------------------------------
// Pruebas (Rust puro, sin Qt: el objeto QML no se instancia en el arnés)
// ---------------------------------------------------------------------------
#[cfg(test)]
mod pruebas {
    use super::*;
    use std::io::Write;
    use std::path::PathBuf;

    const T0: i64 = 1_794_767_400_000; // 2026-11-15T18:30:00.000Z

    /// Fichero temporal que se borra solo al salir de la prueba (también si
    /// falla). En Linux, borrarlo mientras el lector lo tiene abierto no rompe
    /// nada: el descriptor sigue leyendo el mismo inodo.
    struct Temporal(PathBuf);

    impl Temporal {
        fn ruta(&self) -> &str {
            self.0.to_str().expect("ruta UTF-8")
        }
    }

    impl Drop for Temporal {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    /// Escribe el contenido en un fichero temporal propio de la prueba.
    fn fichero_de(nombre: &str, contenido: &str) -> Temporal {
        let mut p = std::env::temp_dir();
        p.push(format!("navius-repro-{}-{nombre}.gpx", std::process::id()));
        let mut f = File::create(&p).expect("fichero temporal");
        f.write_all(contenido.as_bytes()).expect("escribir");
        Temporal(p)
    }

    /// Un `trkpt` canónico con fix (velocidad y precisión obligatorias).
    fn trkpt_con(t: i64, lat: f64, lon: f64, kmh: f64, acc: f64) -> String {
        format!(
            "      <trkpt lat=\"{lat:.9}\" lon=\"{lon:.9}\">\n\
             \x20       <time>{}</time>\n\
             \x20       <extensions>\n\
             \x20         <navius:speed mps=\"{:.3}\"/>\n\
             \x20         <navius:acc m=\"{acc:.2}\"/>\n\
             \x20         <navius:fix ok=\"1\"/>\n\
             \x20       </extensions>\n\
             \x20     </trkpt>\n",
            tiempo::iso_utc(t),
            kmh / 3.6
        )
    }

    /// Un `trkpt` de corte canónico: sólo coordenada, `time` y `ok="0"`.
    fn trkpt_sin(t: i64, lat: f64, lon: f64) -> String {
        format!(
            "      <trkpt lat=\"{lat:.9}\" lon=\"{lon:.9}\">\n\
             \x20       <time>{}</time>\n\
             \x20       <extensions>\n\
             \x20         <navius:fix ok=\"0\"/>\n\
             \x20       </extensions>\n\
             \x20     </trkpt>\n",
            tiempo::iso_utc(t)
        )
    }

    // ── 3.6: modo crudo y traza de la BD ─────────────────────────────────

    /// GPX **sin** elementos `navius:` —la forma en que el tracker de Navius
    /// exporta una traza real—: `<time>` y `<extensions><speed>` (m/s).
    fn documento_crudo(puntos: &[(&str, Option<f64>)]) -> String {
        let mut s = String::from(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
             <gpx version=\"1.1\" creator=\"Navius GPS\">\n\
             <trk><name>traza</name><trkseg>\n",
        );
        for (t, mps) in puntos {
            match mps {
                Some(v) => s.push_str(&format!(
                    "  <trkpt lat=\"40.4\" lon=\"-3.7\"><time>{t}</time>\
                     <extensions><speed>{v:.3}</speed></extensions></trkpt>\n"
                )),
                None => s.push_str(&format!(
                    "  <trkpt lat=\"40.4\" lon=\"-3.7\"><time>{t}</time></trkpt>\n"
                )),
            }
        }
        s.push_str("  </trkseg></trk>\n</gpx>\n");
        s
    }

    fn archivo_temporal(nombre: &str, contenido: &str) -> std::path::PathBuf {
        let p = std::env::temp_dir().join(format!("navius-crudo-{nombre}"));
        std::fs::write(&p, contenido).unwrap();
        p
    }

    #[test]
    fn crudo_con_hueco_no_rellena_y_declara_la_precision() {
        // D1/D2/D5: tres puntos, dos de 1 s y un salto de 30 s. En crudo el
        // salto NO se rellena: 3 ticks reales, 0 sintéticos, precisión 5 m
        // declarada y el salto listado como aviso.
        let gpx = documento_crudo(&[
            ("2026-01-01T00:00:00Z", Some(8.333)),
            ("2026-01-01T00:00:01Z", Some(10.0)),
            ("2026-01-01T00:00:31Z", Some(0.0)),
        ]);
        let p = archivo_temporal("hueco.gpx", &gpx);
        let (mut f, r) = abrir_fichero_crudo(p.to_str().unwrap()).unwrap();
        assert!(r.crudo, "el resumen se declara crudo");
        assert_eq!(r.n, 3);
        assert_eq!(r.entregables, 3, "en crudo entregables == reales");
        assert_eq!(r.sinteticos(), 0, "D5: ningún sintético");
        assert_eq!(r.huecos, 1, "el salto se CUENTA");
        assert!(
            r.avisos.iter().any(|a| a.contains("salto sin rellenar")),
            "el salto queda listado: {:?}", r.avisos
        );
        assert!(
            r.avisos.iter().any(|a| a.contains("5")),
            "la precisión declarada se anuncia: {:?}", r.avisos
        );
        let tanda = tanda(&mut f, &r, 0, r.entregables).unwrap();
        assert!(tanda.contains("\"acc\":5.00"), "D2: precisión declarada: {tanda}");
        assert!(tanda.contains("\"has_fix\":true"), "D4: fix declarado");
        assert!(tanda.contains("\"kmh\":30.000") || tanda.contains("\"kmh\":29.999"),
                "la velocidad grabada viaja (8.333 m/s ≈ 30 km/h): {tanda}");
        std::fs::remove_file(&p).ok();
    }

    #[test]
    fn crudo_sin_velocidad_declara_cero() {
        // D4: un GPX de otro origen sin <speed> sale con 0 km/h declarado.
        let gpx = documento_crudo(&[
            ("2026-01-01T00:00:00Z", None),
            ("2026-01-01T00:00:01Z", None),
        ]);
        let p = archivo_temporal("sinvel.gpx", &gpx);
        let (mut f, r) = abrir_fichero_crudo(p.to_str().unwrap()).unwrap();
        assert!(
            r.avisos.iter().any(|a| a.contains("velocidad no grabada")),
            "el 0 declarado se anuncia: {:?}", r.avisos
        );
        let tanda = tanda(&mut f, &r, 0, r.entregables).unwrap();
        assert!(tanda.contains("\"kmh\":0.000"), "0 explícito: {tanda}");
        std::fs::remove_file(&p).ok();
    }

    #[test]
    fn sin_crudo_una_traza_real_se_rechaza() {
        // El contrato v1.0 sigue exigiendo su cabecera: el modo crudo es una
        // PUERTA EXPLÍCITA, no un relajamiento silencioso.
        let gpx = documento_crudo(&[("2026-01-01T00:00:00Z", Some(1.0))]);
        let p = archivo_temporal("rechazo.gpx", &gpx);
        let e = abrir_fichero(p.to_str().unwrap()).unwrap_err();
        assert!(e.mensaje.contains("versión") || e.mensaje.contains("fix"),
                "el rechazo dice qué falta: {}", e.mensaje);
        std::fs::remove_file(&p).ok();
    }

    #[test]
    fn bd_sirve_las_tazas_en_orden_y_con_la_declaracion() {
        // D3: abrir_bd sobre una BD temporal —puntos en orden de seq, agenda
        // de ts relativa al primero, precisión declarada y fix true.
        let db = std::env::temp_dir().join("navius-crudo-bd.sqlite");
        std::fs::remove_file(&db).ok();
        {
            let conn = Connection::open(&db).unwrap();
            conn.execute_batch(
                "CREATE TABLE tracks (id TEXT PRIMARY KEY, name TEXT NOT NULL, \
                 date_ts INTEGER NOT NULL, duration_s REAL DEFAULT 0, \
                 dist_m REAL DEFAULT 0, point_count INTEGER DEFAULT 0); \
                 CREATE TABLE track_points (track_id TEXT NOT NULL, seq INTEGER NOT NULL, \
                 lat REAL NOT NULL, lon REAL NOT NULL, spd_kmh REAL NOT NULL, \
                 ts INTEGER NOT NULL, PRIMARY KEY (track_id, seq));",
            )
            .unwrap();
            conn.execute(
                "INSERT INTO tracks (id,name,date_ts,point_count) VALUES ('t1','mi trailer',1767225600,3)",
                [],
            ).unwrap();
            // seq 0,1,2 con un salto de 30 s en el 2: el orden lo pone seq,
            // no ts (aunque coincidan aquí).
            for (seq, lat, spd, ts) in [(0i64, 40.4f64, 30.0f64, 1767225600000i64),
                                        (1, 40.5, 36.0, 1767225601000),
                                        (2, 40.6, 0.0,  1767225631000)] {
                conn.execute(
                    "INSERT INTO track_points (track_id,seq,lat,lon,spd_kmh,ts) \
                     VALUES ('t1',?,?, -3.7, ?, ?)",
                    params![seq, lat, spd, ts],
                ).unwrap();
            }
        }
        let (bd, r) = abrir_bd_en(db.to_str().unwrap(), "t1").unwrap();
        assert_eq!(bd.n, 3);
        assert_eq!(bd.nombre, "mi trailer");
        assert!(r.crudo && r.entregables == 3 && r.sinteticos() == 0);
        assert_eq!(r.huecos, 1, "el salto de 30 s se cuenta (D5)");
        assert!(r.avisos.iter().any(|a| a.contains("precisión no grabada")),
                "la declaración viaja en el resumen: {:?}", r.avisos);

        let conn = Connection::open(&db).unwrap();
        let tanda = tanda_bd(&conn, "t1", 0, 3).unwrap();
        assert!(tanda.starts_with('[') && tanda.ends_with(']'));
        assert!(tanda.contains("\"t_ms\":0,"), "agenda relativa al primero: {tanda}");
        assert!(tanda.contains("\"t_ms\":31000"), "el salto respeta el ts real: {tanda}");
        assert!(tanda.contains("\"acc\":5.00") && tanda.contains("\"has_fix\":true"));
        assert!(tanda.contains("\"kmh\":36.000"), "la velocidad grabada: {tanda}");
        // Un rango parcial sale con la misma agenda.
        let parcial = tanda_bd(&conn, "t1", 2, 3).unwrap();
        assert!(parcial.contains("\"t_ms\":0"), "el rango se re-ancla: {parcial}");
        std::fs::remove_file(&db).ok();
    }

    /// GPX 1.1 + `navius:` con la cabecera que se pida. `version: None` deja el
    /// fichero SIN `navius:sim` (el caso «sin versión»).
    fn documento(version: Option<&str>, cadence: Option<&str>, puntos: &[String]) -> String {
        let mut s = String::from(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
             <gpx version=\"1.1\" creator=\"NaviusRouteDesigner/test\"\n\
             \x20    xmlns=\"http://www.topografix.com/GPX/1/1\"\n\
             \x20    xmlns:navius=\"https://navius.egpsistemas.com/gpx\">\n\
             \x20 <metadata>\n    <name>prueba</name>\n    <extensions>\n",
        );
        if let Some(v) = version {
            let cad = cadence
                .map(|c| format!(" cadence_hz=\"{c}\""))
                .unwrap_or_default();
            s.push_str(&format!(
                "      <navius:sim version=\"{v}\"{cad} seed=\"7\" designer=\"test\"/>\n"
            ));
        }
        s.push_str("    </extensions>\n  </metadata>\n  <trk>\n    <name>prueba</name>\n    <trkseg>\n");
        for p in puntos {
            s.push_str(p);
        }
        s.push_str("    </trkseg>\n  </trk>\n</gpx>\n");
        s
    }

    /// El fixture canónico del diseñador, **versionado** en el repo
    /// (`tests/fixtures/muestra-canonica.gpx`, salida literal de
    /// `cargo run -p rd-core --example exporta_muestra`; ver el LEEME de al
    /// lado). No se busca en `/tmp`: un fixture que genera alguien a mano hace
    /// que la prueba se salte sola y dé verde sin comprobar el contrato
    /// escritor→lector, que es exactamente lo que pasaba antes.
    fn muestra_del_disenador() -> String {
        let ruta = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/muestra-canonica.gpx");
        std::fs::read_to_string(&ruta).unwrap_or_else(|e| {
            panic!(
                "falta el fixture canónico versionado {}: {e}. Genéralo con \
                 `cargo run -q -p rd-core --example exporta_muestra -- \
                 ../navius_postmaketos/tests/fixtures/muestra-canonica` y commitéalo",
                ruta.display()
            )
        })
    }

    fn abrir_texto(contenido: &str, nombre: &str) -> Result<(File, Resumen), Rechazo> {
        let p = fichero_de(nombre, contenido);
        abrir_fichero(p.ruta())
    }

    // ── El fichero canónico ────────────────────────────────────────────────

    #[test]
    fn canonico_abre_con_resumen_y_sin_avisos() {
        let puntos: Vec<String> = (0..10)
            .map(|i| trkpt_con(T0 + i * 1000, 40.4, -3.7 + 0.0001 * i as f64, 36.0, 4.0))
            .collect();
        let (_f, r) = abrir_texto(&documento(Some("1.0"), Some("1"), &puntos), "canonico").unwrap();
        assert_eq!(r.n, 10);
        assert_eq!(r.entregables, 10);
        assert_eq!(r.duracion_ms, 9_000);
        assert_eq!(r.hora_inicio_ms, T0);
        assert_eq!(r.hora_fin_ms, T0 + 9_000);
        assert_eq!(r.huecos, 0);
        assert_eq!(r.intervalo_nominal_ms, 1000);
        assert!(r.distancia_m > 0.0 && r.distancia_m < 100.0, "{}", r.distancia_m);
        assert!(r.avisos.is_empty(), "avisos: {:?}", r.avisos);
        assert_eq!(r.version, "1.0");
    }

    /// El contrato escritor→lector, sobre el fixture **versionado**. Falla si
    /// el fixture no está (no se salta): sin él, la única prueba de que el
    /// lector del teléfono entiende lo que escribe el diseñador no existiría.
    /// La distancia del resumen tiene que decir lo mismo que la que muestra el
    /// diseñador para el mismo fichero: mismo radio (6.371 km) y misma fórmula
    /// que `modelo::trayecto::haversine_m`. Con 6.371.008,8 m no coincidía.
    #[test]
    fn la_distancia_usa_el_radio_del_nucleo() {
        // El mismo caso que la prueba del núcleo: 0,001° de latitud ≈ 111,19 m.
        let d = haversine_m(40.0, -3.0, 40.001, -3.0);
        assert!((d - 111.19).abs() < 0.05, "distancia inesperada: {d}");
        assert_eq!(RADIO_TIERRA_M, 6_371_000.0);
    }

    #[test]
    fn la_muestra_canonica_del_disenador_abre_sin_avisos() {
        let gpx = muestra_del_disenador();
        let (mut f, r) = abrir_texto(&gpx, "muestra").expect("la muestra del diseñador abre");
        assert_eq!(r.n, 249, "el fixture canónico tiene 249 trkpts");
        assert_eq!(r.entregables, r.n, "la muestra no tiene huecos");
        assert_eq!(r.version, contrato::VERSION_SOPORTADA);
        assert!(r.avisos.is_empty(), "avisos: {:?}", r.avisos);
        assert!(r.bytes > 0 && r.bytes == gpx.len() as u64);
        // Los dos estados del fix del fixture salen como toca: el arranque en
        // frío va sin fix y luego llega el válido (se comprueba en la tanda).
        let tanda = tanda(&mut f, &r, 0, r.entregables).unwrap();
        let ticks = crate::sim_gps_feed::parsear_ticks(&tanda)
            .expect("la tanda del fixture canónico la entiende el parser del feed");
        assert_eq!(ticks.len(), 249);
        assert!(ticks.iter().any(|t| !t.has_fix), "el arranque sin fix tiene que estar");
        assert!(ticks.iter().any(|t| t.has_fix), "y luego el fix válido");
        assert!(
            ticks.iter().filter(|t| !t.has_fix).all(|t| t.kmh == 0.0),
            "sin fix, velocidad 0 explícita"
        );
        assert!(ticks.iter().any(|t| t.kmh > 0.0), "y con fix, la del fichero");
    }

    // ── Rechazos de la matriz ──────────────────────────────────────────────

    #[test]
    fn sin_version_se_rechaza_diciendo_que_hacer() {
        let puntos = vec![trkpt_con(T0, 40.4, -3.7, 10.0, 4.0)];
        let e = abrir_texto(&documento(None, None, &puntos), "sin-version").unwrap_err();
        assert!(e.mensaje.contains("no declara su versión"), "{}", e.mensaje);
        assert!(e.que_hacer.contains("exporta"), "{}", e.que_hacer);
    }

    #[test]
    fn version_mayor_avisa_y_reproduce() {
        let puntos: Vec<String> = (0..5)
            .map(|i| trkpt_con(T0 + i * 1000, 40.4, -3.7, 20.0, 5.0))
            .collect();
        let (_f, r) =
            abrir_texto(&documento(Some("2.0"), Some("1"), &puntos), "version-mayor").unwrap();
        assert_eq!(r.n, 5, "lo entendido se reproduce igual");
        assert!(
            r.avisos.iter().any(|a| a.contains("incompatibilidad parcial")),
            "avisos: {:?}",
            r.avisos
        );
    }

    #[test]
    fn version_malformada_se_rechaza() {
        let puntos = vec![trkpt_con(T0, 40.4, -3.7, 10.0, 4.0)];
        let e = abrir_texto(&documento(Some("1.x"), None, &puntos), "version-mala").unwrap_err();
        assert!(e.mensaje.contains("no es del contrato"), "{}", e.mensaje);
    }

    #[test]
    fn elemento_navius_desconocido_se_ignora_y_se_lista() {
        let con_sonar = vec![format!(
            "      <trkpt lat=\"40.400000000\" lon=\"-3.700000000\">\n\
             \x20       <time>{}</time>\n\
             \x20       <extensions>\n\
             \x20         <navius:sonar ping=\"1\"/>\n\
             \x20         <navius:speed mps=\"10.000\"/>\n\
             \x20         <navius:acc m=\"4.00\"/>\n\
             \x20         <navius:fix ok=\"1\"/>\n\
             \x20       </extensions>\n\
             \x20     </trkpt>\n",
            tiempo::iso_utc(T0)
        )];
        let (_f, r) = abrir_texto(
            &documento(Some("1.0"), Some("1"), &con_sonar),
            "sonar",
        )
        .unwrap();
        assert_eq!(r.n, 1, "el elemento extra no impide leer el tick");
        assert!(
            r.avisos.iter().any(|a| a.contains("navius:sonar")),
            "avisos: {:?}",
            r.avisos
        );
    }

    #[test]
    fn atributo_desconocido_en_elemento_conocido_se_lista() {
        let puntos = vec![format!(
            "      <trkpt lat=\"40.400000000\" lon=\"-3.700000000\">\n\
             \x20       <time>{}</time>\n\
             \x20       <extensions>\n\
             \x20         <navius:speed mps=\"10.000\" wobbly=\"2\"/>\n\
             \x20         <navius:acc m=\"4.00\"/>\n\
             \x20         <navius:fix ok=\"1\"/>\n\
             \x20       </extensions>\n\
             \x20     </trkpt>\n",
            tiempo::iso_utc(T0)
        )];
        let (_f, r) = abrir_texto(&documento(Some("1.0"), Some("1"), &puntos), "atr-raro")
            .unwrap();
        assert!(
            r.avisos.iter().any(|a| a.contains("navius:speed@wobbly")),
            "avisos: {:?}",
            r.avisos
        );
    }

    #[test]
    fn ok_cero_entrega_sin_fix_velocidad_cero_y_la_coordenada() {
        let puntos = vec![
            trkpt_con(T0, 40.400, -3.700, 30.0, 4.0),
            trkpt_sin(T0 + 1000, 40.401, -3.701),
        ];
        let (mut f, r) = abrir_texto(&documento(Some("1.0"), Some("1"), &puntos), "ok0").unwrap();
        let tanda = tanda(&mut f, &r, 0, r.entregables).unwrap();
        let corte = &tanda[tanda.rfind('{').unwrap()..];
        assert!(corte.contains("\"has_fix\":false"), "{corte}");
        assert!(corte.contains("\"kmh\":0.000"), "{corte}");
        assert!(corte.contains("\"lat\":40.401000000"), "la coordenada leída: {corte}");
        assert!(corte.contains("\"acc\":-1.00"), "sin fix no hay precisión: {corte}");
        assert!(r.avisos.is_empty(), "un corte canónico no avisa: {:?}", r.avisos);
    }

    #[test]
    fn ok_cero_con_speed_y_acc_se_ignoran_y_se_listan() {
        let puntos = vec![
            trkpt_con(T0, 40.400, -3.700, 30.0, 4.0),
            format!(
                "      <trkpt lat=\"40.401000000\" lon=\"-3.701000000\">\n\
                 \x20       <time>{}</time>\n\
                 \x20       <extensions>\n\
                 \x20         <navius:speed mps=\"12.000\"/>\n\
                 \x20         <navius:acc m=\"30.00\"/>\n\
                 \x20         <navius:fix ok=\"0\"/>\n\
                 \x20       </extensions>\n\
                 \x20     </trkpt>\n",
                tiempo::iso_utc(T0 + 1000)
            ),
        ];
        let (mut f, r) = abrir_texto(&documento(Some("1.0"), Some("1"), &puntos), "ok0-sucio")
            .unwrap();
        let tanda = tanda(&mut f, &r, 0, r.entregables).unwrap();
        let corte = &tanda[tanda.rfind('{').unwrap()..];
        assert!(corte.contains("\"kmh\":0.000"), "la velocidad del fichero se ignora: {corte}");
        assert!(corte.contains("\"acc\":-1.00"), "la precisión del fichero se ignora: {corte}");
        assert!(
            r.avisos.iter().any(|a| a.contains("navius:speed")),
            "avisos: {:?}",
            r.avisos
        );
    }

    #[test]
    fn ok_uno_sin_velocidad_se_rechaza_con_el_numero_de_trkpt() {
        let puntos = vec![
            trkpt_con(T0, 40.4, -3.7, 10.0, 4.0),
            format!(
                "      <trkpt lat=\"40.401000000\" lon=\"-3.701000000\">\n\
                 \x20       <time>{}</time>\n\
                 \x20       <extensions>\n\
                 \x20         <navius:acc m=\"4.00\"/>\n\
                 \x20         <navius:fix ok=\"1\"/>\n\
                 \x20       </extensions>\n\
                 \x20     </trkpt>\n",
                tiempo::iso_utc(T0 + 1000)
            ),
        ];
        let e = abrir_texto(&documento(Some("1.0"), Some("1"), &puntos), "sin-speed").unwrap_err();
        assert!(e.mensaje.contains("trkpt 2"), "{}", e.mensaje);
        assert!(e.mensaje.contains("navius:speed@mps"), "{}", e.mensaje);
    }

    #[test]
    fn time_repetido_se_rechaza_con_los_dos_valores() {
        let puntos = vec![
            trkpt_con(T0, 40.4, -3.7, 10.0, 4.0),
            trkpt_con(T0, 40.401, -3.701, 10.0, 4.0),
        ];
        let e = abrir_texto(&documento(Some("1.0"), Some("1"), &puntos), "repetido").unwrap_err();
        assert!(e.mensaje.contains("trkpt 2"), "{}", e.mensaje);
        assert!(e.mensaje.contains("no es posterior"), "{}", e.mensaje);
        // Los dos valores, en ISO del contrato.
        assert_eq!(e.mensaje.matches("2026-11-15T18:30:00.000Z").count(), 2, "{}", e.mensaje);
    }

    #[test]
    fn time_hacia_atras_se_rechaza() {
        let puntos = vec![
            trkpt_con(T0 + 5000, 40.4, -3.7, 10.0, 4.0),
            trkpt_con(T0 + 1000, 40.401, -3.701, 10.0, 4.0),
        ];
        let e = abrir_texto(&documento(Some("1.0"), Some("1"), &puntos), "atras").unwrap_err();
        assert!(e.mensaje.contains("no es posterior"), "{}", e.mensaje);
    }

    #[test]
    fn xml_truncado_dice_en_que_elemento_se_quedo() {
        let puntos: Vec<String> = (0..3)
            .map(|i| trkpt_con(T0 + i * 1000, 40.4, -3.7, 10.0, 4.0))
            .collect();
        let completo = documento(Some("1.0"), Some("1"), &puntos);
        // Cortado a la mitad del último trkpt.
        let corte = completo.split("<trkpt").next().unwrap().len() + 60;
        let truncado = &completo[..corte];
        let e = abrir_texto(truncado, "truncado").unwrap_err();
        assert!(
            e.mensaje.contains("se cortó") || e.mensaje.contains("sin cerrar"),
            "{}",
            e.mensaje
        );
        assert!(e.mensaje.contains("trkpt") || e.mensaje.contains("time"), "{}", e.mensaje);
    }

    #[test]
    fn sin_trkpts_se_rechaza() {
        let e = abrir_texto(&documento(Some("1.0"), Some("1"), &[]), "vacio").unwrap_err();
        assert!(e.mensaje.contains("no tiene ningún punto"), "{}", e.mensaje);
    }

    #[test]
    fn ruta_inexistente_no_hace_panico() {
        let e = abrir_fichero("/no/existe/navius.gpx").unwrap_err();
        assert!(e.mensaje.contains("no se pudo abrir"), "{}", e.mensaje);
        assert!(!e.que_hacer.is_empty());
    }

    // ── Huecos (D1) ────────────────────────────────────────────────────────

    #[test]
    fn hueco_sin_trkpt_se_rellena_con_ok_cero_al_ritmo_nominal() {
        // 1 Hz nominal y 10 s sin puntos entre el tick 1 y el 2: 9 sintéticos.
        let puntos = vec![
            trkpt_con(T0, 40.400, -3.700, 36.0, 4.0),
            trkpt_con(T0 + 10_000, 40.401, -3.701, 36.0, 4.0),
        ];
        let (mut f, r) = abrir_texto(&documento(Some("1.0"), Some("1"), &puntos), "hueco").unwrap();
        assert_eq!(r.huecos, 1);
        assert_eq!(r.sinteticos(), 9);
        let tanda = tanda(&mut f, &r, 0, r.entregables).unwrap();
        let n = tanda.matches("\"t_ms\"").count();
        assert_eq!(n, 11, "2 reales + 9 sintéticos");
        assert!(
            tanda.contains("\"t_ms\":1000,\"lat\":40.400000000,\"lon\":-3.700000000,\"kmh\":0.000,\
                            \"acc\":-1.00,\"has_fix\":false"),
            "el primero del hueco: {tanda}"
        );
        assert!(tanda.contains("\"t_ms\":9000"), "el último sintético va en 9 s");
        assert!(tanda.contains("\"t_ms\":10000"), "y el real en 10 s");
        assert!(
            r.avisos.iter().any(|a| a.contains("hueco relleno")),
            "avisos: {:?}",
            r.avisos
        );
    }

    #[test]
    fn sin_cadence_hz_el_ritmo_sale_del_intervalo_modal() {
        let puntos: Vec<String> = (0..6)
            .map(|i| trkpt_con(T0 + i * 1000 + (i % 3) * 5, 40.4, -3.7, 10.0, 4.0))
            .collect();
        let (_f, r) = abrir_texto(&documento(Some("1.0"), None, &puntos), "sin-cadencia").unwrap();
        assert!(
            (r.intervalo_nominal_ms - 1000).abs() <= 20,
            "el modal de los time manda ({} ms)",
            r.intervalo_nominal_ms
        );
        assert!(
            r.avisos.iter().any(|a| a.contains("cadence_hz")),
            "se dice de dónde sale el ritmo: {:?}",
            r.avisos
        );
    }

    #[test]
    fn un_fichero_mas_largo_que_la_cola_se_rechaza_diciendolo() {
        // Cadencia declarada de 1 kHz y 30 s de hueco: rellenarlo pediría ~30.000
        // sintéticos, más de lo que cabe en la cola (20.000). Se rechaza con el
        // número en la mano en vez de construir una tanda que el feed tiraría.
        let puntos = vec![
            trkpt_con(T0, 40.400, -3.700, 10.0, 4.0),
            trkpt_con(T0 + 30_000, 40.401, -3.701, 10.0, 4.0),
        ];
        let e = abrir_texto(&documento(Some("1.0"), Some("1000"), &puntos), "largo").unwrap_err();
        assert!(e.mensaje.contains("20000"), "{}", e.mensaje);
        assert!(e.que_hacer.contains("tramo"), "{}", e.que_hacer);
    }

    // ── La tanda ───────────────────────────────────────────────────────────

    #[test]
    fn la_tanda_es_relativa_al_primer_tick_y_se_indexa_por_entregables() {
        let puntos: Vec<String> = (0..5)
            .map(|i| trkpt_con(T0 + 100_000 + i * 1000, 40.4, -3.7, 18.0, 4.0))
            .collect();
        let (mut f, r) = abrir_texto(&documento(Some("1.0"), Some("1"), &puntos), "tanda").unwrap();
        let toda = tanda(&mut f, &r, 0, 5).unwrap();
        assert!(toda.starts_with("[{\"t_ms\":0,"), "{toda}");
        assert!(toda.contains("\"t_ms\":4000"), "{toda}");
        // La hora absoluta del fichero NO se cuela: el teléfono no pone en hora.
        assert!(!toda.contains("100000"), "{toda}");
        let trozo = tanda(&mut f, &r, 2, 4).unwrap();
        assert_eq!(trozo.matches("\"t_ms\"").count(), 2);
        assert!(trozo.starts_with("[{\"t_ms\":0,"), "el trozo se ancla en su primer tick: {trozo}");
        // Pedir de más no rompe: se recorta al final del fichero.
        let recortada = tanda(&mut f, &r, 3, 99).unwrap();
        assert_eq!(recortada.matches("\"t_ms\"").count(), 2);
        // Vacía de verdad.
        assert_eq!(tanda(&mut f, &r, 5, 5).unwrap(), "[]");
    }

    /// La tanda sale por el **mismo parser que `cargar_ticks`/`encolar_tanda`**
    /// (`parsear_ticks` del feed, 2.1). Mirar subcadenas del JSON no probaba
    /// nada: un formato que sólo se parece pasaba el test y el feed lo tiraba
    /// en el teléfono.
    #[test]
    fn la_tanda_del_lector_pasa_por_el_parser_del_feed() {
        let puntos: Vec<String> = (0..3)
            .map(|i| trkpt_con(T0 + i * 1000, 40.4, -3.7 + 0.001 * i as f64, 36.0, 4.0))
            .collect();
        let (mut f, r) = abrir_texto(&documento(Some("1.0"), Some("1"), &puntos), "json").unwrap();
        let json = tanda(&mut f, &r, 0, r.entregables).unwrap();
        let ticks = crate::sim_gps_feed::parsear_ticks(&json).expect("el feed entiende la tanda");
        assert_eq!(ticks.len(), 3);
        assert_eq!(ticks.iter().map(|t| t.t_ms).collect::<Vec<_>>(), vec![0, 1000, 2000]);
        assert!((ticks[0].lat - 40.4).abs() < 1e-9);
        assert!((ticks[2].lon - (-3.7 + 0.002)).abs() < 1e-9);
        assert!((ticks[1].kmh - 36.0).abs() < 1e-6, "km/h del fichero: {}", ticks[1].kmh);
        assert!((ticks[1].acc - 4.0).abs() < 1e-6);
        assert!(ticks.iter().all(|t| t.has_fix));

        // Y con un fichero con hueco: los sintéticos también entran por el
        // parser (son `ok=0`, velocidad 0 y la última coordenada conocida).
        let con_hueco = vec![
            trkpt_con(T0, 40.400, -3.700, 36.0, 4.0),
            trkpt_con(T0 + 4000, 40.401, -3.701, 36.0, 4.0),
        ];
        let (mut f, r) = abrir_texto(
            &documento(Some("1.0"), Some("1"), &con_hueco),
            "json-hueco",
        )
        .unwrap();
        let json = tanda(&mut f, &r, 0, r.entregables).unwrap();
        let ticks = crate::sim_gps_feed::parsear_ticks(&json).expect("el feed entiende el relleno");
        assert_eq!(ticks.len(), 5, "2 reales + 3 sintéticos");
        assert_eq!(ticks.iter().map(|t| t.t_ms).collect::<Vec<_>>(), vec![0, 1000, 2000, 3000, 4000]);
        for t in &ticks[1..4] {
            assert!(!t.has_fix && t.kmh == 0.0, "sintético mal formado (t_ms={}): kmh={} fix={}", t.t_ms, t.kmh, t.has_fix);
            assert!((t.lat - 40.400).abs() < 1e-9, "la última coordenada conocida");
        }
        assert!(ticks[4].has_fix);
    }

    /// El techo de la tanda es **el del feed**, no una copia: un literal
    /// duplicado deriva el día que alguien toque uno de los dos.
    #[test]
    fn el_techo_de_la_tanda_es_el_de_la_cola_del_feed() {
        assert_eq!(
            MAX_ENTREGABLES,
            crate::sim_gps_feed::MAX_TICKS,
            "el lector y la cola tienen que compartir el techo"
        );
        assert_eq!(MAX_ENTREGABLES, 20_000);
    }

    /// Y el tope del Fichero también es el del núcleo (3.2): el emisor rechaza
    /// el `file_push` por el mismo número antes de mandar un byte. Si los dos
    /// literales divergieran, el fichero viajaba entero por TLS para que el
    /// lector lo rechazara al final y con el motivo equivocado.
    #[test]
    fn el_tope_del_fichero_es_el_del_nucleo() {
        assert_eq!(
            MAX_BYTES_FICHERO,
            rd_core::enlace::canal::fichero::TAM_MAX,
            "el lector y el core tienen que compartir el tope del Fichero"
        );
        assert_eq!(MAX_BYTES_FICHERO, 64 * 1024 * 1024);
    }

    /// Un fichero con más trkpts que el techo se rechaza **en cuanto se pasa**
    /// (`abrir` no lee 20.001 ticks para decirlo al final).
    #[test]
    fn un_fichero_con_mas_trkpts_que_la_cola_se_rechaza_en_cuanto_se_pasa() {
        let (grande, _tam) = fixture_de_hora("techo", crate::sim_gps_feed::MAX_TICKS + 1);
        let t = std::time::Instant::now();
        let e = abrir_fichero(grande.ruta()).unwrap_err();
        let coste = t.elapsed();
        assert!(e.mensaje.contains("20001"), "{}", e.mensaje);
        assert!(e.mensaje.contains("20000"), "{}", e.mensaje);
        assert!(e.que_hacer.contains("tramo"), "{}", e.que_hacer);
        assert!(
            coste < std::time::Duration::from_secs(20),
            "el rechazo por techo tardó {coste:?}"
        );
    }

    /// Un fichero de cientos de MB no se lee: se rechaza por tamaño antes de
    /// tocar el contenido (antes se escaneaba entero, y a veces dos veces).
    #[test]
    fn un_fichero_enorme_se_rechaza_por_tamano_sin_leerlo() {
        let mut p = std::env::temp_dir();
        p.push(format!("navius-repro-enorme-{}.gpx", std::process::id()));
        let f = File::create(&p).expect("fichero temporal");
        // Disperso: no se escriben 64 MiB, sólo se declara el tamaño.
        f.set_len(MAX_BYTES_FICHERO + 1).expect("truncar");
        drop(f);
        let t = std::time::Instant::now();
        let e = abrir_fichero(p.to_str().unwrap()).unwrap_err();
        let coste = t.elapsed();
        let _ = std::fs::remove_file(&p);
        assert!(e.mensaje.contains("MB"), "{}", e.mensaje);
        assert!(e.mensaje.contains("admite"), "{}", e.mensaje);
        assert!(e.que_hacer.contains("tramo"), "{}", e.que_hacer);
        assert!(coste < std::time::Duration::from_secs(1), "tardó {coste:?}");
    }

    /// Un hueco de verdad grande (dos trkpts separados un año con
    /// `cadence_hz=1000`) no puede costar miles de millones de vueltas en el
    /// hilo de QML: la cuenta del relleno es aritmética.
    #[test]
    fn el_relleno_de_un_hueco_enorme_es_constante() {
        // 2 s de separación a 1 kHz son 2.000 sintéticos: por debajo del techo
        // de la cola y con la cuenta de siempre.
        let (inicio, n) = relleno(0, 2_000, 1);
        assert_eq!((inicio, n), (1, 1_999));
        // Y un año a 1 kHz: 31.535.999.999 sintéticos (imposible de entregar,
        // pero el cálculo es una división, no un bucle).
        let t = std::time::Instant::now();
        let (_, n) = relleno(0, 31_536_000_000, 1);
        let coste = t.elapsed();
        assert_eq!(n, 31_535_999_999);
        assert!(coste < std::time::Duration::from_millis(50), "tardó {coste:?}");
    }

    /// El mismo caso, de punta a punta: `abrir` lo rechaza por el techo en vez
    /// de intentar construir 31.000 millones de ticks.
    #[test]
    fn un_hueco_de_un_ano_se_rechaza_por_el_techo_sin_colgarse() {
        let puntos = vec![
            trkpt_con(T0, 40.400, -3.700, 10.0, 4.0),
            trkpt_con(T0 + 31_536_000_000, 40.401, -3.701, 10.0, 4.0),
        ];
        let t = std::time::Instant::now();
        let e = abrir_texto(&documento(Some("1.0"), Some("1000"), &puntos), "hueco-ano")
            .unwrap_err();
        let coste = t.elapsed();
        assert!(e.mensaje.contains("20000"), "{}", e.mensaje);
        assert!(coste < std::time::Duration::from_secs(2), "tardó {coste:?}");
    }

    /// Los avisos del relleno tienen presupuesto aparte: un fichero de terceros
    /// con 200 rarezas no puede dejar sin lista a los huecos rellenos (D1).
    #[test]
    fn los_huecos_rellenos_se_listan_aunque_haya_200_rarezas() {
        let mut puntos: Vec<String> = Vec::new();
        for i in 0..210 {
            let t = T0 + (i as i64) * 1000;
            puntos.push(format!(
                "      <trkpt lat=\"40.400000000\" lon=\"-3.700000000\">\n\
                 \x20       <time>{}</time>\n\
                 \x20       <extensions>\n\
                 \x20         <navius:raro{i} x=\"1\"/>\n\
                 \x20         <navius:speed mps=\"10.000\"/>\n\
                 \x20         <navius:acc m=\"4.00\"/>\n\
                 \x20         <navius:fix ok=\"1\"/>\n\
                 \x20       </extensions>\n\
                 \x20     </trkpt>\n",
                tiempo::iso_utc(t)
            ));
        }
        // Un hueco de 10 s entre el tick 100 y el 101: 9 sintéticos.
        for i in 0..210 {
            if i > 100 {
                puntos[i] = puntos[i].replace(
                    &tiempo::iso_utc(T0 + (i as i64) * 1000),
                    &tiempo::iso_utc(T0 + (i as i64) * 1000 + 9000),
                );
            }
        }
        let (_f, r) = abrir_texto(&documento(Some("1.0"), Some("1"), &puntos), "rarezas").unwrap();
        assert_eq!(r.n, 210);
        assert_eq!(r.sinteticos(), 9, "el hueco se rellenó");
        assert!(
            r.avisos.iter().any(|a| a.contains("hueco relleno")),
            "el relleno tiene que estar listado aunque haya rarezas: {} avisos",
            r.avisos.len()
        );
        assert!(
            r.avisos.len() > MAX_AVISOS,
            "los dos presupuestos suman: {} avisos",
            r.avisos.len()
        );
    }

    /// `normalizar_ruta` sólo decodifica cuando la ruta viene como URL
    /// `file://`: una ruta literal con `%20` en el nombre es un fichero que
    /// existe y decodificarla abriría otro (o ninguno).
    #[test]
    fn la_ruta_literal_no_se_decodifica_y_la_url_si() {
        assert_eq!(normalizar_ruta("/tmp/a%20b.gpx"), "/tmp/a%20b.gpx");
        assert_eq!(normalizar_ruta("  /tmp/a%25b.gpx "), "/tmp/a%25b.gpx");
        assert_eq!(normalizar_ruta("file:///tmp/a%20b.gpx"), "/tmp/a b.gpx");
        assert_eq!(normalizar_ruta("file:///tmp/a%25b.gpx"), "/tmp/a%b.gpx");
        assert_eq!(normalizar_ruta("file:///tmp/plano.gpx"), "/tmp/plano.gpx");
        assert_eq!(normalizar_ruta("/tmp/plano.gpx"), "/tmp/plano.gpx");

        // De punta a punta: un fichero cuyo nombre lleva `%20` de verdad se
        // abre por su ruta literal.
        let puntos = vec![trkpt_con(T0, 40.4, -3.7, 10.0, 4.0)];
        let doc = documento(Some("1.0"), Some("1"), &puntos);
        let mut p = std::env::temp_dir();
        p.push(format!("navius-repro-{}-con%20raro.gpx", std::process::id()));
        std::fs::write(&p, &doc).expect("fichero temporal");
        let abierto = abrir_fichero(p.to_str().unwrap()).map(|(_, r)| r.n);
        let _ = std::fs::remove_file(&p);
        assert_eq!(abierto.expect("la ruta literal abre"), 1);
    }

    /// El fichero puede cambiar entre `abrir` y `ticks_json`: entonces la tanda
    /// no es la del resumen y se rechaza, en vez de entregar un tramo corto
    /// como si fuera el rango pedido.
    #[test]
    fn un_fichero_que_cambia_entre_abrir_y_la_tanda_se_rechaza() {
        let puntos: Vec<String> = (0..5)
            .map(|i| trkpt_con(T0 + i * 1000, 40.4, -3.7, 10.0, 4.0))
            .collect();
        let doc = documento(Some("1.0"), Some("1"), &puntos);
        // Ojo: el fichero temporal NO puede borrarse entre medias (eso dejaría
        // al lector con el inodo viejo y no habría cambio que detectar): se
        // reescribe el mismo camino, que es lo que hace el diseñador.
        let temporal = fichero_de("cambia", &doc);
        let (mut f, r) = abrir_fichero(temporal.ruta()).unwrap();
        let corto = documento(Some("1.0"), Some("1"), &puntos[..2]);
        std::fs::write(temporal.ruta(), &corto).expect("reescribir el temporal");
        let e = tanda(&mut f, &r, 0, r.entregables).unwrap_err();
        assert!(e.mensaje.contains("cambió"), "{}", e.mensaje);
        assert!(e.que_hacer.contains("vuelve a abrirlo"), "{}", e.que_hacer);

        // Y si el tamaño cuadra pero el contenido no (misma cuenta de bytes,
        // otra traza), el recuento de ticks entregados lo delata.
        let (mut f, mut r) = abrir_fichero(temporal.ruta()).unwrap();
        r.entregables += 3; // el resumen dice más de lo que hay en el fichero
        let e = tanda(&mut f, &r, 0, r.entregables).unwrap_err();
        assert!(e.mensaje.contains("sólo tiene"), "{}", e.mensaje);
    }

    /// Metadatos **detrás** del `<trk>` (fuera de la XSD, pero ficheros de
    /// terceros los traen): la cadencia se declara tarde, así que el conteo de
    /// la primera pasada no vale y hace falta la segunda. Sin eso, la entrega
    /// salía truncada sin aviso.
    #[test]
    fn metadata_despues_del_trk_no_trunca_la_entrega_sin_aviso() {
        let puntos = vec![
            trkpt_con(T0, 40.400, -3.700, 10.0, 4.0),
            trkpt_con(T0 + 10_000, 40.401, -3.701, 10.0, 4.0),
        ];
        let mut doc = documento(Some("1.0"), Some("1"), &puntos);
        // Se mueve el bloque <metadata> detrás del </trk>.
        let ini = doc.find("  <metadata>").expect("metadata");
        let fin = doc.find("  </metadata>").expect("fin metadata") + "  </metadata>
".len();
        let bloque: String = doc[ini..fin].to_string();
        doc.replace_range(ini..fin, "");
        let cierre = doc.find("</trk>").expect("trk") + "</trk>
".len();
        doc.insert_str(cierre, &bloque);
        assert!(doc.find("<trk>").unwrap() < doc.find("<metadata>").unwrap());

        let (mut f, r) = abrir_texto(&doc, "metadata-tarde").unwrap();
        assert_eq!(r.huecos, 1, "el hueco se cuenta aunque la cabecera llegue tarde");
        assert_eq!(r.entregables, 11, "2 reales + 9 sintéticos");
        assert!(
            r.avisos.iter().any(|a| a.contains("hueco relleno")),
            "avisos: {:?}",
            r.avisos
        );
        let json = tanda(&mut f, &r, 0, r.entregables).unwrap();
        assert_eq!(json.matches("\"t_ms\"").count(), 11);
    }

    /// Las obligaciones del `trkpt` las pone la tabla del contrato
    /// (`rd_core::contrato`), no una lista escrita en el lector: lo que la
    /// tabla exige con fix es lo que falta en el rechazo, y lo que no exige con
    /// `ok="0"` no se pide.
    #[test]
    fn las_obligaciones_del_trkpt_son_las_de_la_tabla_del_contrato() {
        // Un trkpt con fix y sin más extensiones: el mensaje tiene que nombrar
        // exactamente lo que la tabla marca como obligatorio con `ok=1`.
        let mut obligatorios: Vec<String> = Vec::new();
        for e in contrato::ELEMENTOS
            .iter()
            .filter(|e| e.sitio == Sitio::TrkptExtensiones)
        {
            for a in e.atributos {
                if contrato::exigido_atributo(a, true) && !(e.nombre == "fix" && a.nombre == "ok") {
                    obligatorios.push(format!("navius:{}@{}", e.nombre, a.nombre));
                }
            }
        }
        assert!(!obligatorios.is_empty(), "la tabla no exige nada con fix: no es v1.0");
        let solo_fix = vec![format!(
            "      <trkpt lat=\"40.400000000\" lon=\"-3.700000000\">\n\
             \x20       <time>{}</time>\n\
             \x20       <extensions>\n\
             \x20         <navius:fix ok=\"1\"/>\n\
             \x20       </extensions>\n\
             \x20     </trkpt>\n",
            tiempo::iso_utc(T0)
        )];
        let e = abrir_texto(&documento(Some("1.0"), Some("1"), &solo_fix), "tabla-fix")
            .unwrap_err();
        for nombre in &obligatorios {
            assert!(
                e.mensaje.contains(nombre),
                "el rechazo no nombra «{nombre}» (mensaje: {})",
                e.mensaje
            );
        }
        // Con `ok="0"` esos mismos campos no se piden (lo dice la misma tabla).
        let solo_corte = vec![trkpt_sin(T0, 40.4, -3.7)];
        let (mut f, r) = abrir_texto(&documento(Some("1.0"), Some("1"), &solo_corte), "tabla-corte")
            .expect("un corte sin velocidad ni precisión es válido");
        let tanda = tanda(&mut f, &r, 0, 1).unwrap();
        let ticks = crate::sim_gps_feed::parsear_ticks(&tanda).unwrap();
        assert!(!ticks[0].has_fix && ticks[0].kmh == 0.0);
    }

    // ── Coste (FR-26/27, el umbral que vigila FR-44) ────────────────────────

    /// RSS del proceso de prueba en KiB (Linux; en otras superficies no se mide).
    #[cfg(target_os = "linux")]
    fn rss_kib() -> Option<u64> {
        let s = std::fs::read_to_string("/proc/self/statm").ok()?;
        let paginas: u64 = s.split_whitespace().nth(1)?.parse().ok()?;
        Some(paginas * 4) // páginas de 4 KiB en x86_64/aarch64
    }

    /// RSS (KiB) del proceso **con el lector abierto** sobre este fichero: es
    /// lo que crecería si el lector se quedara el documento.
    #[cfg(target_os = "linux")]
    fn rss_con_lector_abierto(ruta: &Temporal) -> u64 {
        let (f, r) = abrir_fichero(ruta.ruta()).expect("el fixture abre");
        let rss = rss_kib().expect("/proc/self/statm");
        drop(f);
        drop(r);
        rss
    }

    /// Escribe un Fichero de `n` ticks a 1 Hz (la forma canónica: `ok=1` con
    /// velocidad y precisión) y devuelve su ruta y su tamaño en bytes.
    fn fixture_de_hora(nombre: &str, n: usize) -> (Temporal, usize) {
        let mut puntos = Vec::with_capacity(n);
        for i in 0..n as i64 {
            let lat = 40.4 + 0.00001 * (i as f64);
            puntos.push(trkpt_con(T0 + i * 1000, lat, -3.7, 36.0, 4.0));
        }
        let doc = documento(Some("1.0"), Some("1"), &puntos);
        let tam = doc.len();
        (fichero_de(nombre, &doc), tam)
    }

    /// Abre un fichero midiendo tiempo, pico de memoria viva y lo que queda
    /// retenido al final (fuga).
    fn medir(ruta: &Temporal) -> (std::time::Duration, isize, isize, usize) {
        memoria::reiniciar_pico();
        let antes = memoria::vivo();
        let t = std::time::Instant::now();
        let (f, r) = abrir_fichero(ruta.ruta()).expect("el fixture abre");
        let coste = t.elapsed();
        let pico = memoria::pico() - antes;
        let n = r.n;
        drop(f);
        drop(r);
        let retenido = memoria::vivo() - antes;
        (coste, pico, retenido, n)
    }

    /// AC de FR-26/27 (el umbral que vigila FR-44): un Fichero de una hora
    /// (~3.600 trkpts, ~1,2 MB) está listo para iniciar en menos de un segundo
    /// y **la memoria no crece con el tamaño del fichero**.
    ///
    /// La prueba de «plana» no es un RSS suelto (el allocator no devuelve todo
    /// al sistema y el arnés de pruebas mete ruido): se comparan el pico y lo
    /// retenido al abrir un fichero de 100 puntos y uno de 3.600. Si el lector
    /// guardara el documento, la diferencia sería del orden del fichero
    /// (900 kB); lo que se exige es que quepa en el ruido de unas decenas de KiB.
    #[test]
    fn un_fichero_de_una_hora_se_abre_en_menos_de_un_segundo_con_memoria_plana() {
        let (pequeno, tam_peq) = fixture_de_hora("mem-peq", 100);
        let (grande, tam_gra) = fixture_de_hora("mem-gra", 3_600);

        let (coste_peq, pico_peq, ret_peq, n_peq) = medir(&pequeno);
        let (coste_gra, pico_gra, ret_gra, n_gra) = medir(&grande);

        assert_eq!(n_peq, 100);
        assert_eq!(n_gra, 3_600);
        assert!(
            coste_gra < std::time::Duration::from_secs(1),
            "una hora tardó {coste_gra:?} en estar lista para iniciar"
        );
        eprintln!(
            "abrir: 100 trkpts ({:.0} kB) en {coste_peq:?} · 3.600 trkpts ({:.0} kB) en {coste_gra:?}",
            tam_peq as f64 / 1024.0,
            tam_gra as f64 / 1024.0
        );
        eprintln!(
            "memoria viva: pico +{pico_peq} B (100) / +{pico_gra} B (3.600); \
             retenido +{ret_peq} B / +{ret_gra} B"
        );
        // El fichero grande es ~30 veces el pequeño: si el pico creciera con
        // él, la diferencia se mediría en cientos de KiB, no en decenas.
        let extra = pico_gra - pico_peq;
        assert!(
            extra < 64 * 1024,
            "el pico al abrir crece {extra} B más con 3.500 trkpts de más: se está \
             guardando el documento ({} kB)",
            tam_gra / 1024
        );
        let extra_ret = ret_gra - ret_peq;
        assert!(
            extra_ret < 64 * 1024,
            "quedan {extra_ret} B retenidos de más tras abrir el fichero grande: fuga"
        );

        // Y la tanda entera también sale en menos de un segundo (es la salida
        // que se le pasa al feed, no memoria del lector).
        let mut f = File::open(grande.ruta()).unwrap();
        let (_f, r) = abrir_fichero(grande.ruta()).unwrap();
        let t1 = std::time::Instant::now();
        let tanda = tanda(&mut f, &r, 0, r.entregables).expect("la tanda sale");
        let coste_tanda = t1.elapsed();
        assert_eq!(tanda.matches("\"t_ms\"").count(), 3_600);
        assert!(
            coste_tanda < std::time::Duration::from_secs(1),
            "la tanda de una hora tardó {coste_tanda:?}"
        );
        eprintln!("tanda de una hora ({:.0} kB) en {coste_tanda:?}", tanda.len() as f64 / 1024.0);

        // Y el RSS del proceso, que es lo que la spec promete («RSS plano») y
        // lo que mira el humano con `ps`. Se mide con el lector ABIERTO sobre
        // un fichero de 20.000 ticks (~5 MB, el techo de la cola) frente a
        // uno de 100 (33 kB): si el lector se quedara el documento, la
        // diferencia sería del tamaño del fichero. El umbral (4 MiB) es ancho
        // a propósito —el arnés de pruebas corre en paralelo y mete ruido— y
        // sigue siendo la mitad del fichero grande: un lector que cargara el
        // GPX entero no pasaría.
        #[cfg(target_os = "linux")]
        {
            let (grande_rss, tam_rss) = fixture_de_hora("mem-rss", 20_000);
            let rss_peq = rss_con_lector_abierto(&pequeno);
            let rss_gra = rss_con_lector_abierto(&grande_rss);
            eprintln!(
                "RSS con el lector abierto: {rss_peq} KiB (100 trkpts) / {rss_gra} KiB \
                 (20.000 trkpts, {:.1} MB)",
                tam_rss as f64 / (1024.0 * 1024.0)
            );
            let extra_kib = rss_gra.saturating_sub(rss_peq);
            assert!(
                extra_kib < 4 * 1024,
                "el RSS crece {extra_kib} KiB con un fichero de {:.1} MB: el lector no es \
                 de memoria plana",
                tam_rss as f64 / (1024.0 * 1024.0)
            );
        }
    }

    #[test]
    fn la_tabla_del_contrato_es_la_misma_que_usa_el_escaner() {
        // El lector no copia la tabla: la importa de rd-core. Este test fija
        // que sigue siendo así (si alguien la duplica a mano, el contrato deja
        // de tener una sola fuente).
        assert!(contrato::reconocido(Sitio::TrkptExtensiones, "fix"));
        assert!(contrato::reconocido(Sitio::TrkptExtensiones, "speed"));
        assert!(contrato::reconocido(Sitio::TrkptExtensiones, "acc"));
        assert!(contrato::reconocido(Sitio::MetadataExtensiones, "sim"));
        assert!(!contrato::reconocido(Sitio::TrkptExtensiones, "sonar"));
        assert_eq!(contrato::NS_NAVIUS, "https://navius.egpsistemas.com/gpx");
    }
}
