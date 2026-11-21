//! Cola de emisión por canal y reloj de sesión (spec 2.4, contrato §3-§5).
//!
//! Por qué existe: en 2.3 cada cuadro se escribía derecho al socket y Qt
//! acumulaba en su búfer interno, que es FIFO y sin tope. En cuanto hubiera
//! espejo o fichero, un tick quedaba detrás de megas y el ritmo del modelo se
//! degradaba (SM-4). Aquí está la regla de hierro del contrato —`tick` y `ctl`
//! jamás esperan detrás de `tel`/`file`/`mirror`— y los topes de cada cola con
//! su descarte declarado, en un sitio **puro**: sin sockets, sin Qt, sin hilos.
//! El shim C++ sólo dice cuánto queda pendiente de salir; la decisión es esta.
//!
//! También vive aquí el reloj de sesión (AD-6): tres intercambios NTP por ronda,
//! la muestra de menor RTT como la de la sesión, y las respuestas que llegan
//! tarde se ignoran sin corromper la media.

use std::collections::VecDeque;

use serde::Serialize;

use super::quadro::{Canal, CABECERA_LEN, N_CANALES};

// ── Topes de las colas (contrato §3) ───────────────────────────────────────

/// `ctl`: **no se descarta**. Si se pasa, es error de protocolo y se corta: un
/// extremo que encola megas de control no está hablando este protocolo.
pub const TOPE_CTL: usize = 1 << 20;
/// `tick`: **nunca se descarta ni se agrupa** (SM-C3). El tope no descarta:
/// avisa de que el enlace está muerto (`ErrorEmision::TickDesbordado`). A 10 Hz
/// un minuto sin socket son ~60 KB, así que este tope es ~2 h de silencio.
pub const TOPE_TICK: usize = 1 << 20;
/// `tel`: cola acotada 4 MB; se descartan los lotes viejos y se señala
/// `tel_dropped`.
pub const TOPE_TEL: usize = 4 << 20;
/// `file`: el contrato no le pone tope (reanuda por offset), pero una cola sin
/// tope es una fuga de memoria con otro nombre. Se descarta el más antiguo y la
/// transferencia se reanuda desde el offset (que es lo que el contrato prevé).
pub const TOPE_FILE: usize = 4 << 20;
/// `mirror`: 8 MB con marca de tiempo; al llenarse se descarta **el más
/// antiguo** y se declara el desfase (AD-13, regla de Edu).
pub const TOPE_MIRROR: usize = 8 << 20;
/// Trozo máximo de `mirror` y `file` (carga, sin cabecera) para acotar el
/// head-of-line blocking sobre TCP.
pub const TROZO_MAX: usize = 16 * 1024;
/// Cuadros máximos que un solo paso de vaciado puede sacar. No es un tope de
/// protocolo: es el seguro de un bucle que, si `hay_sitio` dejara de decir la
/// verdad, no pararía nunca.
pub const MAX_CUADROS_POR_PASO: usize = 4096;

/// Un cuadro esperando turno en el emisor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pendiente {
    pub canal: Canal,
    /// Secuencia con la que se encuadró (informativa: la asigna el emisor).
    pub secuencia: u32,
    /// Cuadro completo ya encuadrado (cabecera incluida): el emisor no
    /// reinterpreta nada, sólo lo saca cuando toca.
    pub bytes: Vec<u8>,
    /// Reloj del emisor (ms) al encolarse: de aquí sale el desfase declarado.
    pub ts_ms: i64,
}

impl Pendiente {
    pub fn nuevo(canal: Canal, secuencia: u32, bytes: Vec<u8>, ts_ms: i64) -> Self {
        Pendiente {
            canal,
            secuencia,
            bytes,
            ts_ms,
        }
    }
}

/// Un cuadro que sale, con el desfase con el que sale.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entregado {
    pub canal: Canal,
    pub secuencia: u32,
    pub bytes: Vec<u8>,
    /// `ahora - ts_encolado`: lo viejo que es este cuadro al salir.
    pub desfase_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ErrorEmision {
    /// `ctl` pasó de su tope: error de protocolo, la conexión no sigue.
    CtlDesbordado { bytes: usize },
    /// `tick` pasó de su tope: el enlace está muerto (nunca se descarta).
    TickDesbordado { bytes: usize },
    /// Trozo mayor que [`TROZO_MAX`] en `mirror`/`file` (contrato §3).
    TrozoDemasiado { canal: Canal, bytes: usize },
}

/// Lo que la pantalla necesita saber de una cola.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct EstadoCanal {
    pub encolados: u32,
    pub bytes: usize,
    /// Cuántos cuadros de este canal se tiraron por lleno.
    pub descartados: u64,
    /// Desfase declarado (ms) del último descarte o entrega de este canal.
    pub desfase_ms: i64,
}

/// Estado completo de la cola de emisión.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct EstadoCola {
    pub pendiente_bytes: usize,
    pub descartados: u64,
    /// Señal del contrato §3 para `tel`: cuántos lotes viejos se tiraron.
    pub tel_dropped: u64,
    /// El mayor desfase declarado (normalmente el del espejo).
    pub desfase_ms: i64,
    /// Bytes que ya salieron de la cola y siguen dentro del búfer del socket.
    /// Lo escribe el shim (su `bytesToWrite`), que es el único que lo sabe.
    /// Va aquí y no montado a mano en cada pantalla para que las dos digan lo
    /// mismo con la misma forma.
    pub en_vuelo_bytes: usize,
    #[serde(skip)]
    pub por_canal: [EstadoCanal; N_CANALES],
}

impl EstadoCola {
    /// JSON para QML y para el humo: una sola forma, la misma en los dos
    /// extremos (si cada pantalla lo montara a mano, dirían cosas distintas).
    pub fn json(&self) -> String {
        let canales: Vec<String> = (0..N_CANALES)
            .map(|i| {
                let c = Canal::de_indice(i);
                let e = &self.por_canal[i];
                format!(
                    "{{\"canal\":\"{}\",\"encolados\":{},\"bytes\":{},\"descartados\":{},\"desfase_ms\":{}}}",
                    c.nombre(),
                    e.encolados,
                    e.bytes,
                    e.descartados,
                    e.desfase_ms
                )
            })
            .collect();
        format!(
            "{{\"pendiente_bytes\":{},\"en_vuelo_bytes\":{},\"descartados\":{},\"tel_dropped\":{},\"desfase_ms\":{},\"canales\":[{}]}}",
            self.pendiente_bytes,
            self.en_vuelo_bytes,
            self.descartados,
            self.tel_dropped,
            self.desfase_ms,
            canales.join(",")
        )
    }
}

/// Las cinco colas FIFO del emisor, con tope y prioridad.
///
/// Uso: `encolar` todo lo que produce el extremo y `siguiente` mientras el
/// socket tenga sitio ([`EstadoCola::pendiente_bytes`] es lo que el shim dice
/// que aún no ha salido). Nunca se llama a `siguiente` en bucle sin mirar el
/// socket: el tope de memoria es de la cola, no del cable.
#[derive(Debug, Clone)]
pub struct ColaEmision {
    colas: [VecDeque<Pendiente>; N_CANALES],
    bytes: [usize; N_CANALES],
    descartados: [u64; N_CANALES],
    desfase_ms: [i64; N_CANALES],
    tel_dropped: u64,
}

impl Default for ColaEmision {
    fn default() -> Self {
        Self::nueva()
    }
}

impl ColaEmision {
    pub fn nueva() -> Self {
        ColaEmision {
            colas: std::array::from_fn(|_| VecDeque::new()),
            bytes: [0; N_CANALES],
            descartados: [0; N_CANALES],
            desfase_ms: [0; N_CANALES],
            tel_dropped: 0,
        }
    }

    /// Encola un cuadro. Aplica el tope del canal: `tick`/`ctl` avisan con
    /// error (no se descartan), el resto tira lo más antiguo y lo cuenta.
    pub fn encolar(&mut self, p: Pendiente, ahora_ms: i64) -> Result<(), ErrorEmision> {
        let i = p.canal.indice();
        let n = p.bytes.len();
        // Trozos: sólo `mirror` y `file` tienen límite de trozo (§3). Se mide la
        // carga, no la cabecera: quien encuadra ya sumó 14 bytes.
        if matches!(p.canal, Canal::Mirror | Canal::File) && n > CABECERA_LEN + TROZO_MAX {
            return Err(ErrorEmision::TrozoDemasiado {
                canal: p.canal,
                bytes: n,
            });
        }
        match p.canal {
            Canal::Tick => {
                if self.bytes[i] + n > TOPE_TICK {
                    return Err(ErrorEmision::TickDesbordado {
                        bytes: self.bytes[i],
                    });
                }
            }
            Canal::Ctl => {
                if self.bytes[i] + n > TOPE_CTL {
                    return Err(ErrorEmision::CtlDesbordado {
                        bytes: self.bytes[i],
                    });
                }
            }
            Canal::Tel | Canal::File | Canal::Mirror => {
                let tope = match p.canal {
                    Canal::Tel => TOPE_TEL,
                    Canal::File => TOPE_FILE,
                    _ => TOPE_MIRROR,
                };
                // Un cuadro mayor que el tope no entra ni con la cola vacía: si
                // no, `bytes[i] > tope` sería legal y la invariante dependería
                // de que el códec corte a 64 KiB, que es un hecho de otro
                // módulo y no una regla de esta cola.
                if n > tope {
                    return Err(ErrorEmision::TrozoDemasiado {
                        canal: p.canal,
                        bytes: n,
                    });
                }
                // Se hace sitio ANTES de meter: el más antiguo, que es lo que el
                // contrato manda tirar (y no el que acaba de llegar).
                while !self.colas[i].is_empty() && self.bytes[i] + n > tope {
                    let viejo = self.colas[i].pop_front().expect("no vacía");
                    self.bytes[i] -= viejo.bytes.len();
                    self.descartados[i] += 1;
                    if p.canal == Canal::Tel {
                        // Señal explícita del contrato: el otro extremo tiene que
                        // saber que la telemetría viene con huecos.
                        self.tel_dropped += 1;
                    }
                    self.desfase_ms[i] = (ahora_ms - viejo.ts_ms).max(0);
                }
            }
        }
        self.bytes[i] += n;
        self.colas[i].push_back(p);
        Ok(())
    }

    /// El canal, por orden de emisión, que tiene algún cuadro esperando.
    fn prioridad(&self) -> Option<Canal> {
        Canal::ORDEN_EMISION
            .iter()
            .copied()
            .find(|c| !self.colas[c.indice()].is_empty())
    }

    /// El siguiente cuadro por prioridad: `tick > ctl > tel > file > mirror`,
    /// FIFO dentro de cada canal.
    pub fn siguiente(&mut self, ahora_ms: i64) -> Option<Entregado> {
        let canal = self.prioridad()?;
        let i = canal.indice();
        let p = self.colas[i].pop_front().expect("no vacía");
        self.bytes[i] -= p.bytes.len();
        let desfase_ms = (ahora_ms - p.ts_ms).max(0);
        // El desfase declarado del canal queda en lo último que salió:
        // es lo que un humano puede leer como «el espejo va con este
        // retraso».
        self.desfase_ms[i] = desfase_ms;
        Some(Entregado {
            canal: p.canal,
            secuencia: p.secuencia,
            bytes: p.bytes,
            desfase_ms,
        })
    }

    /// Saca cuadros mientras el socket tenga sitio y devuelve cuántos salieron.
    ///
    /// `hay_sitio` y `enviar` los pone el shim —el sitio es el `bytesToWrite`
    /// real de Qt y `enviar` es su escritura—, pero la decisión de cuándo sacar,
    /// hasta cuándo seguir y qué hacer con un cuadro que no salió se toma aquí,
    /// que es donde esta historia tiene sus reglas (AD-14) y donde se pueden
    /// probar sin Qt.
    ///
    /// Se mira **sin sacar**: si el socket rechaza el cuadro, ese cuadro sigue
    /// en su sitio. `tick` y `ctl` no se descartan nunca (contrato §3), y
    /// perderlos sin contarlos es peor que enviarlos tarde. El paso se corta
    /// ahí; quien rellame volverá a intentarlo.
    pub fn vaciar_con<F, G>(&mut self, ahora_ms: i64, mut hay_sitio: F, mut enviar: G) -> usize
    where
        F: FnMut() -> bool,
        G: FnMut(&[u8]) -> bool,
    {
        let mut salieron = 0usize;
        while hay_sitio() {
            let Some(canal) = self.prioridad() else { break };
            let i = canal.indice();
            if !enviar(&self.colas[i].front().expect("no vacía").bytes) {
                break;
            }
            let cuadro = self.colas[i].pop_front().expect("no vacía");
            self.bytes[i] -= cuadro.bytes.len();
            self.desfase_ms[i] = (ahora_ms - cuadro.ts_ms).max(0);
            salieron += 1;
            if salieron >= MAX_CUADROS_POR_PASO {
                break; // un cable que traga sin bajar del margen no es normal
            }
        }
        salieron
    }

    /// Bytes encolados pendientes de entregar.
    pub fn pendiente(&self) -> usize {
        self.bytes.iter().sum()
    }

    /// Cuántos cuadros hay encolados en un canal (pruebas y pantalla).
    pub fn encolados(&self, canal: Canal) -> usize {
        self.colas[canal.indice()].len()
    }

    pub fn vacia(&self) -> bool {
        self.colas.iter().all(|c| c.is_empty())
    }

    /// Se tira todo (cierre de conexión: lo que no salió ya no tiene sentido).
    ///
    /// Se borra **todo**, desfases y contadores incluidos: un `desfase_ms` o un
    /// `descartados` de la sesión anterior, pintados sobre una cola recién
    /// vaciada, hacen que alguien descarte una medición buena. La cuenta es por
    /// sesión; la sesión nueva empieza limpia.
    pub fn limpiar(&mut self) {
        for (i, c) in self.colas.iter_mut().enumerate() {
            c.clear();
            self.bytes[i] = 0;
            self.descartados[i] = 0;
            self.desfase_ms[i] = 0;
        }
        self.tel_dropped = 0;
    }

    pub fn estado(&self) -> EstadoCola {
        let por_canal: [EstadoCanal; N_CANALES] = std::array::from_fn(|i| EstadoCanal {
            encolados: self.colas[i].len() as u32,
            bytes: self.bytes[i],
            descartados: self.descartados[i],
            desfase_ms: self.desfase_ms[i],
        });
        EstadoCola {
            pendiente_bytes: self.pendiente(),
            en_vuelo_bytes: 0,
            descartados: self.descartados.iter().sum(),
            tel_dropped: self.tel_dropped,
            desfase_ms: self.desfase_ms.iter().copied().max().unwrap_or(0),
            por_canal,
        }
    }
}

// ── Reloj de sesión (AD-6) ─────────────────────────────────────────────────

/// Intercambios por ronda: "offset y RTT por 3 sondas al emparejar y al
/// empezar streaming" (contrato §4).
pub const SONDAS: usize = 3;

/// Una muestra NTP de un intercambio completo, en ms.
///
/// `t1` y `t4` son del reloj de quien pregunta; `t2` y `t3`, del que responde.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct MuestraReloj {
    pub t1: i64,
    pub t2: i64,
    pub t3: i64,
    pub t4: i64,
}

impl MuestraReloj {
    /// Ida y vuelta descontando el tiempo que el otro tardó en contestar.
    pub fn rtt_ms(&self) -> i64 {
        ((self.t4 - self.t1) - (self.t3 - self.t2)).max(0)
    }

    /// Cuánto va por delante el reloj del otro, en ms (NTP: `theta`).
    pub fn desfase_ms(&self) -> i64 {
        ((self.t2 - self.t1) + (self.t3 - self.t4)) / 2
    }
}

/// La sonda que hay que emitir: `clock_probe {t1}`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sonda {
    pub t1: i64,
}

/// Qué pasó con una respuesta recibida.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Veredicto {
    /// Encajaba con la sonda en vuelo: hay muestra.
    Tomada,
    /// No encaja con la sonda en vuelo (llegó después de otra): se ignora y no
    /// toca la media.
    Tardia,
    /// La ronda ya tiene sus tres muestras.
    RondaCompleta,
}

/// Reloj de una sesión: la ronda de tres intercambios y la muestra de la
/// sesión (la de menor RTT).
///
/// Los dos extremos miden a la vez y por su cuenta: cada uno tiene su reloj y
/// no hay ningún mensaje de «reporte» en el contrato, así que cada extremo
/// pregunta y se queda con sus propias muestras. Como mucho hay una sonda en
/// vuelo por extremo, y por eso la respuesta se reconoce por su `t1`.
#[derive(Debug, Clone, Default)]
pub struct RelojSesion {
    muestras: Vec<MuestraReloj>,
    /// `t1` de la sonda en vuelo (sólo una a la vez).
    en_vuelo: Option<i64>,
    ultimo_t1: i64,
}

impl RelojSesion {
    pub fn nuevo() -> Self {
        Self::default()
    }

    /// Siguiente sonda de la ronda, si toca: menos de tres muestras y ninguna
    /// en vuelo.
    ///
    /// `t1` se mantiene **estrictamente creciente** aunque el reloj no haya
    /// avanzado un milisegundo entre la respuesta anterior y ésta: si dos
    /// sondas compartieran `t1`, una respuesta tardía de la primera encajaría
    /// con la segunda y metería una muestra falsa en la media.
    pub fn siguiente_sonda(&mut self, ahora_ms: i64) -> Option<Sonda> {
        if self.en_vuelo.is_some() || self.muestras.len() >= SONDAS {
            return None;
        }
        let t1 = ahora_ms.max(self.ultimo_t1 + 1);
        self.ultimo_t1 = t1;
        self.en_vuelo = Some(t1);
        Some(Sonda { t1 })
    }

    /// Procesa una `clock_reply`. Devuelve el veredicto y, si la ronda sigue
    /// abierta, la siguiente sonda que hay que mandar.
    pub fn recibir(&mut self, t1: i64, t2: i64, t3: i64, ahora_ms: i64) -> (Veredicto, Option<Sonda>) {
        if self.muestras.len() >= SONDAS {
            return (Veredicto::RondaCompleta, None);
        }
        match self.en_vuelo {
            Some(pendiente) if pendiente == t1 => {}
            _ => return (Veredicto::Tardia, None),
        }
        if t3 < t2 {
            // El otro dice que contestó antes de recibir: no es una medición,
            // es un fallo en su extremo. Se tira igual que la muestra con el
            // reloj retrocedido: aquí no se publica nada que no cuadre.
            return (Veredicto::Tardia, None);
        }
        if ahora_ms < t1 {
            // El reloj de pared retrocedió entre la sonda y la respuesta (un
            // salto de sincronización, por ejemplo). El RTT saldría 0 por el
            // `max(0)` de `rtt_ms` y el offset publicado sería inventado: mejor
            // tirar la muestra, que es lo que se hace con todo lo que no cuadra.
            return (Veredicto::Tardia, None);
        }
        self.en_vuelo = None;
        self.muestras.push(MuestraReloj {
            t1,
            t2,
            t3,
            t4: ahora_ms,
        });
        let siguiente = self.siguiente_sonda(ahora_ms);
        (Veredicto::Tomada, siguiente)
    }

    /// La muestra de la sesión: la de menor RTT (la menos contaminada por
    /// colas y por el sistema).
    pub fn mejor(&self) -> Option<MuestraReloj> {
        self.muestras
            .iter()
            .copied()
            .min_by_key(|m| m.rtt_ms())
    }

    pub fn desfase_ms(&self) -> i64 {
        self.desfase_medido().unwrap_or(0)
    }

    /// El desfase distinguiendo «medido 0» de «aún sin muestra»: para quien
    /// publica un retardo (2.5) la diferencia es la que evita enseñar un número
    /// que parece medido y no lo está.
    pub fn desfase_medido(&self) -> Option<i64> {
        self.mejor().map(|m| m.desfase_ms())
    }

    pub fn rtt_ms(&self) -> i64 {
        self.mejor().map(|m| m.rtt_ms()).unwrap_or(0)
    }

    pub fn muestras(&self) -> usize {
        self.muestras.len()
    }

    pub fn completa(&self) -> bool {
        self.muestras.len() >= SONDAS
    }

    pub fn en_vuelo(&self) -> Option<i64> {
        self.en_vuelo
    }

    /// Ronda nueva (al empezar streaming, §4): se tira lo medido y se vuelve a
    /// preguntar. Lo que hubiera en vuelo de la ronda anterior queda huérfano y
    /// su respuesta llegará tarde: se ignora sola.
    pub fn reiniciar(&mut self) {
        self.muestras.clear();
        self.en_vuelo = None;
    }

    /// JSON para la pantalla (`offset`/`rtt` de la sesión).
    pub fn json(&self) -> String {
        // `sondas` va en el documento para que ninguna pantalla fije el número
        // de la ronda a mano: si mañana son cinco, las dos se enteran solas.
        format!(
            "{{\"offset_ms\":{},\"rtt_ms\":{},\"muestras\":{},\"sondas\":{},\"completa\":{}}}",
            self.desfase_ms(),
            self.rtt_ms(),
            self.muestras(),
            SONDAS,
            self.completa()
        )
    }
}

// ── Medidor de ritmo (banco de carga, spec 2.4) ────────────────────────────

/// Mide el espaciado de una tanda de cuadros con contador (`n`) al recibirlos:
/// es lo que se lee en el diseñador cuando el teléfono encharca una cola, y lo
/// que 2.5 usará para `ticks_perdidos`.
#[derive(Debug, Clone, Default)]
pub struct Ritmo {
    ultimo_ts: Option<i64>,
    ultimo_n: Option<u64>,
    ultima_sep_ms: i64,
    max_sep_ms: i64,
    suma_sep_ms: i64,
    separaciones: u64,
    cuadros: u64,
    perdidos: u64,
}

impl Ritmo {
    pub fn nuevo() -> Self {
        Self::default()
    }

    /// Anota la llegada de un cuadro y devuelve el espaciado desde el anterior
    /// (0 en el primero).
    pub fn anotar(&mut self, ahora_ms: i64, n: u64) -> i64 {
        if let Some(prev) = self.ultimo_n {
            if n <= prev {
                // El productor volvió a empezar la numeración: tanda nueva del
                // banco, o sesión nueva sobre el mismo receptor. El hueco hasta
                // aquí no pertenece a esta medición, así que se empieza de cero
                // en vez de contarlo como un hueco dentro de la tanda.
                *self = Self::default();
            }
        }
        let sep = match self.ultimo_ts {
            Some(ts) => (ahora_ms - ts).max(0),
            None => 0,
        };
        if let Some(prev) = self.ultimo_n {
            // Huecos en la numeración = cuadros que no llegaron (el tick no se
            // descarta, así que señalar el hueco es obligatorio).
            if n > prev + 1 {
                self.perdidos += n - prev - 1;
            }
        }
        if self.ultimo_ts.is_some() {
            self.ultima_sep_ms = sep;
            self.max_sep_ms = self.max_sep_ms.max(sep);
            self.suma_sep_ms += sep;
            self.separaciones += 1;
        }
        self.ultimo_ts = Some(ahora_ms);
        self.ultimo_n = Some(n);
        self.cuadros += 1;
        sep
    }

    pub fn cuadros(&self) -> u64 {
        self.cuadros
    }

    pub fn perdidos(&self) -> u64 {
        self.perdidos
    }

    pub fn ultima_sep_ms(&self) -> i64 {
        self.ultima_sep_ms
    }

    pub fn max_sep_ms(&self) -> i64 {
        self.max_sep_ms
    }

    /// Media del espaciado (0 mientras no haya dos cuadros).
    pub fn media_sep_ms(&self) -> i64 {
        if self.separaciones == 0 {
            0
        } else {
            self.suma_sep_ms / self.separaciones as i64
        }
    }

    pub fn json(&self) -> String {
        format!(
            "{{\"cuadros\":{},\"perdidos\":{},\"ultima_sep_ms\":{},\"max_sep_ms\":{},\"media_sep_ms\":{}}}",
            self.cuadros,
            self.perdidos,
            self.ultima_sep_ms,
            self.max_sep_ms,
            self.media_sep_ms()
        )
    }
}

// ══════════════════════════════════════════════════════════════════════════
// Pruebas: la cola es la regla de hierro y se prueba sin sockets
// ══════════════════════════════════════════════════════════════════════════

#[cfg(test)]
mod pruebas {
    use super::*;
    use crate::enlace::canal::quadro::encuadrar;
    use crate::enlace::canal::TipoCtl;

    fn pendiente(canal: Canal, n: u32, carga: usize, ts_ms: i64) -> Pendiente {
        let bytes = encuadrar(TipoCtl::Relleno, canal, n, &vec![b'x'; carga]);
        Pendiente::nuevo(canal, n, bytes, ts_ms)
    }

    /// AC 1 de 2.4: con el espejo al borde de los 8 MB, un tick sale antes que
    /// CUALQUIER cuadro de espejo, tel o file.
    #[test]
    fn el_tick_sale_antes_que_ocho_megas_de_espejo() {
        let mut cola = ColaEmision::nueva();
        let mut n = 0u32;
        // 8 MB de espejo en trozos de 16 KB.
        while cola.pendiente() + TROZO_MAX + CABECERA_LEN <= TOPE_MIRROR {
            cola.encolar(pendiente(Canal::Mirror, n, TROZO_MAX, 1_000), 1_000)
                .expect("el espejo cabe");
            n += 1;
        }
        cola.encolar(pendiente(Canal::Tel, n, 1_000, 1_000), 1_000).expect("tel");
        cola.encolar(pendiente(Canal::File, n, 1_000, 1_000), 1_000).expect("file");
        assert!(cola.pendiente() > 7 * (1 << 20), "hay cola de verdad");
        // Y ahora el tick, con la cola de espejo llena.
        cola.encolar(pendiente(Canal::Tick, n, 40, 1_000), 1_000).expect("tick");

        let primero = cola.siguiente(1_000).expect("algo hay");
        assert_eq!(primero.canal, Canal::Tick, "el tick sale el primero");
        // Detrás, el orden del contrato: ctl > tel > file > mirror.
        let mut vistos = Vec::new();
        while let Some(e) = cola.siguiente(1_000) {
            if vistos.last() != Some(&e.canal) {
                vistos.push(e.canal);
            }
        }
        assert_eq!(
            vistos,
            vec![Canal::Tel, Canal::File, Canal::Mirror],
            "prioridad respetada: nada de espejo antes que tel/file"
        );
    }

    /// `tick` y `ctl` no descartan NUNCA: el primero avisa con error (enlace
    /// muerto), el segundo es error de protocolo.
    #[test]
    fn tick_y_ctl_no_se_descartan() {
        let mut cola = ColaEmision::nueva();
        let mut metidos = 0usize;
        loop {
            match cola.encolar(pendiente(Canal::Tick, metidos as u32, TROZO_MAX, 0), 0) {
                Ok(()) => metidos += 1,
                Err(e) => {
                    assert_eq!(e, ErrorEmision::TickDesbordado { bytes: cola.pendiente() });
                    break;
                }
            }
        }
        assert!(metidos > 32, "el tope no es un cuadro");
        assert_eq!(cola.estado().por_canal[Canal::Tick.indice()].descartados, 0);
        assert_eq!(cola.encolados(Canal::Tick), metidos, "nada se tiró");

        let mut cola = ColaEmision::nueva();
        let mut metidos = 0usize;
        loop {
            match cola.encolar(pendiente(Canal::Ctl, metidos as u32, TROZO_MAX, 0), 0) {
                Ok(()) => metidos += 1,
                Err(e) => {
                    assert!(matches!(e, ErrorEmision::CtlDesbordado { .. }), "{e:?}");
                    break;
                }
            }
        }
        assert_eq!(cola.encolados(Canal::Ctl), metidos, "ctl tampoco se tira");
    }

    /// AC 2: la cola de espejo llena tira el MÁS ANTIGUO, cuenta los
    /// descartados y declara el desfase; la conexión sigue viva (nadie cierra
    /// por lleno).
    #[test]
    fn el_espejo_lleno_tira_el_mas_antiguo_y_declara_el_desfase() {
        let mut cola = ColaEmision::nueva();
        let mut n = 0u32;
        while cola.pendiente() + TROZO_MAX + CABECERA_LEN <= TOPE_MIRROR {
            cola.encolar(pendiente(Canal::Mirror, n, TROZO_MAX, 500), 500).unwrap();
            n += 1;
        }
        // Uno más, 2 s después: entra tirando el más antiguo (encolado en 500).
        cola.encolar(pendiente(Canal::Mirror, n, TROZO_MAX, 500), 2_500).unwrap();
        let est = cola.estado();
        let mirror = est.por_canal[Canal::Mirror.indice()];
        assert_eq!(mirror.descartados, 1, "se tiró exactamente el más antiguo");
        assert_eq!(est.descartados, 1);
        assert_eq!(est.desfase_ms, 2_000, "y se declara con qué desfase");
        assert!(cola.pendiente() <= TOPE_MIRROR, "nunca por encima del tope");
        // Lo que queda empieza por el segundo (el más antiguo se fue).
        let primero = cola.siguiente(2_500).expect("queda espejo");
        assert_eq!(primero.secuencia, 1, "salió el que seguía, no el tirado");
        // Y el desfase declarado al entregar es el suyo.
        assert_eq!(primero.desfase_ms, 2_000);
    }

    /// `tel` a 4 MB: mismos tiros y además la señal `tel_dropped` del contrato.
    #[test]
    fn tel_se_llena_y_lo_dice() {
        let mut cola = ColaEmision::nueva();
        let mut n = 0u32;
        while cola.estado().tel_dropped == 0 {
            match cola.encolar(pendiente(Canal::Tel, n, TROZO_MAX, 100), 100) {
                Ok(()) => n += 1,
                Err(e) => panic!("tel no debe dar error: {e:?}"),
            }
            assert!(n < 10_000, "la cola de tel no se llenó nunca");
        }
        let est = cola.estado();
        assert!(est.tel_dropped >= 1);
        assert_eq!(est.por_canal[Canal::Tel.indice()].descartados, est.tel_dropped);
        assert!(est.pendiente_bytes <= TOPE_TEL);
        // El JSON que leen las dos pantallas dice lo mismo.
        let j = est.json();
        assert!(j.contains("\"tel_dropped\":"), "{j}");
        assert!(j.contains("\"canal\":\"tel\""), "{j}");
    }

    /// Trozos > 16 KB en mirror/file son error de programación, no de red: el
    /// límite existe para acotar el head-of-line blocking (contrato §3).
    #[test]
    fn trozo_demasiado_grande_no_entra() {
        let mut cola = ColaEmision::nueva();
        let grande = pendiente(Canal::Mirror, 1, TROZO_MAX, 0);
        assert!(cola.encolar(grande, 0).is_ok(), "16 KB justos sí");
        let grande = pendiente(Canal::File, 2, TROZO_MAX + 1, 0);
        assert_eq!(
            cola.encolar(grande, 0),
            Err(ErrorEmision::TrozoDemasiado {
                canal: Canal::File,
                bytes: CABECERA_LEN + TROZO_MAX + 1
            })
        );
        // `ctl` y `tel` no tienen límite de trozo (van por su tope de cola).
        assert!(cola.encolar(pendiente(Canal::Tel, 3, TROZO_MAX * 2, 0), 0).is_ok());
    }

    /// Tres intercambios dejan offset y RTT de sesión, y se queda la muestra de
    /// MENOR RTT (la menos contaminada).
    #[test]
    fn tres_sondas_dejan_el_reloj_de_la_sesion() {
        let mut reloj = RelojSesion::nuevo();
        // Reloj del otro 250 ms por delante; idas y vueltas de 20, 4 y 40 ms.
        let mut ahora = 10_000i64;
        let rtts = [20, 4, 40];
        let mut pendiente = reloj.siguiente_sonda(ahora);
        for rtt in rtts {
            let s = pendiente.expect("toca sonda");
            // El otro sella con su reloj: t2 = t1 + 250 + ida.
            let ida = rtt / 2;
            let t2 = s.t1 + 250 + ida;
            let t3 = t2 + 1; // tardó 1 ms en contestar
            ahora = s.t1 + rtt;
            let (v, siguiente) = reloj.recibir(s.t1, t2, t3, ahora);
            assert_eq!(v, Veredicto::Tomada);
            if reloj.completa() {
                assert!(siguiente.is_none(), "la ronda acaba en 3");
            }
            pendiente = siguiente;
        }
        assert_eq!(reloj.muestras(), SONDAS);
        assert!(reloj.completa());
        // La de 4 ms es la de la sesión: su desfase es el que se publica.
        assert_eq!(reloj.rtt_ms(), 3, "4 ms menos el 1 que tardó el otro");
        // El otro iba 250 ms por delante; el medio milisegundo del redondeo
        // entero (NTP lo parte en dos) cabe.
        assert!((reloj.desfase_ms() - 250).abs() <= 1, "{}", reloj.desfase_ms());
        // Y ya no se piden más.
        assert!(reloj.siguiente_sonda(ahora + 1).is_none());
    }

    /// Una sonda tardía (después de otra) se ignora y no corrompe la media.
    #[test]
    fn la_sonda_tardia_no_corrompe_la_media() {
        let mut reloj = RelojSesion::nuevo();
        let primera = reloj.siguiente_sonda(1_000).expect("sonda");
        // Llega la respuesta de la primera y arranca la segunda.
        let (v, segunda) = reloj.recibir(primera.t1, 1_010, 1_011, 1_020);
        assert_eq!(v, Veredicto::Tomada);
        let segunda = segunda.expect("la segunda sonda");
        assert_ne!(segunda.t1, primera.t1, "dos sondas no comparten t1");
        // Duplicado de la primera, ahora que está en vuelo la segunda.
        let (v, sig) = reloj.recibir(primera.t1, 9_999, 9_999, 9_999);
        assert_eq!(v, Veredicto::Tardia);
        assert!(sig.is_none(), "una tardía no mueve la ronda");
        assert_eq!(reloj.muestras(), 1, "y no entra en la media");
        assert_eq!(reloj.rtt_ms(), 19, "la muestra buena sigue siendo la suya");
        // Respuesta inventada (t1 que no se preguntó): igual de tardía.
        assert_eq!(reloj.recibir(123_456, 0, 0, 0).0, Veredicto::Tardia);
        // La segunda, buena, entra; la tercera cierra la ronda.
        let (v, tercera) = reloj.recibir(segunda.t1, segunda.t1 + 5, segunda.t1 + 6, segunda.t1 + 10);
        assert_eq!(v, Veredicto::Tomada);
        let tercera = tercera.expect("la tercera sonda");
        let (v, ninguna) = reloj.recibir(tercera.t1, tercera.t1 + 5, tercera.t1 + 6, tercera.t1 + 10);
        assert_eq!(v, Veredicto::Tomada);
        assert!(ninguna.is_none(), "tres son las de la ronda");
        assert_eq!(reloj.muestras(), SONDAS);
        // Con la ronda cerrada, una respuesta más no entra en la media.
        assert_eq!(reloj.recibir(tercera.t1, 0, 0, 0).0, Veredicto::RondaCompleta);
    }

    /// `t1` estrictamente creciente aunque el reloj no avance: si no, dos
    /// sondas en el mismo milisegundo se confunden y entra una muestra falsa.
    #[test]
    fn dos_sondas_seguidas_no_comparten_t1() {
        let mut reloj = RelojSesion::nuevo();
        let a = reloj.siguiente_sonda(500).unwrap();
        let (_, b) = reloj.recibir(a.t1, 500, 500, 500);
        let b = b.expect("la siguiente sonda");
        assert!(b.t1 > a.t1, "{} no es mayor que {}", b.t1, a.t1);
    }

    /// Una ronda nueva (al empezar streaming) tira lo medido.
    #[test]
    fn reiniciar_abre_ronda_nueva() {
        let mut reloj = RelojSesion::nuevo();
        let s = reloj.siguiente_sonda(100).unwrap();
        reloj.recibir(s.t1, 100, 100, 100);
        assert_eq!(reloj.muestras(), 1);
        reloj.reiniciar();
        assert_eq!(reloj.muestras(), 0);
        assert!(reloj.siguiente_sonda(200).is_some(), "y se vuelve a preguntar");
    }

    /// El medidor de ritmo: espaciado, máximo y huecos de numeración.
    #[test]
    fn el_ritmo_mide_el_espaciado_y_los_huecos() {
        let mut r = Ritmo::nuevo();
        r.anotar(1_000, 0);
        r.anotar(1_100, 1);
        r.anotar(1_400, 4); // dos cuadros perdidos (2 y 3) y un tirón de 300 ms
        let j = r.json();
        // Se ANALIZA el JSON, no se busca una subcadena: quien consume esto es
        // `JSON.parse` en QML, y un `catch` que lo cambia todo por ceros se
        // traga un documento roto sin que ninguna prueba se entere.
        let v: serde_json::Value = serde_json::from_str(&j).expect("el ritmo es JSON");
        assert_eq!(v["cuadros"], 3);
        assert_eq!(v["perdidos"], 2);
        assert_eq!(r.max_sep_ms(), 300, "300 ms es el hueco que se ve");
        assert_eq!(r.media_sep_ms(), 200);
        assert_eq!(r.ultima_sep_ms(), 300);
    }

    /// Ronda nueva del banco (o sesión nueva): el contador vuelve a empezar. El
    /// hueco hasta ahí no forma parte de la medición, y contarlo inflaría el
    /// `max_sep_ms` que lee el humo.
    #[test]
    fn el_ritmo_empieza_de_cero_cuando_el_productor_reanuda() {
        let mut r = Ritmo::nuevo();
        r.anotar(1_000, 1);
        r.anotar(1_100, 2);
        r.anotar(61_000, 1); // ronda nueva: la numeración vuelve a 1
        assert_eq!(r.cuadros(), 1, "sólo cuenta el cuadro de la ronda nueva");
        assert_eq!(r.max_sep_ms(), 0, "el hueco entre rondas no es un hueco");
        assert_eq!(r.perdidos(), 0);
    }

    // ── La puerta de contrapresión (razón de ser de la historia) ──────────

    /// Con el búfer del socket lleno no sale NADA. Si esto se rompe, la cola
    /// vuelve a volcarse entera en Qt y el tick queda detrás de megas (SM-4).
    #[test]
    fn con_el_bufer_lleno_no_sale_ni_un_tick() {
        let mut cola = ColaEmision::nueva();
        cola.encolar(pendiente(Canal::Tick, 0, 100, 1_000), 1_000).expect("tick");
        cola.encolar(pendiente(Canal::Mirror, 1, 1_000, 1_000), 1_000).expect("mirror");
        let antes = cola.pendiente();
        let salieron = cola.vaciar_con(1_000, || false, |_| true);
        assert_eq!(salieron, 0, "sin sitio no se saca nada");
        assert_eq!(cola.pendiente(), antes, "y la cola no se toca");
    }

    /// Un cuadro que el cable rechaza **sigue en su cola**: `tick` y `ctl` no se
    /// descartan nunca, y perderlos sin contador es peor que enviarlos tarde.
    #[test]
    fn un_cuadro_que_el_cable_rechaza_no_se_pierde() {
        let mut cola = ColaEmision::nueva();
        cola.encolar(pendiente(Canal::Ctl, 0, 200, 1_000), 1_000).expect("ctl");
        let salieron = cola.vaciar_con(1_000, || true, |_| false);
        assert_eq!(salieron, 0);
        assert_eq!(cola.encolados(Canal::Ctl), 1, "el ctl sigue esperando");
        assert_eq!(cola.estado().descartados, 0, "y no se cuenta como descartado");
        // Con el cable otra vez despejado, sale lo mismo que no salió.
        let salieron = cola.vaciar_con(2_000, || true, |_| true);
        assert_eq!(salieron, 1);
        assert!(cola.vacia());
    }

    /// La puerta alterna: es lo que hace el `bytesWritten` real. Se comprueba
    /// que el número de cuadros entregados depende del sitio, no de la cola.
    #[test]
    fn la_cola_saca_lo_que_cabe_y_vuelve_cuando_hay_sitio() {
        let mut cola = ColaEmision::nueva();
        for n in 0..10 {
            cola.encolar(pendiente(Canal::Mirror, n, 1_000, 1_000), 1_000).expect("mirror");
        }
        // Un paso con sitio para tres cuadros.
        let sitio = std::cell::Cell::new(3usize);
        let salieron = cola.vaciar_con(1_000, || sitio.get() > 0, |_| {
            sitio.set(sitio.get() - 1);
            true
        });
        assert_eq!(salieron, 3);
        assert_eq!(cola.encolados(Canal::Mirror), 7);
        // Y sin sitio, el siguiente paso no avanza aunque queden siete.
        assert_eq!(cola.vaciar_con(1_000, || false, |_| true), 0);
    }

    /// Un cuadro mayor que el tope del canal no entra ni con la cola vacía: la
    /// invariante `bytes ≤ tope` la debe esta cola, no el hecho de que el códec
    /// corte la carga a 64 KiB.
    #[test]
    fn un_cuadro_mayor_que_el_tope_no_cabe() {
        let mut cola = ColaEmision::nueva();
        // Cuadro construido a mano, sin pasar por `encuadrar`: aquí lo que se
        // prueba es la regla de la cola, no la del códec (que ya corta a 64 KiB).
        let grande = Pendiente {
            canal: Canal::Tel,
            secuencia: 0,
            bytes: vec![0u8; TOPE_TEL + 1],
            ts_ms: 0,
        };
        assert_eq!(
            cola.encolar(grande, 0),
            Err(ErrorEmision::TrozoDemasiado {
                canal: Canal::Tel,
                bytes: TOPE_TEL + 1,
            })
        );
        assert_eq!(cola.pendiente(), 0, "y no quedó nada dentro");
    }

    /// El reloj del par atrasa entre la sonda y la respuesta, o dice que
    /// contestó antes de recibir (`t3 < t2`): las dos son basura y no entran en
    /// la media de la sesión.
    #[test]
    fn una_respuesta_con_t3_antes_que_t2_no_vale() {
        let mut reloj = RelojSesion::nuevo();
        let s = reloj.siguiente_sonda(10_000).expect("sonda");
        let (v, _) = reloj.recibir(s.t1, 10_010, 10_005, 10_020);
        assert_eq!(v, Veredicto::Tardia);
        assert_eq!(reloj.muestras(), 0);
    }

    /// Cierre de conexión: el estado publicado no puede seguir contando la
    /// sesión anterior (un desfase viejo pintado sobre una cola vacía hace
    /// desechar una medición buena).
    #[test]
    fn limpiar_deja_el_estado_realmente_a_cero() {
        let mut cola = ColaEmision::nueva();
        let mut n = 0u32;
        // Llenar `tel` hasta que descarte, y dejar un desfase declarado.
        while cola.encolar(pendiente(Canal::Tel, n, TROZO_MAX, 1_000), 1_000).is_ok() {
            n += 1;
            if n > 4_000 {
                break;
            }
        }
        cola.siguiente(9_000).expect("algo salió");
        let antes = cola.estado();
        assert!(antes.descartados > 0, "el caso tiene descartes");
        cola.limpiar();
        let despues = cola.estado();
        assert_eq!(despues.pendiente_bytes, 0);
        assert_eq!(despues.descartados, 0, "los descartes son por sesión");
        assert_eq!(despues.tel_dropped, 0);
        assert_eq!(despues.desfase_ms, 0, "sin desfases heredados");
    }

    /// Los tres JSON que leen las pantallas tienen que ser documentos válidos:
    /// `PreferencesPanel.qml` los analiza y, si algo no parsea, pinta ceros sin
    /// decir nada. Una aserción por subcadena no se entera de eso.
    #[test]
    fn los_tres_json_de_estado_parsean() {
        let mut cola = ColaEmision::nueva();
        cola.encolar(pendiente(Canal::Tick, 0, 100, 1_000), 1_000).expect("tick");
        let mut est = cola.estado();
        est.en_vuelo_bytes = 4_096;
        let v: serde_json::Value = serde_json::from_str(&est.json()).expect("estado es JSON");
        assert_eq!(v["pendiente_bytes"], 100 + CABECERA_LEN as usize);
        assert_eq!(v["en_vuelo_bytes"], 4_096, "lo que aún no tragó el cable");
        assert_eq!(v["canales"].as_array().map(|a| a.len()), Some(N_CANALES));
        assert_eq!(v["canales"][0]["canal"], "tick");

        let mut reloj = RelojSesion::nuevo();
        let s = reloj.siguiente_sonda(1_000).expect("sonda");
        reloj.recibir(s.t1, 1_010, 1_012, 1_020);
        let v: serde_json::Value = serde_json::from_str(&reloj.json()).expect("reloj es JSON");
        assert_eq!(v["muestras"], 1);
        // (t4 - t1) - (t3 - t2) = 20 - 2: lo que el otro tardó no cuenta como
        // viaje.
        assert_eq!(v["rtt_ms"], 18);

        let mut r = Ritmo::nuevo();
        r.anotar(0, 1);
        let v: serde_json::Value = serde_json::from_str(&r.json()).expect("ritmo es JSON");
        assert_eq!(v["cuadros"], 1);
    }

    /// El reloj de pared retrocede (un salto de sincronización) entre la sonda y
    /// la respuesta: la muestra se tira, no se publica un offset inventado.
    #[test]
    fn un_reloj_que_retrocede_no_deja_offset_falso() {
        let mut reloj = RelojSesion::nuevo();
        let s = reloj.siguiente_sonda(10_000).expect("sonda");
        let (v, siguiente) = reloj.recibir(s.t1, 10_010, 10_012, 9_000);
        assert_eq!(v, Veredicto::Tardia, "ahora < t1 no es una medición");
        assert!(siguiente.is_none(), "y no se encadena otra sonda");
        assert_eq!(reloj.muestras(), 0);
        assert_eq!(reloj.desfase_ms(), 0, "nada que publicar");
    }
}
