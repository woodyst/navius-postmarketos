//! Streaming de ticks en vivo (spec 2.5, CONTRATO-CANAL §4): la emisión, el
//! anclaje de la tanda, el recuento de huecos, el retardo y el progreso de
//! sesión. **Aquí están todas las decisiones** (AD-14); los armazones —el
//! diseñador y `sim_canal.rs`— sólo mueven bytes y enchufan señales a Qt.
//!
//! Las tres reglas que no se pueden repartir por ahí:
//!
//! 1. **Anclaje (D3).** Al pulsar «Emitir» la secuencia se ancla al instante
//!    actual, no al `t_ms` del modelo: el tick 0 va `PRE_BUFFER_MS` por delante
//!    del reloj del móvil y los demás guardan el espaciado del modelo. Por eso
//!    da igual que la traza se generara hace ratos y sus instantes UTC estén
//!    vencidos — nunca se emite «de golpe» media traza.
//! 2. **Quién decide qué (D4).** [`EmisorTicks`] (diseñador) dice qué toca
//!    emitir en cada latido de 10 ms y lleva su contador; [`ReceptorTicks`]
//!    (móvil) decide la base, detecta huecos y re-ancla. El armazón no suma ni
//!    compara `n` por su cuenta.
//! 3. **El hueco es pérdida, no protocolo roto.** Un salto en `n` se declara en
//!    `session_progress.ticks_perdidos` y lo que llegó se entrega igual. No se
//!    inventa ni se congela un tick para taparlo (contrato §5).
//!
//! El tick **nunca se descarta ni se agrupa** (SM-C3): desbordar la cola `tick`
//! es `ErrorEmision::TickDesbordado` y corta la sesión, que es la regla de
//! [`super::emision`] y aquí sólo se usa.
//!
//! El reloj que manda es el del móvil: [`ReceptorTicks`] sella con él (el `t_ms`
//! que come `SimGpsFeed` es relativo al ancla del feed). El offset de 2.4 es
//! información —sirve para descontar el viaje del retardo—, nunca un sustituto
//! del reloj del dispositivo.

use serde::{Deserialize, Serialize};

/// Antelación mínima con la que un tick tiene que estar en el móvil antes de su
/// entrega (contrato §4: «pre-buffer de 2 s mínimo»; §5: «si el buffer se
/// agota, NO se inventan ni congelan ticks»).
pub const PRE_BUFFER_MS: i64 = 2_000;

/// Colchón de un plan nacido de un **control** (2.6 D4): `speed` o `seek` tiran
/// el plan viejo y el primero del ritmo nuevo no puede esperar los 2 s del
/// contrato (ningún control debe parecer roto), pero 0 ms deja cada entrega a
/// merced del jitter del cable: con la cola vacía un pico de 20 ms se ve como un
/// hueco y el feed se declara `pausado_por_cola`. 400 ms son 4 ticks a 1×.
pub const PRE_BUFFER_CONTROL_MS: i64 = 400;

/// Velocidades de reproducción admitidas (historia 2.6, AC: 1×, 1,5× y 2×).
/// Fuera de la lista es `control_rechazado`, no un ritmo nuevo a medias: ampliar
/// el conjunto es un cambio de contrato.
pub const VELOCIDADES_X100: [u32; 3] = [100, 150, 200];

/// Cada cuánto manda el teléfono un `session_progress` (contrato §4: ~1 s).
/// Más a menudo sería señal por segundo para toda la interfaz por un dato que
/// el humano lee de un vistazo; menos, y una emisión parada tardaría en notarse.
pub const PROGRESO_CADA_MS: i64 = 1_000;

/// Cuántos `n` de hueco se listan en el progreso. La lista crece con la
/// longitud de la sesión y viaja por `ctl` —que no se descarta y no se puede
/// dejar crecer sin tope—, así que se listan los primeros y el total va aparte
/// en `perdidos_total`.
pub const MAX_PERDIDOS_LISTA: usize = 64;

/// El retardo que se publica cuando **no** se puede medir: o no ha llegado aún
/// un tick con `t_emit_ms`, o la ronda de sondas de reloj (2.4) no ha dado
/// muestra. Publicar 0 sería inventarse un cable perfecto.
pub const RETARDO_SIN_MEDIR: i64 = -1;

/// Máximo de ticks que [`EmisorTicks::vencer`] devuelve en UN latido de 10 ms.
/// No es un descarte: lo que no cabe sale en el latido siguiente, tarde pero en
/// orden y sin agrupar (SM-C3). Es el freno ante un reloj de emisión que
/// adelantó de golpe, para que un latido no encole una traza entera.
pub const VENCER_MAX_POR_LATIDO: usize = 256;

/// Informas de `session_progress` que se mandan con el contador del feed sin
/// mover, después de `emision_fin`, antes de dar por agotada la cola. Con uno
/// solo bastaría para quedarse corto: el contador se sondea y puede ir un
/// informe por detrás.
pub const INFORMES_QUIETO: u32 = 2;

/// Entradas del plan que el receptor recuerda para traducir «ticks entregados
/// por el feed» a `n`. Una sesión de horas a 10 Hz no puede hacer crecer una
/// lista sin tope en el hilo de la interfaz: se guardan las últimas y, si el
/// contador del feed señala más atrás de lo recordado, se publica `ultimo_n`
/// (lo último que sí se sabe) en vez de un `n` inventado.
pub const MAX_PLAN_ENTREGAS: usize = 8_192;

// ══════════════════════════════════════════════════════════════════════════
// Lo que viaja
// ══════════════════════════════════════════════════════════════════════════

/// Un tick de streaming: los campos del contrato §4 (`n`, `t_modelo_ms`, `lat`,
/// `lon`, `spd_ms`, `acc_m`, `ok`) más un campo extra (D2) que no rompe a quien
/// no lo conozca.
///
/// Va **sólo** por `Canal::Tick` (tipo 14). `n` es secuencial y lo pone el
/// emisor: es lo que permite al receptor contar los huecos sin adivinar.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Tick {
    /// Número de secuencia de la tanda (0, 1, 2…). Los saltos son pérdida.
    pub n: u64,
    /// Instante del modelo (ms UTC de la traza generada). **No** es un instante
    /// de entrega: en el móvil manda su reloj con el anclaje de D3.
    pub t_modelo_ms: i64,
    pub lat: f64,
    pub lon: f64,
    /// Velocidad declarada en m/s (en el canal; el modelo la lleva en km/h).
    pub spd_ms: f64,
    /// Precisión declarada (m).
    pub acc_m: f64,
    /// Cobertura: `false` es el tick «sin fix» de la traza (hueco de cobertura).
    pub ok: bool,
    /// Reloj de pared del **diseñador** al encolarlo (D2). Sirve para medir el
    /// retardo de emisión descontando el offset de 2.4, sin depender de que los
    /// dos relojes estén en hora. Un receptor que no lo conozca lo ignora.
    #[serde(default)]
    pub t_emit_ms: i64,
}

impl Tick {
    /// El tick del modelo, ya en las unidades del cable. `v_kmh` es lo que trae
    /// la cinemática; el contrato pide m/s.
    pub fn nuevo(
        n: u64,
        t_modelo_ms: i64,
        lat: f64,
        lon: f64,
        v_kmh: f64,
        acc_m: f64,
        ok: bool,
    ) -> Self {
        Tick {
            n,
            t_modelo_ms,
            lat,
            lon,
            spd_ms: v_kmh / 3.6,
            acc_m,
            ok,
            t_emit_ms: 0,
        }
    }

    /// Tick de streaming a partir de lo que produce el generador: velocidad en
    /// km/h (la unidad del diseñador) convertida a m/s (la del contrato), y `n`
    /// puesto por quien monta la tanda. Existe aquí y no en la capa Qt (AD-14)
    /// para que la conversión y las unidades del contrato cambien en un sitio.
    pub fn desde_modelo(
        n: u64,
        t_modelo_ms: i64,
        lat: f64,
        lon: f64,
        kmh: f64,
        acc_m: f64,
        ok: bool,
    ) -> Self {
        let mut t = Tick::nuevo(n, t_modelo_ms, lat, lon, 0.0, acc_m, ok);
        t.spd_ms = kmh / 3.6;
        t
    }

    /// La tanda completa en el formato congelado del contrato: es lo que lee el
    /// otro extremo, así que lo escribe rd-core. Lo hace `serde` con las claves
    /// de los campos; reescribir el JSON a mano en otra capa sería tener dos
    /// versiones de la verdad.
    pub fn tanda_json(ticks: &[Tick]) -> Result<String, serde_json::Error> {
        serde_json::to_string(ticks)
    }

    /// Instante de entrega en el reloj del feed: la distancia en la traza desde la
    /// base del plan, **dividida por el factor de reproducción**, más el colchón.
    /// El primer tick de una tanda cae exactamente en el colchón:
    /// [`PRE_BUFFER_MS`] si el plan nació de «Emitir»,
    /// [`PRE_BUFFER_CONTROL_MS`] si nació de un control (2.6 D4).
    ///
    /// Lo del factor es lo que hace que un `2×` se note en el puerto y no sólo en
    /// el cable. El diseño de 2.6 decía «se reescala a la salida», y el emisor lo
    /// hacía: sueltar los ticks a la mitad de espaciado y con `spd_ms × 2`. Pero el
    /// móvil planifica sobre los `t_modelo` del payload, que son los de la traza
    /// original: el 22/11 la medida lo dejó en evidencia —el teléfono recibía 20
    /// ticks/s y entregaba 10—, con lo que el coche seguía andando igual de despacio
    /// y la cola del feed crecía sin techo. El factor viaja en el cuadro de la
    /// orden, no en el `tick`: el payload sigue contando la verdad de la traza.
    ///
    /// El colchón NO se escala: es tiempo de cable y de re-lojeo, no de traza.
    pub fn t_feed_ms(&self, base_modelo_ms: i64, colchon_ms: i64, factor_x100: u32) -> i64 {
        let ritmo = factor_x100.max(1) as i64;
        let traza = self.t_modelo_ms.saturating_sub(base_modelo_ms);
        // Medio ritmo dentro de la división para que un factor que no divide justo
        // (1,5×) no pierda un ms por tick y el plan se vaya quedando atrás.
        (traza * 100 + ritmo / 2) / ritmo + colchon_ms
    }

    /// La forma que come `SimGpsFeed` (`{t_ms, lat, lon, kmh, acc, has_fix}`):
    /// el feed es el único que sabe de su formato y aquí no se inventa otro.
    fn a_feed(&self, base_modelo_ms: i64, colchon_ms: i64, factor_x100: u32) -> String {
        format!(
            "{{\"t_ms\":{},\"lat\":{},\"lon\":{},\"kmh\":{},\"acc\":{},\"has_fix\":{}}}",
            self.t_feed_ms(base_modelo_ms, colchon_ms, factor_x100),
            self.lat,
            self.lon,
            self.spd_ms * 3.6,
            self.acc_m,
            self.ok
        )
    }

    /// La tanda de UN tick en el formato del feed. El feed come listas (una
    /// tanda puede traer varios), así que aquí se envuelve: mandarle el objeto
    /// suelto es una tanda vacía para él y el tick se perdería sin ruido.
    fn tanda_feed(&self, base_modelo_ms: i64, colchon_ms: i64, factor_x100: u32) -> String {
        format!("[{}]", self.a_feed(base_modelo_ms, colchon_ms, factor_x100))
    }

    /// Un tick que no se puede entregar sin envenenar la navegación (NaN,
    /// coordenadas imposibles) se rechaza **antes** de tocar el feed: el
    /// receptor declara el fallo y el plan que tenía se queda como estaba.
    fn validar(&self) -> Result<(), String> {
        if !self.lat.is_finite() || !(-90.0..=90.0).contains(&self.lat) {
            return Err(format!("lat fuera de rango: {}", self.lat));
        }
        if !self.lon.is_finite() || !(-180.0..=180.0).contains(&self.lon) {
            return Err(format!("lon fuera de rango: {}", self.lon));
        }
        if !self.spd_ms.is_finite() || self.spd_ms < 0.0 {
            return Err(format!("spd_ms fuera de rango: {}", self.spd_ms));
        }
        // -1 es el centinela de «precisión desconocida» del hardware, y el feed
        // lo entiende; por debajo de eso no es una medida.
        if !self.acc_m.is_finite() || self.acc_m < -1.0 {
            return Err(format!("acc_m fuera de rango: {}", self.acc_m));
        }
        // ±4148 años: fuera de ahí no es un instante, es un desbordamiento.
        // `unsigned_abs`, no `abs`: `i64::MIN` es un valor que serde acepta y
        // `abs` sobre él desborda (pánico en debug, negativo en release y el
        // tick se colaría como válido).
        if self.t_modelo_ms.unsigned_abs() > 400_000_000_000_000 {
            return Err(format!("t_modelo_ms fuera de rango: {}", self.t_modelo_ms));
        }
        Ok(())
    }
}

// Replanificar un plan local (3.4, FR-21)
// ══════════════════════════════════════════════════════════════════════════

/// Los dos campos de un tick que el ritmo toca: cuándo vence y a qué
/// velocidad va el coche. El resto del tick (lat, lon, precisión, cobertura)
/// viaja intacto: el replanificador sólo reescala el tiempo y la velocidad
/// declarada (FR-21).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Punto {
    pub t_ms: i64,
    pub kmh: f64,
}

/// Los factores que existen: 1×, 1,5× y 2×, en centécimas. Fuera de esta
/// lista no hay orden (2.6 D9, y la 3.4 D2 dice lo mismo para el control
/// local): rechazar, no redondear a lo más cercano.
pub const FACTORES_X100: [u32; 3] = [100, 150, 200];

/// Reescala `puntos` alrededor de `base_ms` por `factor_x100`, con el mismo
/// redondeo que [`Tick::t_feed_ms`] (medio ritmo dentro de la división, para
/// que 1,5× no pierda un ms por tick y el plan se vaya quedando atrás) y la
/// misma regla de la velocidad declarada: `kmh × factor`.
///
/// El mecanismo es el mismo que el del control remoto —allí lo aplica el
/// emisor al reescalar la tanda, aquí lo aplica el feed al plan que tiene
/// cargado— para que no puedan haber dos interpretaciones del ritmo (FR-21).
/// `base_ms` es el instante del plan desde el que se reescala: lo que hay
/// delante de él no se toca.
pub fn replanificar(puntos: &[Punto], factor_x100: u32, base_ms: i64) -> Result<Vec<Punto>, String> {
    if !FACTORES_X100.contains(&factor_x100) {
        return Err(format!("factor fuera de {{1, 1,5, 2}}: {}", factor_x100));
    }
    let ritmo = factor_x100 as i64;
    Ok(puntos
        .iter()
        .map(|p| Punto {
            t_ms: base_ms + (p.t_ms.saturating_sub(base_ms)).saturating_mul(100)
                .saturating_add(ritmo / 2)
                .div_euclid(ritmo),
            kmh: p.kmh * f64::from(factor_x100) / 100.0,
        })
        .collect())
}

// ══════════════════════════════════════════════════════════════════════════
// El control de la reproducción (2.6)
// ══════════════════════════════════════════════════════════════════════════

/// Las cinco órdenes del contrato (`ctl.op`). Por el cable viajan como texto;
/// `Orden` es lo que queda dentro una vez reconocida.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Orden {
    Pausar,
    Reanudar,
    Velocidad,
    Buscar,
    Parar,
}

impl Orden {
    pub fn nombre(&self) -> &'static str {
        match self {
            Orden::Pausar => "pause",
            Orden::Reanudar => "resume",
            Orden::Velocidad => "speed",
            Orden::Buscar => "seek",
            Orden::Parar => "stop",
        }
    }

    fn desde_nombre(v: &str) -> Option<Self> {
        Some(match v {
            "pause" => Orden::Pausar,
            "resume" => Orden::Reanudar,
            "speed" => Orden::Velocidad,
            "seek" => Orden::Buscar,
            "stop" => Orden::Parar,
            _ => return None,
        })
    }
}

/// Motivo de un rechazo **semántico** (2.6 D9): la orden no era aplicable, la
/// sesión sigue viva y el humano ve por qué. Lo malformado de verdad (JSON roto,
/// el tipo 17 llegando por un canal que no es `ctl`) no pasa por aquí: es
/// `protocolo` y corta, como en 2.3 y 2.4.
///
/// `motivo` es un token estable (una de las constantes `M_*` de `Reproduccion`)
/// y `detalle` lo que hay que decirle a la persona.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rechazo {
    pub motivo: &'static str,
    pub detalle: String,
}

impl Rechazo {
    pub fn nuevo(motivo: &'static str, detalle: impl Into<String>) -> Self {
        Rechazo { motivo, detalle: detalle.into() }
    }
}

impl std::fmt::Display for Rechazo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.motivo, self.detalle)
    }
}

/// La orden de reproducción que viaja por `ctl` (tipo 17). El contrato define
/// `{op, v?, s_m?, t_ms?}`; 2.6 añade `desde_n` (D3), que es lo que permite al
/// móvil tirar lo del ritmo viejo sin tirar por error lo del nuevo.
///
/// Es **el mismo tipo** en las dos puntas: el diseñador se lo aplica a su
/// `EmisorTicks` y manda exactamente eso, así que no puede haber dos
/// interpretaciones del mismo gesto.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Reproduccion {
    /// Texto del contrato: `pause`, `resume`, `speed`, `seek`, `stop`.
    pub op: String,
    /// Factor de reproducción (1, 1,5 o 2). Sólo con `speed`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub v: Option<f64>,
    /// Distancia por la ruta. Sólo la entiende quien tiene la geometría (el
    /// diseñador), que la traduce a `t_ms` antes de mandar (D6).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub s_m: Option<f64>,
    /// Instante **dentro de la traza** (ms desde el primer tick), no un reloj
    /// UTC: un cliente remoto no sabe ni le hace falta saber cuándo se generó.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub t_ms: Option<i64>,
    /// Primer `n` del ritmo nuevo. Con `speed`/`seek` es obligatorio: sin él el
    /// receptor no puede distinguir el ritmo viejo que aún vuela del nuevo.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub desde_n: Option<u64>,
}

impl Reproduccion {
    // Tokens estables del `motivo` del rechazo.
    pub const M_ORDEN: &'static str = "orden_no_soportada";
    pub const M_VELOCIDAD: &'static str = "velocidad_no_soportada";
    pub const M_SEEK_SIN_TIEMPO: &'static str = "seek_sin_tiempo";
    pub const M_FALTA_DESDE_N: &'static str = "falta_desde_n";
    pub const M_SIN_EMISION: &'static str = "no_hay_emision";
    pub const M_NO_EN_PAUSA: &'static str = "no_en_pausa";
    pub const M_EN_PAUSA: &'static str = "ya_en_pausa";
    pub const M_RANGO: &'static str = "fuera_de_rango";

    /// Orden sin argumentos. `desde_n` se pone siempre: es barato y hace que un
    /// receptor pueda aplicarla sin adivinar dónde estaba el emisor.
    pub fn nueva(op: Orden, desde_n: u64) -> Self {
        Reproduccion {
            op: op.nombre().to_string(),
            v: None,
            s_m: None,
            t_ms: None,
            desde_n: Some(desde_n),
        }
    }

    pub fn pausar(desde_n: u64) -> Self {
        Self::nueva(Orden::Pausar, desde_n)
    }

    pub fn reanudar(desde_n: u64) -> Self {
        Self::nueva(Orden::Reanudar, desde_n)
    }

    pub fn parar(desde_n: u64) -> Self {
        Self::nueva(Orden::Parar, desde_n)
    }

    /// `v` viaja como el factor a secas (1.5), que es como lo escribe el contrato.
    pub fn velocidad(v_x100: u32, desde_n: u64) -> Self {
        Reproduccion {
            v: Some(v_x100 as f64 / 100.0),
            ..Self::nueva(Orden::Velocidad, desde_n)
        }
    }

    pub fn buscar_ms(t_ms: i64, desde_n: u64) -> Self {
        Reproduccion {
            t_ms: Some(t_ms),
            ..Self::nueva(Orden::Buscar, desde_n)
        }
    }

    pub fn orden(&self) -> Option<Orden> {
        Orden::desde_nombre(&self.op)
    }

    /// El factor entero ×100 (`150` para 1,5×). `None` si no viene o no es un
    /// número positivo finito: `v: 0` no es «parado», es una orden mal hecha.
    pub fn velocidad_x100(&self) -> Option<u32> {
        let v = self.v?;
        if !v.is_finite() || v <= 0.0 || v > 1_000_000.0 {
            return None;
        }
        Some((v * 100.0).round() as u32)
    }

    /// Lo que se puede decidir **sin** conocer la tanda: si la orden existe, si
    /// trae lo suyo y si el factor está en la lista del contrato. Lo que depende
    /// de la emisión (si hay, si está en pausa, si el instante cabe) se decide al
    /// aplicarla, en `EmisorTicks` y en `ReceptorTicks`.
    pub fn validar(&self) -> Result<Orden, Rechazo> {
        let op = self.orden().ok_or_else(|| {
            Rechazo::nuevo(
                Self::M_ORDEN,
                format!("«{}» no es una orden del contrato", self.op),
            )
        })?;
        match op {
            Orden::Velocidad => {
                let x = self.velocidad_x100().ok_or_else(|| {
                    Rechazo::nuevo(
                        Self::M_VELOCIDAD,
                        format!("falta un factor numérico en «speed» (v={:?})", self.v),
                    )
                })?;
                if !VELOCIDADES_X100.contains(&x) {
                    return Err(Rechazo::nuevo(
                        Self::M_VELOCIDAD,
                        format!("{} no es una velocidad del contrato", x as f64 / 100.0),
                    ));
                }
                self.con_desde_n(op)
            }
            Orden::Buscar => {
                if self.t_ms.is_none() {
                    return Err(if self.s_m.is_some() {
                        Rechazo::nuevo(
                            Self::M_SEEK_SIN_TIEMPO,
                            "la distancia por la ruta la traduce el diseñador: el teléfono no tiene la geometría",
                        )
                    } else {
                        Rechazo::nuevo(Self::M_RANGO, "«seek» sin t_ms: no hay punto al que ir")
                    });
                }
                self.con_desde_n(op)
            }
            Orden::Pausar | Orden::Reanudar | Orden::Parar => Ok(op),
        }
    }

    fn con_desde_n(&self, op: Orden) -> Result<Orden, Rechazo> {
        match self.desde_n {
            Some(_) => Ok(op),
            None => Err(Rechazo::nuevo(
                Self::M_FALTA_DESDE_N,
                "el corte de ritmo necesita el primer n del ritmo nuevo",
            )),
        }
    }
}

/// `session_progress` (tipo 15, sólo por `ctl`): lo que el teléfono cuenta al
/// diseñador. Los campos del contrato §4 están todos; `entregados` y
/// `perdidos_total` son añadidos compatibles (quien no los conozca, los ignora)
/// para que la pantalla pueda decir cuántos ticks salieron de verdad y cuántos
/// no, sin recontar una lista que va acotada.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProgresoSesion {
    pub sesion_id: String,
    /// `n` del último tick **entregado** por el feed; `-1` si aún no entregó
    /// ninguno (pre-buffer, plan recién cargado).
    pub n_entregado: i64,
    /// Cuántos ticks lleva entregados el feed (lo cuenta él, D5).
    #[serde(default)]
    pub entregados: u64,
    /// Viaje medido de la emisión a la recepción (ms) una vez quitado el
    /// desfase de relojes: `retardo_crudo + reloj_offset_ms`. Vale
    /// [`RETARDO_SIN_MEDIR`] (`-1`) mientras no se pueda calcular —sin tick
    /// sellado o sin muestra de las sondas de 2.4—, para que la pantalla no
    /// pinte un cero que parezca una medición.
    pub retardo_emision_ms: i64,
    /// Desfase medido por las sondas de esta sesión, en la convención de
    /// `MuestraReloj`: cuánto va por delante el reloj del diseñador respecto del
    /// de este teléfono (`D − P`). `0` si la ronda aún no dio muestra.
    pub reloj_offset_ms: i64,
    /// Huecos detectados (`n` que no llegaron), los primeros
    /// [`MAX_PERDIDOS_LISTA`].
    #[serde(default)]
    pub ticks_perdidos: Vec<u64>,
    /// Cuántos huecos hubo en total, aunque no quepan en la lista.
    #[serde(default)]
    pub perdidos_total: u64,
    /// 2.6 (D10): la emisión está en pausa. Añadido compatible: un emisor que no
    /// lo conozca lo ignora.
    #[serde(default)]
    pub en_pausa: bool,
    /// 2.6 (D10): factor de reproducción ×100 (`150` = 1,5×). `u32` y no `f64`
    /// porque la struct deriva `Eq`. `0` es «no lo dijo»: un teléfono anterior a
    /// 2.6 no lo manda, y la pantalla no puede pintar un 1× que no se midió.
    #[serde(default)]
    pub factor_x100: u32,
}

// ══════════════════════════════════════════════════════════════════════════
// Emisor (diseñador)
// ══════════════════════════════════════════════════════════════════════════

/// La secuencia compuesta que el diseñador va soltando hacia el móvil.
///
/// El emisor no sabe nada del cable: se le pregunta «¿qué toca ahora?» en cada
/// latido de 10 ms y devuelve los ticks cuyo instante de modelo ya llegó. La
/// cola (`ColaEmision`) y el socket son de quien lo llama.
#[derive(Debug, Clone, PartialEq)]
pub struct EmisorTicks {
    tanda: Vec<Tick>,
    cursor: usize,
    /// `t_modelo_ms` del primer tick de la **traza**: el origen del espaciado y
    /// del `t_ms` relativo del seek (D3 de 2.5, D6 de 2.6). No se mueve nunca.
    t0_modelo_ms: i64,
    /// `t_modelo_ms` del tick que hay en el cursor: el ancla del ritmo en curso.
    /// Un control la mueve (pausar/reanudar, cambio de velocidad, seek).
    ancla_modelo_ms: i64,
    /// Instante del reloj de emisión al que corresponde la ancla.
    ancla_reloj_ms: i64,
    /// `n` del próximo tick que sale. **No** es el índice del cursor: un `seek`
    /// hacia atrás mueve el cursor y deja el contador donde estaba (D8 de 2.6).
    /// Es lo que permite al móvil tirar el ritmo viejo: si `n` repitiera números,
    /// el `desde_n` del corte no podría distinguir lo que vuela de lo que nace.
    siguiente_n: u64,
    /// Factor de reproducción ×100 (D5). 100 = 1×.
    factor_x100: u32,
    /// Instante (del reloj de emisión) en que se congeló la secuencia; `None` =
    /// emitiendo (D2).
    pausado_desde_ms: Option<i64>,
}

impl Default for EmisorTicks {
    /// A mano: un `factor_x100` de 0 por defecto sería dividir entre cero, y el
    /// resto de los campos de `EmisorTicks` no tienen un valor por defecto que
    /// signifique nada. Lo que se puede construir con `Default` es una emisión
    /// vacía a 1×.
    fn default() -> Self {
        EmisorTicks {
            tanda: Vec::new(),
            cursor: 0,
            t0_modelo_ms: 0,
            ancla_modelo_ms: 0,
            ancla_reloj_ms: 0,
            siguiente_n: 0,
            factor_x100: 100,
            pausado_desde_ms: None,
        }
    }
}

impl EmisorTicks {
    /// Ancla la tanda en `reloj_emision_ms`, el valor que el llamador saque de
    /// su **reloj de emisión** (monótono: desde pulsar «Emitir» cuenta hacia
    /// delante y no depende del reloj de pared). Gobernar la cadencia con
    /// `SystemTime` tenía dos finales malos y ninguno visible: si el reloj del
    /// diseñador retrocedía (suspensión, ajuste NTP) la emisión se congelaba en
    /// silencio, y si saltaba hacia delante salía de golpe toda la tanda
    /// restante, con lo que una traza larga en un cable lento rebosaba la cola
    /// `tick` y cortaba la sesión.
    ///
    /// La tanda se ordena por instante de modelo y se **renumera**: `n` es el
    /// índice de emisión (contrato §4), no algo que traiga de fuera. Con un
    /// llamador que numerase en otro orden, el móvil re-anclaría en cada tick y
    /// la tanda se perdería sin ruido.
    pub fn nuevo(mut tanda: Vec<Tick>, reloj_emision_ms: i64) -> Self {
        tanda.sort_by_key(|t| t.t_modelo_ms);
        for (i, t) in tanda.iter_mut().enumerate() {
            t.n = i as u64;
        }
        let t0_modelo_ms = tanda.first().map(|t| t.t_modelo_ms).unwrap_or(0);
        EmisorTicks {
            ancla_modelo_ms: t0_modelo_ms,
            ancla_reloj_ms: reloj_emision_ms,
            factor_x100: 100,
            pausado_desde_ms: None,
            tanda,
            cursor: 0,
            siguiente_n: 0,
            t0_modelo_ms,
        }
    }

    pub fn total(&self) -> usize {
        self.tanda.len()
    }

    /// Por dónde va la traza (índice del cursor): lo que enseña el panel como
    /// progreso. Tras un `seek` hacia atrás puede bajar —y debe: el coche volvió a
    /// un punto anterior—, así que para «cuántos salieron» está `enviados()`.
    pub fn emitidos(&self) -> u64 {
        self.cursor as u64
    }

    /// Cuántos ticks han salido al cable, contando dos veces los que se volvieron
    /// a emitir tras un salto. Es la cifra de `emision_fin.emitidos` (contrato §4):
    /// lo que el diseñador envió, no por dónde iba la traza.
    pub fn enviados(&self) -> u64 {
        self.siguiente_n
    }

    /// Ya salió todo: la emisión termina (el canal sigue vivo, contrato §5).
    pub fn terminado(&self) -> bool {
        self.cursor >= self.tanda.len()
    }

    /// Instante (en el reloj de emisión) en que se **emite** el tick `i`: el del
    /// modelo, contado desde el ancla. Como el móvil entrega `PRE_BUFFER_MS`
    /// después, cada tick sale con ≥ 2 s de margen.
    /// El factor en entero ×100 (100 = 1×), tal y como viaja en el contrato.
    pub fn factor_x100(&self) -> u32 {
        self.factor_x100.max(1)
    }

    pub fn en_pausa(&self) -> bool {
        self.pausado_desde_ms.is_some()
    }

    /// El primer `n` que **no** ha salido: el que verá el receptor como
    /// `desde_n` de cualquier control que se dé ahora (2.6 D3).
    ///
    /// Va por detrás del cursor a propósito tras un salto atrás: `desde_n` no
    /// responde a «¿dónde está la traza?», responde a «todo lo que tenga un `n`
    /// anterior ya no vale». Con el contador atado al cursor, un `seek` atrás daría
    /// un `desde_n` menor que el de los ticks que aún vuelan, y el móvil los
    /// aceptaría como si fueran del ritmo nuevo.
    pub fn desde_n(&self) -> u64 {
        self.siguiente_n
    }

    /// Duración de la traza (ms desde su primer tick): el tope del seek.
    pub fn duracion_ms(&self) -> i64 {
        match (self.tanda.first(), self.tanda.last()) {
            (Some(a), Some(b)) => b.t_modelo_ms.saturating_sub(a.t_modelo_ms),
            _ => 0,
        }
    }

    /// En qué punto de la traza está el cursor, en ms desde el primer tick: la
    /// misma escala que `ir_a_ms` y que el deslizador «Ir a» del diseñador. Es una
    /// lectura para la pantalla, no una decisión de protocolo.
    ///
    /// Acabada la tanda devuelve el final (el cursor se salió): un índice fuera de
    /// rango pinta un deslizador en cero justo cuando la reproducción llegó al
    /// último tick.
    pub fn t_cursor_ms(&self) -> i64 {
        let ultimo = self.tanda.len().saturating_sub(1);
        match self.tanda.get(self.cursor.min(ultimo)) {
            Some(t) => t.t_modelo_ms.saturating_sub(self.t0_modelo_ms),
            None => 0,
        }
    }

    /// Instante (en el reloj de emisión) en que se **emite** el tick `i`: el del
    /// modelo, contado desde el ancla y dividido por el factor. Como el móvil
    /// entrega el colchón después, cada tick sale con margen.
    pub fn plazo_emision_ms(&self, i: usize) -> Option<i64> {
        self.tanda.get(i).map(|t| {
            let delta = t.t_modelo_ms.saturating_sub(self.ancla_modelo_ms);
            // Entero y desde el ancla, no acumulado: el redondeo de 1,5×
            // (1000 ms → 666) no se suma tick a tick.
            let ritmo = delta.saturating_mul(100) / self.factor_x100() as i64;
            self.ancla_reloj_ms.saturating_add(ritmo)
        })
    }

    /// Instante en que el móvil entregará el primer tick, si el enlace va como
    /// va: el ancla más el pre-buffer. Es lo que se le enseña al humano cuando
    /// pregunta «¿cuándo empieza esto?».
    pub fn primera_entrega_ms(&self) -> i64 {
        self.ancla_reloj_ms.saturating_add(PRE_BUFFER_MS)
    }

    // ── Los cinco controles (2.6) ────────────────────────────────────────

    /// Congela la secuencia. Devuelve `false` si ya estaba en pausa o si la
    /// tanda ya salió entera: no hay nada que parar.
    ///
    /// Se para **el emisor**, no sólo el móvil (D2): si siguiera soltando, al
    /// reanudar después de diez minutos el teléfono tendría seiscientos ticks
    /// por delante del dedo que pausó, y la cola del `ctl` y del cable creciendo
    /// mientras tanto.
    pub fn pausar(&mut self, ahora_ms: i64) -> bool {
        if self.pausado_desde_ms.is_some() || self.terminado() {
            return false;
        }
        self.pausado_desde_ms = Some(ahora_ms);
        true
    }

    /// Descongela corriendo el ancla tanto como estuvo parada: el tick que seguía
    /// sale ahora, con el margen que ya tenía, y el espaciado no se rompe ni se
    /// dispara en ráfaga.
    pub fn reanudar(&mut self, ahora_ms: i64) -> bool {
        let Some(desde) = self.pausado_desde_ms else {
            return false;
        };
        self.ancla_reloj_ms = self.ancla_reloj_ms.saturating_add(ahora_ms.saturating_sub(desde));
        self.pausado_desde_ms = None;
        true
    }

    /// Cambia el ritmo y re-ancla: el tick del cursor sale ahora y los que siguen
    /// guardan entre sí el espaciado del modelo dividido por el factor nuevo.
    /// No toca la `tanda` guardada (AC: ningún control modifica lo ya generado).
    pub fn velocidad(&mut self, v_x100: u32, ahora_ms: i64) {
        self.factor_x100 = v_x100.max(1);
        self.reanclar_en(ahora_ms);
        self.marcar_pausa_en(ahora_ms);
    }

    /// Salta al primer tick con `t_modelo_ms ≥ t0 + t_ms` (`t_ms` medido dentro
    /// de la traza, D6). Fuera de la traza no se mueve nada: `fuera_de_rango`.
    ///
    /// Hacia atrás y hacia delante usan el mismo camino: lo que cambia es si el
    /// `n` del nuevo cursor es menor o mayor, y en los dos casos el receptor
    /// re-ancla porque el control se lo dijo (`ReceptorTicks::control`).
    pub fn ir_a_ms(&mut self, t_ms: i64, ahora_ms: i64) -> Result<u64, Rechazo> {
        if self.tanda.is_empty() {
            return Err(Rechazo::nuevo(Reproduccion::M_SIN_EMISION, "la tanda está vacía"));
        }
        let dur = self.duracion_ms();
        if t_ms < 0 || t_ms > dur {
            return Err(Rechazo::nuevo(
                Reproduccion::M_RANGO,
                format!("{} ms fuera de la traza (0…{} ms)", t_ms, dur),
            ));
        }
        let objetivo = self.t0_modelo_ms.saturating_add(t_ms);
        let mut i = self.tanda.partition_point(|t| t.t_modelo_ms < objetivo);
        if i >= self.tanda.len() {
            // Se pidió el último instante: el último tick sí es alcanzable.
            i = self.tanda.len() - 1;
        }
        self.cursor = i;
        self.reanclar_en(ahora_ms);
        self.marcar_pausa_en(ahora_ms);
        Ok(self.cursor as u64)
    }

    /// Pone el ancla en el tick del cursor, emitiéndolo en `ahora_ms`. Con el
    /// cursor fuera de la tanda no hay nada que re-anclar.
    fn reanclar_en(&mut self, ahora_ms: i64) {
        if let Some(t) = self.tanda.get(self.cursor) {
            self.ancla_modelo_ms = t.t_modelo_ms;
            self.ancla_reloj_ms = ahora_ms;
        }
    }

    /// Si la secuencia está congelada, un control movió la ancla: el contador de
    /// la pausa se vuelve a poner en `ahora_ms`. Sin esto, al reanudar se sumaría
    /// el rato parado *antes* del cambio de ritmo y el primer tick del ritmo nuevo
    /// saldría con ese retraso encima — un `2×` que sale tarde es un `2×` roto.
    fn marcar_pausa_en(&mut self, ahora_ms: i64) {
        if self.pausado_desde_ms.is_some() {
            self.pausado_desde_ms = Some(ahora_ms);
        }
    }

    /// Los ticks que toca emitir en `reloj_emision_ms`, sellados con
    /// `sellado_pared_ms` (el reloj de pared del diseñador en este latido, que
    /// es el que compara el móvil con el suyo). Son dos relojes a propósito:
    /// la cadencia no puede depender de que el pared retroceda.
    ///
    /// No agrupa ni descarta nunca: si el proceso se durmió 5 s salen los
    /// cinco que tocaban, uno por uno. Lo único que se acota son las unidades
    /// devueltas en UN latido ([`VENCER_MAX_POR_LATIDO`]), para que un salto de
    /// reloj no convierta un latido de 10 ms en un millón de encolados; lo que
    /// no cabe sale en los latidos siguientes, tarde pero en orden.
    /// Con la secuencia congelada no sale nada: ni ahora ni más tarde (D2). Los
    /// ticks que habían vencido durante el rato en que el llamador no preguntó
    /// salen al reanudar, uno por uno, porque SM-C3 no permite agruparlos.
    pub fn vencer(&mut self, reloj_emision_ms: i64, sellado_pared_ms: i64) -> Vec<Tick> {
        if self.en_pausa() {
            return Vec::new();
        }
        let mut salida = Vec::new();
        while salida.len() < VENCER_MAX_POR_LATIDO
            && self
                .plazo_emision_ms(self.cursor)
                .map(|p| p <= reloj_emision_ms)
                .unwrap_or(false)
        {
            let mut t = self.tanda[self.cursor].clone();
            t.t_emit_ms = sellado_pared_ms;
            // `n` lo pone el emisor, no la traza: el contrato dice que es
            // secuencial por emisión, y un salto atrás no reescribe la numeración.
            t.n = self.siguiente_n;
            self.siguiente_n += 1;
            // D5: la velocidad declarada se reescala **sólo en la copia que
            // sale** (la mitad de tiempo para la misma distancia es el doble de
            // velocidad, FR-21). A 1× no se multiplica siquiera, para que el
            // tick salga bit a bit igual que si nadie hubiera controlado nada.
            if self.factor_x100() != 100 {
                t.spd_ms *= self.factor_x100() as f64 / 100.0;
            }
            self.cursor += 1;
            salida.push(t);
        }
        salida
    }
}

// ══════════════════════════════════════════════════════════════════════════
// Receptor (Navius)
// ══════════════════════════════════════════════════════════════════════════

/// Lo que el armazón tiene que hacer con el feed tras recibir un tick. El
/// receptor no llama a `SimGpsFeed`: devuelve la tanda ya en su formato y quien
/// orquesta (QML, D5) la enchufa.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Entrega {
    /// Plan nuevo (primer tick o re-emisión): `cargar_ticks` **y** `iniciar`.
    /// Cargar-then-iniciar es lo que fija el ancla del feed en su reloj.
    Iniciar(String),
    /// Tick que sigue: se añade a lo que ya espera (`encolar_tanda`), que no
    /// re-ancla.
    Anadir(String),
    /// 2.6 (D3): un tick del ritmo viejo que llegó después del `ctl` que lo
    /// cortó. No se toca el feed y no es un error: lo tiró una orden humana, y es
    /// el caso normal —`ctl` tiene prioridad y se adelanta a ticks que iban en
    /// vuelo—, así que va aparte para no llenar el registro de falsos problemas.
    Descartado,
    /// 2.6 (D8): plan nuevo nacido de un control (`speed`, `seek`), no de una
    /// emisión nueva. El feed tira lo pendiente y ancla este plan **conservando**
    /// `entregados`: el coche simulado no dejó de estar en marcha porque se mueva
    /// el deslizador, y esa cuenta es lo que el diseñador lee como progreso y como
    /// ritmo. Es `cargar` + `iniciar` sin el cero.
    Reanclar(String),
}

/// Lo que el armazón tiene que hacerle al `SimGpsFeed` al recibir una orden de
/// reproducción (2.6). Es el resultado de `ReceptorTicks::control`: la decisión
/// está tomada en el core, y aquí sólo hay tres verbos del feed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EfectoControl {
    /// Congelar las entregas conservando la cola (el feed ya sabe: `pausar`).
    PausarFeed,
    /// Descongelar por donde estaba (`reanudar`).
    ReanudarFeed,
    /// Tirar lo pendiente del ritmo viejo y esperar el primero del nuevo
    /// (`vaciar_pendientes`, que no invalida el fix).
    VaciarYEsperar,
    /// Se acabó la emisión: no se toca la cola, lo que entró se reproduce.
    Parar,
}

/// El receptor de la tanda: decide la base del anclaje, cuenta los huecos y
/// re-ancla cuando el emisor vuelve a empezar.
///
/// Lo que queda aquí dentro es todo lo que hay que poder probar sin Qt: la
/// base, el plan entregado (para traducir el contador del feed a un `n`), los
/// huecos y el retardo. Nada de sockets ni de señales.
#[derive(Debug, Clone, PartialEq)]
pub struct ReceptorTicks {
    /// Último `n` visto: con él se cuenta el hueco y se reconoce la re-emisión.
    ultimo_n: Option<u64>,
    /// `t_modelo_ms` del primer tick del plan en curso (la base del anclaje).
    base_modelo_ms: Option<i64>,
    /// `n` de cada tick recibido, en orden: el índice es «lo que lleva
    /// entregado» y el valor, el `n` que hay que publicar. Ventana acotada
    /// ([`MAX_PLAN_ENTREGAS`]) con contador de lo olvidado.
    plan: std::collections::VecDeque<u64>,
    /// Cuántas entradas del principio del plan ya no se recuerdan.
    plan_olvidados: usize,
    /// Cuántos ticks llevaba entregados el feed cuando este plan echó a andar.
    /// `entregados` es acumulado de la emisión y un control tira el plan sin tocar
    /// esa cuenta: sin esta base el índice se corre y el `n` publicado sale
    /// desplazado lo que llevara entregado hasta el corte.
    base_entregados: usize,
    perdidos: Vec<u64>,
    perdidos_total: u64,
    /// Viaje de emisión a recepción, crudo (reloj del diseñador menos el del
    /// teléfono). El offset de 2.4 se descuenta al publicarlo.
    retardo_crudo_ms: i64,
    retardo_medido: bool,
    activo: bool,
    /// `emision_fin(terminada)` recibido: ya no se admiten ticks nuevos de esta
    /// tanda, pero el feed aún tiene pre-buffer por delante. Se sigue
    /// informando hasta ver el contador parado.
    en_cierre: bool,
    /// Informes seguidos con el contador del feed sin mover (véase
    /// [`INFORMES_QUIETO`]).
    quietos: u32,
    /// Lo que informamos la última vez, para saber si el feed avanzó.
    entregados_informados: u64,
    /// 2.6: la emisión está congelada por una orden (no es el final: sigue
    /// informando a 1 Hz, sólo que no avanza).
    en_pausa: bool,
    /// 2.6 (D10): el último factor que el diseñador declaró, ×100.
    factor_x100: u32,
    /// Colchón del plan **en curso**: todos los ticks de un plan comparten el
    /// suyo; si no, la mitad saldría con el de 2 s y la otra con el de 400 ms.
    colchon_plan_ms: i64,
    /// Colchón que se aplicará al próximo plan: los 2 s del contrato, salvo que
    /// un control lo pida a 400 ms (D4).
    colchon_proximo_ms: i64,
    /// Con un corte pendiente, todo `n` por debajo es del ritmo viejo (D3).
    espera_desde_n: Option<u64>,
    /// El re-ancla en curso viene de un control: conserva los huecos (D8).
    desde_control: bool,
}

impl Default for ReceptorTicks {
    /// A mano porque tres campos tienen por defecto un valor que significa algo
    /// (el colchón del contrato y el factor 1×), y `Default` derivado pondría
    /// ceros.
    fn default() -> Self {
        ReceptorTicks {
            ultimo_n: None,
            base_modelo_ms: None,
            plan: std::collections::VecDeque::new(),
            plan_olvidados: 0,
            base_entregados: 0,
            perdidos: Vec::new(),
            perdidos_total: 0,
            retardo_crudo_ms: 0,
            retardo_medido: false,
            activo: false,
            en_cierre: false,
            quietos: 0,
            entregados_informados: 0,
            en_pausa: false,
            espera_desde_n: None,
            desde_control: false,
            // Los tres que significan algo: el colchón del contrato y 1×.
            factor_x100: 100,
            colchon_plan_ms: PRE_BUFFER_MS,
            colchon_proximo_ms: PRE_BUFFER_MS,
        }
    }
}

impl ReceptorTicks {
    pub fn nuevo() -> Self {
        Self::default()
    }

    /// 2.6: si la emisión está congelada por una orden.
    pub fn en_pausa(&self) -> bool {
        self.en_pausa
    }

    /// 2.6 (D10): factor declarado ×100.
    pub fn factor_x100(&self) -> u32 {
        self.factor_x100
    }

    /// Colchón con el que se están planificando las entregas (400 ms tras un
    /// control, 2 s en una emisión nacida de «Emitir»).
    pub fn colchon_plan_ms(&self) -> i64 {
        self.colchon_plan_ms
    }

    /// El `n` a partir del cual lo que llegue es del ritmo nuevo.
    pub fn espera_desde_n(&self) -> Option<u64> {
        self.espera_desde_n
    }

    /// Hay un plan en marcha (el feed tiene cola o la va a tener).
    pub fn activo(&self) -> bool {
        self.activo
    }

    pub fn base_modelo_ms(&self) -> Option<i64> {
        self.base_modelo_ms
    }

    pub fn ultimo_n(&self) -> Option<u64> {
        self.ultimo_n
    }

    /// Huecos detectados en la sesión (los primeros, acotados).
    pub fn perdidos(&self) -> &[u64] {
        &self.perdidos
    }

    pub fn perdidos_total(&self) -> u64 {
        self.perdidos_total
    }

    /// El diseñador avisó de que la tanda se acabó (`emision_fin`, tipo 16). No
    /// es un corte: lo que ya está en el feed se va a entregar, así que hay que
    /// seguir informando un rato. Sin esto, el último `session_progress` que
    /// llega al diseñador es de ~2 s antes (a 10 Hz, ~20 ticks sin contabilizar)
    /// y su pantalla se queda con «entregados N−20» de forma sistemática.
    ///
    /// Deja `activo` en `false`: ya no es una emisión en curso, así que un corte
    /// del enlace posterior NO vacía la cola del feed (lo que ya entró es dato
    /// válido y se va a reproducir). Si aun así llega un tick, `recibir`
    /// reactiva y anula el cierre.
    pub fn finalizar(&mut self) {
        self.activo = false;
        self.en_cierre = true;
        self.quietos = 0;
    }

    /// Hay que seguir contando cosas de esta emisión: porque sigue llegando, o
    /// porque se acabó y la cola todavía se está vaciando.
    pub fn informa_aun(&self) -> bool {
        self.activo || self.en_cierre
    }

    /// El aviso de fin está pendiente de que el contador se pare (el panel lo
    /// dice con otras palabras mientras tanto).
    pub fn en_cierre(&self) -> bool {
        self.en_cierre
    }

    /// ¿Toca mandar `session_progress` ahora? Con la emisión en marcha, cada
    /// segundo. En cierre, se siguen enviando informes mientras el contador del
    /// feed crezca y [`INFORMES_QUIETO`] más, para no quedarse corto por el
    /// sondeo; después el teléfono calla (y su temporizador de 10 ms también).
    pub fn siguiente_informe(&mut self, entregados: u64) -> bool {
        if self.activo {
            self.entregados_informados = entregados;
            self.quietos = 0;
            return true;
        }
        if !self.en_cierre {
            return false;
        }
        if entregados != self.entregados_informados {
            self.entregados_informados = entregados;
            self.quietos = 0;
            return true;
        }
        self.quietos += 1;
        if self.quietos > INFORMES_QUIETO {
            // Ya se vació: el último informe salió con la cifra definitiva.
            self.en_cierre = false;
            return false;
        }
        true
    }

    /// Llega un tick. Devuelve lo que hay que darle al feed, o el motivo por el
    /// que **no** se le toca (un tick imposible no rompe el plan que ya había:
    /// matriz I/O de 2.5, «JSON inválido: no se toca el feed»).
    pub fn recibir(&mut self, t: &Tick, ahora_ms: i64) -> Result<Entrega, String> {
        t.validar()?;

        // 2.6 (D3): con un corte de ritmo pendiente, todo lo que traiga un `n`
        // anterior es del ritmo viejo y ya no vale: se tira sin tocar el feed ni
        // contaminar la medida del retardo con un sellado de otro ritmo.
        if let Some(d) = self.espera_desde_n {
            if t.n < d {
                return Ok(Entrega::Descartado);
            }
            self.espera_desde_n = None;
        }

        // Un tick que llega después de `emision_fin` (desorden, o el diseñador
        // volvió a empezar sin mediar «Dejar emitir»): el aviso de fin queda
        // anulado y la emisión vuelve a estar en curso.
        self.en_cierre = false;
        self.quietos = 0;
        self.activo = true;
        if t.t_emit_ms > 0 {
            // Reloj del diseñador contra reloj del teléfono: el offset que
            // sobra se descuenta en `progreso`, que es donde se conoce.
            self.retardo_crudo_ms = ahora_ms.saturating_sub(t.t_emit_ms);
            self.retardo_medido = true;
        }
        // Primer tick de la conexión, o `n` que no avanza (el emisor volvió a
        // empezar): plan nuevo desde AQUÍ. Mezclarlo con la tanda anterior
        // dejaría el feed con dos relojes de modelo encima.
        let reancla = match self.ultimo_n {
            Some(prev) => t.n <= prev,
            None => true,
        };
        if reancla {
            return Ok(self.anclar(t));
        }
        let prev = self.ultimo_n.expect("hay plan: ultimo_n está puesto");
        if t.n > prev + 1 {
            // Un `n` que salta un millón no puede costar un millón de vueltas
            // en el hilo de la interfaz: se cuenta el hueco y se listan los
            // primeros. El contador es del emisor y aquí llega de fuera.
            let hueco = t.n - prev - 1;
            self.perdidos_total = self.perdidos_total.saturating_add(hueco);
            let caben = MAX_PERDIDOS_LISTA.saturating_sub(self.perdidos.len()) as u64;
            for k in 0..hueco.min(caben) {
                self.perdidos.push(prev + 1 + k);
            }
        }
        // `parar()` suelta la base y conserva `ultimo_n`, así que puede llegar
        // un `n` mayor sin plan en marcha (lo que llama no es este tipo).
        // Re-anclar es lo que corresponde: `expect` sería un pánico en un slot
        // de Qt que aborta Navius por algo que el propio tipo puede resolver.
        let Some(base) = self.base_modelo_ms else {
            // También aquí: sin base no hay plan que continuar, y este es el
            // segundo camino de re-ancla.
            return Ok(self.anclar(t));
        };
        self.ultimo_n = Some(t.n);
        self.registrar_en_plan(t.n);
        Ok(Entrega::Anadir(t.tanda_feed(base, self.colchon_plan_ms, self.factor_x100())))
    }

    /// Arranca un plan en este tick: la base, la ventana del plan y el colchón.
    ///
    /// Los huecos son de la emisión, no de la sesión: sin limpiarlos, los de la
    /// tanda anterior viajarían en el progreso de la nueva y un «0 ticks
    /// perdidos» describiría otra emisión. **Con un control detrás** (2.6 D8) se
    /// conservan: el corte lo pidió el humano y los huecos de antes siguen siendo
    /// de esta emisión.
    fn anclar(&mut self, t: &Tick) -> Entrega {
        self.base_modelo_ms = Some(t.t_modelo_ms);
        self.plan.clear();
        self.plan_olvidados = 0;
        let por_control = self.desde_control;
        self.desde_control = false;
        if !por_control {
            self.perdidos.clear();
            self.perdidos_total = 0;
        }
        self.colchon_plan_ms = self.colchon_proximo_ms;
        self.colchon_proximo_ms = PRE_BUFFER_MS;
        if !por_control {
            // Con `Iniciar` el feed reinicia su cuenta: plan y contador vuelven a
            // nacer juntos, así que la base del índice vuelve a ser cero.
            self.base_entregados = 0;
        }
        self.plan.push_back(t.n);
        self.ultimo_n = Some(t.n);
        self.activo = true;
        let tanda = t.tanda_feed(t.t_modelo_ms, self.colchon_plan_ms, self.factor_x100());
        if por_control {
            // Plan nuevo **por orden humana**: el feed suelta lo pendiente y ancla
            // el nuevo sin reiniciar la cuenta de entregados. Mandar `Iniciar` aquí
            // sería `cargar_ticks` + `iniciar`, y el contador del móvil volvería a
            // cero a mitad de emisión: el diseñador vería ir hacia atrás lo que
            // está leyendo, y un `2×` medido sobre esa cifra no sería un `2×`.
            return Entrega::Reanclar(tanda);
        }
        Entrega::Iniciar(tanda)
    }

    /// Aplica una orden de reproducción al estado del receptor y dice qué hay que
    /// hacerle al feed. Es **la misma** `Reproduccion` que el diseñador se aplicó
    /// a su emisor, así que el gesto no puede interpretarse dos veces.
    ///
    /// `ahora_ms` no hace falta decide aquí (el feed pone su reloj al pausar),
    /// pero forma parte de la firma para que el armazón no tenga que echar mano
    /// del suyo y la decisión siga siendo del core.
    pub fn control(
        &mut self,
        r: &Reproduccion,
        _ahora_ms: i64,
    ) -> Result<EfectoControl, Rechazo> {
        let op = r.validar()?;
        if op != Orden::Parar && !self.activo {
            return Err(Rechazo::nuevo(
                Reproduccion::M_SIN_EMISION,
                "no hay emisión en curso que controlar",
            ));
        }
        match op {
            Orden::Pausar => {
                if self.en_pausa {
                    return Err(Rechazo::nuevo(Reproduccion::M_EN_PAUSA, "ya estaba en pausa"));
                }
                self.en_pausa = true;
                Ok(EfectoControl::PausarFeed)
            }
            Orden::Reanudar => {
                if !self.en_pausa {
                    return Err(Rechazo::nuevo(
                        Reproduccion::M_NO_EN_PAUSA,
                        "no había nada en pausa que reanudar",
                    ));
                }
                self.en_pausa = false;
                Ok(EfectoControl::ReanudarFeed)
            }
            Orden::Velocidad => {
                self.factor_x100 = r.velocidad_x100().unwrap_or(100);
                self.cortar_plan(r.desde_n.unwrap_or(0));
                Ok(EfectoControl::VaciarYEsperar)
            }
            Orden::Buscar => {
                // El instante concreto no se mira aquí: el móvil no decide qué tick
                // va primero, lo manda el diseñador. Aquí se corta el plan y se
                // espera el `desde_n`. La pausa NO se deshace: mientras el emisor
                // esté parado no llega nada, y el teléfono tiene que decir lo
                // mismo que su dueño — deshacerla aquí sería pintar un «en marcha»
                // sobre un enlace mudo.
                self.cortar_plan(r.desde_n.unwrap_or(0));
                Ok(EfectoControl::VaciarYEsperar)
            }
            Orden::Parar => {
                // `stop` es idempotente: un segundo `stop` sobre una emisión ya
                // cerrada no corta dos veces.
                if self.informa_aun() {
                    self.finalizar();
                }
                Ok(EfectoControl::Parar)
            }
        }
    }

    /// Tira el plan en curso y queda a la espera del primer tick del ritmo nuevo
    /// (D3). El feed lo vacía el armazón (`vaciar_pendientes`), que es el único
    /// que sabe conservar el último fix.
    /// Marca cuántos ticks llevaba entregados el feed en el corte. Lo llama el
    /// armazón del teléfono en el turno en que aplica la orden, y con el mismo
    /// contador con el que luego llama a `progreso`: lo que importa es que las dos
    /// cifras salgan de la misma serie. Un valor más fresco pero de otra serie
    /// desfasa base y lectura un ciclo de sondeo, y el `n` publicado se cae a -1
    /// hasta que la lectura alcanza la base.
    pub fn marcar_base_entregados(&mut self, entregados: usize) {
        self.base_entregados = entregados;
    }

    fn cortar_plan(&mut self, desde_n: u64) {
        self.espera_desde_n = Some(desde_n);
        self.plan.clear();
        self.plan_olvidados = 0;
        self.base_modelo_ms = None;
        // Sin `ultimo_n` el primer tick del ritmo nuevo re-ancla por el camino de
        // siempre, y el salto de `n` que suponga no se cuenta como pérdida: lo
        // pidió una orden (D8).
        self.ultimo_n = None;
        self.colchon_proximo_ms = PRE_BUFFER_CONTROL_MS;
        self.desde_control = true;
    }

    /// Apunta un `n` recibido en la ventana del plan, soltando lo más viejo.
    fn registrar_en_plan(&mut self, n: u64) {
        self.plan.push_back(n);
        if self.plan.len() > MAX_PLAN_ENTREGAS {
            self.plan.pop_front();
            self.plan_olvidados += 1;
        }
    }

    /// Se acabó la emisión (enlace caído, `session_end`, puerta apagada). El
    /// plan se suelta para que quien orquesta vacíe el feed: **no** se llama a
    /// `detener()`, que invalidaría el puerto y mataría el último fix —tras un
    /// corte, Navius tiene que reaccionar como ante una pérdida real de señal.
    pub fn parar(&mut self) {
        self.activo = false;
        self.en_cierre = false;
        self.quietos = 0;
        self.plan.clear();
        self.plan_olvidados = 0;
        self.base_entregados = 0;
        self.base_modelo_ms = None;
        // El estado del reproduce tampoco sobrevive a la emisión: la siguiente
        // nace a 1× y sin pausa, igual que `EmisorTicks::nuevo`.
        self.en_pausa = false;
        self.factor_x100 = 100;
        self.espera_desde_n = None;
        self.desde_control = false;
        self.colchon_plan_ms = PRE_BUFFER_MS;
        self.colchon_proximo_ms = PRE_BUFFER_MS;
        // `ultimo_n` y los huecos se conservan: si el enlace vuelve y el emisor
        // re-emite desde un `n` menor, la re-ancla se reconoce sola.
    }

    /// `n` del último tick entregado, sabiendo los que lleva entregados el feed
    /// (su contador plano de control, D5). `-1` si aún no entregó ninguno.
    ///
    /// Se descuenta `base_entregados`: lo que el feed llevaba entregado cuando este
    /// plan echó a andar. Con `Iniciar` vale 0 (el feed nació con el plan); con un
    /// control lo marca el teléfono en el mismo turno en que se aplicó la orden
    /// (`marcar_base_entregados`), antes de que el timer del feed pueda soltar nada.
    pub fn n_entregado(&self, entregados: usize) -> i64 {
        if entregados <= self.base_entregados {
            return -1;
        }
        let idx = entregados - self.base_entregados - 1;
        if idx < self.plan_olvidados {
            // El contador del feed apunta más atrás de lo que la ventana
            // recuerda: se publica el último `n` conocido, no uno adivinado.
            return self.ultimo_n.map(|n| n as i64).unwrap_or(-1);
        }
        self.plan
            .get(idx - self.plan_olvidados)
            .map(|n| *n as i64)
            .or_else(|| self.ultimo_n.map(|n| n as i64))
            .unwrap_or(-1)
    }

    /// `session_progress` de este instante.
    ///
    /// `desfase_ms` es la medida de 2.4 en la convención de `MuestraReloj`
    /// (`((t2−t1)+(t3−t4))/2`, con `t1`/`t4` del que pregunta): **cuánto va por
    /// delante el reloj del otro** —el del diseñador— respecto del de este
    /// teléfono, es decir `D − P`. Con esa convención:
    ///
    /// ```text
    /// retardo_crudo = P_recibido − D_emitido = viaje + (P − D) = viaje − desfase
    /// viaje         = retardo_crudo + desfase
    /// ```
    ///
    /// Restar el desfase —lo que hacía antes— publicaba `viaje − 2·desfase`:
    /// con el móvil atrasado el `max(0)` se comía el valor y el panel decía
    /// «0 ms»; con él adelantado, un número inflado al doble del desfase.
    ///
    /// `None` significa «sin muestra de reloj todavía» (la ronda de sondas no
    /// terminó): el retardo no se puede calcular y se publica
    /// [`RETARDO_SIN_MEDIR`], no un cero que lo parezca.
    pub fn progreso(
        &self,
        sesion_id: &str,
        entregados: usize,
        desfase_ms: Option<i64>,
    ) -> ProgresoSesion {
        let retardo = match (self.retardo_medido, desfase_ms) {
            (true, Some(d)) => Some(self.retardo_crudo_ms.saturating_add(d).max(0)),
            _ => None,
        };
        ProgresoSesion {
            sesion_id: sesion_id.to_string(),
            n_entregado: self.n_entregado(entregados),
            entregados: entregados as u64,
            retardo_emision_ms: retardo.unwrap_or(RETARDO_SIN_MEDIR),
            reloj_offset_ms: desfase_ms.unwrap_or(0),
            ticks_perdidos: self.perdidos.clone(),
            perdidos_total: self.perdidos_total,
            en_pausa: self.en_pausa,
            factor_x100: self.factor_x100,
        }
    }
}

/// `emision_fin` (tipo 16, añadido de 2.5, sólo por `ctl`): el diseñador avisa
/// de que su tanda se acabó, o de que la cortó. Hace falta porque el registro
/// no tiene forma de que el teléfono sepa que ya no van más ticks: sin este
/// aviso el receptor se queda «activo» mandando `session_progress` cada segundo
/// y manteniendo despierto el temporizador de 10 ms durante el resto de la
/// sesión, con el enlace ya mudo.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EmisionFin {
    pub sesion_id: String,
    /// Ticks que salieron del diseñador.
    pub emitidos: u64,
    /// `terminada`: la traza llegó al final y el feed la va a terminar de
    /// reproducir sola (no se toca la cola).
    /// `cortada`: el usuario paró la emisión o el diseñador perdió el enlace;
    /// quien orquesta vacía la cola del feed.
    pub motivo: String,
}

impl EmisionFin {
    pub const TERMINADA: &'static str = "terminada";
    pub const CORTADA: &'static str = "cortada";

    pub fn nuevo(sesion_id: &str, emitidos: u64, motivo: &str) -> Self {
        EmisionFin {
            sesion_id: sesion_id.to_string(),
            emitidos,
            motivo: motivo.to_string(),
        }
    }

    pub fn es_terminada(&self) -> bool {
        self.motivo == Self::TERMINADA
    }
}

// ══════════════════════════════════════════════════════════════════════
// Pruebas: una por fila de la matriz I/O de la spec
// ══════════════════════════════════════════════════════════════════════

#[cfg(test)]
mod pruebas {
    use super::*;
    use crate::enlace::canal::emision::{ColaEmision, ErrorEmision, Pendiente, TOPE_TICK};
    use crate::enlace::canal::mensajes::Mensaje;
    use crate::enlace::canal::quadro::{encuadrar, Canal, TipoCtl};

    /// Tanda a 1 Hz desde `t0` (instantes de modelo), como la traza del
    /// diseñador: `n` consecutivo y velocidad de 36 km/h.
    fn tanda(t0: i64, n: usize) -> Vec<Tick> {
        (0..n)
            .map(|i| {
                Tick::nuevo(
                    i as u64,
                    t0 + (i as i64) * 1_000,
                    40.0 + i as f64 * 0.001,
                    -3.7,
                    36.0,
                    4.0,
                    true,
                )
            })
            .collect()
    }

    /// Fila «Emisión normal»: cada tick sale por `tick` con ≥ 2 s de margen
    /// respecto de su entrega en el móvil, y con el espaciado del modelo.
    #[test]
    fn emision_normal_sale_con_dos_segundos_de_margen() {
        let inicio = 1_000_000i64;
        let mut e = EmisorTicks::nuevo(tanda(inicio, 5), inicio);
        assert_eq!(e.total(), 5);
        assert!(!e.terminado());
        let mut emitidos: Vec<(i64, i64, u64)> = Vec::new(); // (t_modelo, t_emit, n)
        let mut ahora = inicio;
        while !e.terminado() {
            for t in e.vencer(ahora, ahora) {
                emitidos.push((t.t_modelo_ms, t.t_emit_ms, t.n));
            }
            ahora += 100; // el latido de 10 ms, muestreado a 100
        }
        assert_eq!(emitidos.len(), 5, "salen todos");
        // El móvil ancla con el primer tick que recibe y entrega con su reloj:
        // cada tick cae `PRE_BUFFER_MS` después de su instante de modelo.
        for (i, (t_modelo, t_emit, n)) in emitidos.iter().enumerate() {
            assert_eq!(*n, i as u64, "el orden de `n` no se rompe");
            let entrega_movil = inicio + (t_modelo - inicio) + PRE_BUFFER_MS;
            assert!(
                entrega_movil - t_emit >= PRE_BUFFER_MS,
                "el tick {n} salió con {} ms de margen",
                entrega_movil - t_emit
            );
            // Y no sale antes de su instante de modelo: el ritmo es el del
            // modelo, no una tromba al pulsar «Emitir».
            assert!(*t_emit >= *t_modelo);
        }
    }

    /// Fila «Traza vencida»: los `t_ms` del modelo son de hace horas. El
    /// anclaje es relativo, así que solo sale el tick 0 — nada de golpe.
    #[test]
    fn una_traza_vencida_empieza_por_el_tick_0_y_no_vuelca() {
        let t0 = 1_700_000_000_000i64; // generada «hace ratos»
        let ahora = 900_000i64;
        let mut e = EmisorTicks::nuevo(tanda(t0, 10), ahora);
        let salen = e.vencer(ahora, ahora);
        assert_eq!(salen.len(), 1, "al pulsar sale UNO, no la traza entera");
        assert_eq!(salen[0].n, 0);
        assert_eq!(salen[0].t_emit_ms, ahora);
        assert!(e.vencer(ahora, ahora).is_empty(), "el segundo espera su segundo");
        assert_eq!(e.vencer(ahora + 1_000, ahora + 1_000).len(), 1);
        assert_eq!(e.primera_entrega_ms(), ahora + PRE_BUFFER_MS);
    }

    /// Fila «Primera tanda»: el receptor arranca el plan con `cargar_ticks` +
    /// `iniciar` y `base = t_modelo_ms` del primer tick; el tick 0 cae en el
    /// pre-buffer.
    #[test]
    fn la_primera_tanda_arranca_el_plan_con_la_base_del_primer_tick() {
        let mut r = ReceptorTicks::nuevo();
        let t = Tick::nuevo(0, 5_000_000, 40.5, -3.7, 36.0, 4.0, true);
        let e = r.recibir(&t, 1_000).expect("tick bueno");
        match e {
            Entrega::Iniciar(json) => {
                let v: serde_json::Value = serde_json::from_str(&json).expect("JSON del feed");
                assert!(v.is_array(), "el feed come una LISTA de ticks: {json}");
                let v = &v[0];
                assert_eq!(v["t_ms"], PRE_BUFFER_MS, "el primero va 2 s por delante");
                assert_eq!(v["lat"], 40.5);
                assert_eq!(v["kmh"], 36.0, "el canal va en m/s y el feed en km/h");
                assert_eq!(v["acc"], 4.0);
                assert_eq!(v["has_fix"], true);
            }
            otro => panic!("se esperaba plan nuevo, llegó {otro:?}"),
        }
        assert_eq!(r.base_modelo_ms(), Some(5_000_000));
        assert!(r.activo());
        // El segundo guarda el espaciado del modelo (1 s).
        let t2 = Tick::nuevo(1, 5_001_000, 40.6, -3.7, 36.0, 4.0, true);
        match r.recibir(&t2, 2_000).expect("tick bueno") {
            Entrega::Anadir(json) => {
                let v: serde_json::Value = serde_json::from_str(&json).unwrap();
                assert_eq!(v[0]["t_ms"], PRE_BUFFER_MS + 1_000);
            }
            otro => panic!("se esperaba añadir, llegó {otro:?}"),
        }
    }

    /// Fila «Primera tanda», columna de error: un tick imposible no toca el
    /// feed. El plan que hubiera sigue intacto.
    #[test]
    fn un_tick_imposible_no_toca_el_feed() {
        let mut r = ReceptorTicks::nuevo();
        let malo = Tick {
            lat: 91.0,
            ..Tick::nuevo(0, 1_000, 40.0, -3.7, 36.0, 4.0, true)
        };
        let e = r.recibir(&malo, 1_000).unwrap_err();
        assert!(e.contains("lat"), "{e}");
        assert_eq!(r.base_modelo_ms(), None, "sin base: el plan no arrancó");
        assert!(!r.activo());
        // Y sigue sin plan tras un buen segundo intento malo por otra razón.
        let nan = Tick {
            lon: f64::NAN,
            ..Tick::nuevo(0, 1_000, 40.0, -3.7, 36.0, 4.0, true)
        };
        assert!(r.recibir(&nan, 1_000).is_err());
        assert_eq!(r.base_modelo_ms(), None);
    }

    /// Fila «Hueco en `n`»: llegan 4 y 7. Los 5 y 6 se declaran perdidos y lo
    /// recibido se entrega igual (un hueco no es protocolo roto).
    #[test]
    fn un_hueco_se_declara_y_lo_recibido_se_entrega() {
        let mut r = ReceptorTicks::nuevo();
        let t0 = Tick::nuevo(0, 0, 40.0, -3.7, 36.0, 4.0, true);
        r.recibir(&t0, 1_000).expect("primero");
        let t4 = Tick::nuevo(4, 4_000, 40.0, -3.7, 36.0, 4.0, true);
        assert!(matches!(r.recibir(&t4, 5_000), Ok(Entrega::Anadir(_))), "lo recibido se entrega");
        assert_eq!(r.perdidos(), &[1, 2, 3], "los que faltaban hasta el 4");
        let t7 = Tick::nuevo(7, 7_000, 40.0, -3.7, 36.0, 4.0, true);
        assert!(matches!(r.recibir(&t7, 8_000), Ok(Entrega::Anadir(_))));
        assert_eq!(r.perdidos(), &[1, 2, 3, 5, 6], "5 y 6, como dice la matriz");
        assert_eq!(r.perdidos_total(), 5);
        let p = r.progreso("sess", 3, Some(0));
        assert_eq!(p.ticks_perdidos, vec![1, 2, 3, 5, 6]);
        assert_eq!(p.n_entregado, 7);
        assert_eq!(p.entregados, 3);
    }

    /// Un salto enorme en `n` no puede costar un bucle enorme: el contador lo
    /// pone el emisor y aquí sólo se lista lo que cabe. Se prueba con un salto
    /// de mil millones — el hilo de la interfaz no se puede quedar ahí.
    #[test]
    fn un_salto_enorme_no_bloquea_el_receptor() {
        let mut r = ReceptorTicks::nuevo();
        r.recibir(&Tick::nuevo(0, 0, 40.0, -3.7, 36.0, 4.0, true), 0).unwrap();
        r.recibir(
            &Tick::nuevo(1_000_000_000, 1_000, 40.0, -3.7, 36.0, 4.0, true),
            1_000,
        )
        .unwrap();
        assert_eq!(r.perdidos_total(), 1_000_000_000 - 1);
        assert_eq!(r.perdidos().len(), MAX_PERDIDOS_LISTA);
        assert_eq!(r.perdidos()[0], 1);
    }

    /// La lista de huecos va acotada: `ctl` no se descarta y no se puede dejar
    /// crecer sin tope con una sesión larga.
    #[test]
    fn los_huecos_listados_van_acotados_y_el_total_no() {
        let mut r = ReceptorTicks::nuevo();
        r.recibir(&Tick::nuevo(0, 0, 40.0, -3.7, 36.0, 4.0, true), 0).unwrap();
        let salto = 1 + MAX_PERDIDOS_LISTA as u64 + 10;
        r.recibir(&Tick::nuevo(salto, 1_000, 40.0, -3.7, 36.0, 4.0, true), 1_000)
            .unwrap();
        let p = r.progreso("s", 1, Some(0));
        assert_eq!(p.ticks_perdidos.len(), MAX_PERDIDOS_LISTA);
        assert_eq!(p.perdidos_total, MAX_PERDIDOS_LISTA as u64 + 10);
    }

    /// Fila «Re-emisión»: un `n` ≤ el último visto re-ancla el plan desde ese
    /// tick, sin mezclar con la tanda anterior.
    #[test]
    fn una_reemision_reancla_sin_mezclar() {
        let mut r = ReceptorTicks::nuevo();
        r.recibir(&Tick::nuevo(0, 0, 40.0, -3.7, 36.0, 4.0, true), 0).unwrap();
        r.recibir(&Tick::nuevo(1, 1_000, 40.0, -3.7, 36.0, 4.0, true), 1_000).unwrap();
        r.recibir(&Tick::nuevo(2, 2_000, 40.0, -3.7, 36.0, 4.0, true), 2_000).unwrap();
        // «Emitir» otra vez: el emisor vuelve al tick 0 de una traza cuya base
        // de modelo es otra (la traza se regeneró entre medias).
        let re = Tick::nuevo(0, 900_000, 41.0, -3.8, 10.0, 5.0, true);
        match r.recibir(&re, 10_000).expect("re-emisión") {
            Entrega::Iniciar(json) => {
                let v: serde_json::Value = serde_json::from_str(&json).unwrap();
                assert_eq!(v[0]["t_ms"], PRE_BUFFER_MS, "la base es la del tick nuevo");
                assert_eq!(v[0]["lat"], 41.0);
            }
            otro => panic!("la re-emisión tiene que re-anclar, llegó {otro:?}"),
        }
        assert_eq!(r.base_modelo_ms(), Some(900_000));
        // Y el que sigue se mide contra la base nueva, no contra la vieja.
        match r
            .recibir(&Tick::nuevo(1, 901_000, 41.1, -3.8, 10.0, 5.0, true), 11_000)
            .unwrap()
        {
            Entrega::Anadir(json) => {
                let v: serde_json::Value = serde_json::from_str(&json).unwrap();
                assert_eq!(v[0]["t_ms"], PRE_BUFFER_MS + 1_000);
            }
            otro => panic!("{otro:?}"),
        }
    }

    /// Fila «Corte a mitad»: el receptor suelta el plan (para que el orquestador
    /// vacíe la cola del feed) y conserva el último `n`, de modo que la
    /// re-emisión se reconoce. Nada de ticks inventados.
    #[test]
    fn el_corte_suelta_el_plan_y_no_inventa_ticks() {
        let mut r = ReceptorTicks::nuevo();
        r.recibir(&Tick::nuevo(0, 0, 40.0, -3.7, 36.0, 4.0, true), 0).unwrap();
        r.recibir(&Tick::nuevo(1, 1_000, 40.0, -3.7, 36.0, 4.0, true), 1_000).unwrap();
        r.parar();
        assert!(!r.activo());
        assert_eq!(r.base_modelo_ms(), None, "sin base no hay plan");
        assert_eq!(r.ultimo_n(), Some(1), "el último n no se olvida");
        assert_eq!(r.n_entregado(0), -1, "sin plan no se publica un n");
        assert_eq!(r.perdidos().len(), 0, "un corte no es un hueco");
        // Si vuelve el enlace y el emisor re-emite, se re-ancla solo.
        match r
            .recibir(&Tick::nuevo(0, 500_000, 40.0, -3.7, 36.0, 4.0, true), 20_000)
            .unwrap()
        {
            Entrega::Iniciar(_) => {}
            otro => panic!("{otro:?}"),
        }
    }

    /// El retardo se publica **quitando** el desfase de relojes: el número que
    /// lee el humano es lo que tardó el cable. La convención es la de
    /// `MuestraReloj` en 2.4: `desfase = D − P` = cuánto va por delante el reloj
    /// del diseñador respecto del del teléfono.
    ///
    /// Esta prueba estaba escrita con la convención inversa y por eso el fallo
    /// de signo vivió dentro de ella: aquí cada caso se razona por separado.
    #[test]
    fn el_retardo_se_publica_sin_el_desfase_de_relojes() {
        // Caso 1: el diseñador va 200 ms POR DELANTE (desfase +200). Un viaje
        // perfecto de 0 ms daría P_recibido = 1_000 − 200 = 800.
        let mut r = ReceptorTicks::nuevo();
        let mut t = Tick::nuevo(0, 0, 40.0, -3.7, 36.0, 4.0, true);
        t.t_emit_ms = 1_000;
        r.recibir(&t, 800).unwrap();
        let p = r.progreso("sess", 0, Some(200));
        assert_eq!(p.retardo_emision_ms, 0, "sin viaje, 0 ms: no −600 ni +600");
        // Caso 2: el mismo reloj, 450 ms de cable. El teléfono lee 1_250: la
        // diferencia cruda (250) NO es el retardo, y restar el desfase daría 50.
        let mut r = ReceptorTicks::nuevo();
        let mut t = Tick::nuevo(0, 0, 40.0, -3.7, 36.0, 4.0, true);
        t.t_emit_ms = 1_000;
        r.recibir(&t, 1_250).unwrap();
        let p = r.progreso("sess", 0, Some(200));
        assert_eq!(p.retardo_emision_ms, 450, "250 de crudo + 200 de desfase");
        assert_eq!(p.reloj_offset_ms, 200, "y el desfase va en el mismo mensaje");
        // Caso 3: el diseñador va 200 ms POR DETRÁS (desfase −200): crudo 250
        // son 50 de viaje.
        let mut r = ReceptorTicks::nuevo();
        let mut t = Tick::nuevo(0, 0, 40.0, -3.7, 36.0, 4.0, true);
        t.t_emit_ms = 1_000;
        r.recibir(&t, 1_250).unwrap();
        assert_eq!(r.progreso("sess", 0, Some(-200)).retardo_emision_ms, 50);
        // Sin muestra de reloj, o sin tick sellado, NO se publica un retardo que
        // lo parezca: `-1` y la pantalla dirá «sin medir».
        let mut r2 = ReceptorTicks::nuevo();
        assert_eq!(r2.progreso("sess", 0, None).retardo_emision_ms, RETARDO_SIN_MEDIR);
        r2.recibir(&Tick::nuevo(0, 0, 40.0, -3.7, 36.0, 4.0, true), 5).unwrap();
        assert_eq!(
            r2.progreso("s", 0, Some(0)).retardo_emision_ms,
            RETARDO_SIN_MEDIR,
            "el tick venía sin t_emit_ms: no hay nada que restar"
        );
    }

    /// `n_entregado` traduce el contador del feed (lo que él lleva entregado) al
    /// `n` del tick correspondiente, y no se inventa uno cuando el contador es
    /// más largo que el plan (justo después de re-anclar).
    #[test]
    fn n_entregado_traduce_el_contador_del_feed() {
        let mut r = ReceptorTicks::nuevo();
        r.recibir(&Tick::nuevo(10, 0, 40.0, -3.7, 36.0, 4.0, true), 0).unwrap();
        r.recibir(&Tick::nuevo(11, 1_000, 40.0, -3.7, 36.0, 4.0, true), 1_000).unwrap();
        assert_eq!(r.n_entregado(0), -1, "nada entregado todavía");
        assert_eq!(r.n_entregado(1), 10);
        assert_eq!(r.n_entregado(2), 11);
        // Contador del feed desfasado respecto del plan (re-anclaje a medias):
        // se queda con lo último que sí se sabe, no con un `n` inventado.
        assert_eq!(r.n_entregado(9), 11);
    }

    /// Fila «Cola `tick` desbordada»: la cola no descarta ticks; avisa con
    /// `TickDesbordado` y quien manda corta la sesión. Aquí se prueba lo que
    /// toca a este módulo: el emisor no adelanta trabajo ni pierde nada.
    #[test]
    fn el_tick_desbordado_corta_y_no_descarta() {
        let mut cola = ColaEmision::nueva();
        // 20 000 ticks (5 h y media a 1 Hz) para pasarse del tope de 1 MiB de
        // la cola `tick` sin necesidad de inventarse cuadros gigantes.
        let mut e = EmisorTicks::nuevo(tanda(0, 20_000), 0);
        let mut sec = 0u32;
        let mut error = None;
        let mut ahora = 0i64;
        while error.is_none() && !e.terminado() {
            for t in e.vencer(ahora, ahora) {
                let carga = serde_json::to_vec(&t).unwrap();
                let bytes = encuadrar(TipoCtl::Tick, Canal::Tick, sec, &carga);
                sec = sec.wrapping_add(1);
                if let Err(err) = cola.encolar(Pendiente::nuevo(Canal::Tick, sec, bytes, 0), 0) {
                    error = Some(err);
                    break;
                }
            }
            ahora += 1_000;
        }
        match error {
            Some(ErrorEmision::TickDesbordado { bytes }) => {
                assert!(bytes > TOPE_TICK / 2, "se llenó de verdad ({bytes} B)");
            }
            otro => panic!("se esperaba TickDesbordado, llegó {otro:?}"),
        }
        assert_eq!(
            cola.estado().por_canal[Canal::Tick.indice()].descartados,
            0,
            "ni un tick descartado (SM-C3)"
        );
    }

    /// El tick viaja por su canal y con la forma del contrato: lo que el otro
    /// extremo lee son las claves congeladas, no las de Rust.
    #[test]
    fn el_tick_lleva_las_claves_del_contrato() {
        let mut t = Tick::nuevo(7, 1_234, 40.5, -3.7, 36.0, 4.0, true);
        t.t_emit_ms = 999;
        let s = serde_json::to_string(&t).unwrap();
        for clave in ["\"n\":", "\"t_modelo_ms\":", "\"lat\":", "\"lon\":", "\"spd_ms\":", "\"acc_m\":", "\"ok\":", "\"t_emit_ms\":"] {
            assert!(s.contains(clave), "falta {clave} en {s}");
        }
        assert_eq!(t.spd_ms, 10.0, "36 km/h son 10 m/s");
        // Y el ida y vuelta no pierde nada.
        let v: Tick = serde_json::from_str(&s).unwrap();
        assert_eq!(v, t);
        // Un receptor que no conoce `t_emit_ms` lo ignora sin romperse.
        let viejo = r#"{"n":1,"t_modelo_ms":2,"lat":1.0,"lon":2.0,"spd_ms":3.0,"acc_m":4.0,"ok":true}"#;
        let v: Tick = serde_json::from_str(viejo).expect("campo ausente");
        assert_eq!(v.t_emit_ms, 0);
    }

    /// El viaje completo por el cable, tal y como lo hacen los dos armazones:
    /// el diseñador encuadra el `tick` por `Canal::Tick`, el teléfono lo absorbe
    /// y lo analiza, y el receptor lo convierte en tanda del feed. Si el tipo o
    /// el canal se cruzaran, `analizar_cuadro` lo diría — y eso es justo lo que
    /// antes impedía que un tick llegase a su destino.
    #[test]
    fn el_tick_va_y_vuelve_por_el_cable() {
        use crate::enlace::canal::quadro::{absorber, descuadrar, Absorcion};
        use crate::enlace::canal::mensajes::Mensaje;

        let mut e = EmisorTicks::nuevo(tanda(1_000, 3), 1_000);
        let mut receptor = ReceptorTicks::nuevo();
        let mut cable = Vec::new();
        let mut sec = 0u32;
        let mut ahora = 1_000i64;
        let mut entregas = 0usize;
        while !e.terminado() {
            for t in e.vencer(ahora, ahora) {
                let carga = serde_json::to_vec(&t).unwrap();
                cable.extend_from_slice(&encuadrar(TipoCtl::Tick, Canal::Tick, sec, &carga));
                sec = sec.wrapping_add(1);
            }
            // Lo que hace el teléfono con lo que le llega.
            for a in absorber(&mut cable, 64) {
                let Absorcion::Cuadro(c) = a else { continue };
                let entrada = Mensaje::analizar_cuadro(&c).expect("tick por su canal");
                let Mensaje::Tick(t) = entrada.mensaje else {
                    panic!("se esperaba un tick, llegó {:?}", entrada.mensaje);
                };
                match receptor.recibir(&t, ahora).expect("tick entregable") {
                    Entrega::Iniciar(_) | Entrega::Anadir(_) => entregas += 1,
                    Entrega::Reanclar(_) => {
                        panic!("sin controles, ningún plan nace de un control")
                    }
                    Entrega::Descartado => panic!("sin controles, nada se descarta"),
                }
            }
            ahora += 1_000;
        }
        assert_eq!(entregas, 3, "los tres ticks cruzaron el cable");
        assert_eq!(receptor.perdidos_total(), 0, "sin huecos");
        assert_eq!(cable.len(), 0, "no quedó medio cuadro en el búfer");
        // Y el progreso de vuelta también cruza por `ctl`.
        let p = receptor.progreso("sess-1", 3, Some(12));
        let bytes = encuadrar(TipoCtl::ProgresoSesion, Canal::Ctl, sec, &serde_json::to_vec(&p).unwrap());
        let mut copia = bytes.clone();
        let cuadro = match descuadrar(&mut copia) {
            Absorcion::Cuadro(c) => c,
            otro => panic!("{otro:?}"),
        };
        let entrada = Mensaje::analizar_cuadro(&cuadro).expect("el progreso por ctl");
        match entrada.mensaje {
            Mensaje::ProgresoSesion(p2) => {
                assert_eq!(p2, p, "ida y vuelta sin perder un campo");
                assert_eq!(p2.entregados, 3);
            }
            otro => panic!("{otro:?}"),
        }
    }

    /// `session_progress` es un documento que QML y el humo leen tal cual.
    #[test]
    fn el_progreso_es_json_con_las_claves_del_contrato() {
        let mut r = ReceptorTicks::nuevo();
        r.recibir(&Tick::nuevo(0, 0, 40.0, -3.7, 36.0, 4.0, true), 0).unwrap();
        r.recibir(&Tick::nuevo(3, 3_000, 40.0, -3.7, 36.0, 4.0, true), 3_000).unwrap();
        let s = serde_json::to_string(&r.progreso("abc123", 1, Some(7))).unwrap();
        let v: serde_json::Value = serde_json::from_str(&s).expect("JSON");
        assert_eq!(v["sesion_id"], "abc123");
        assert_eq!(v["n_entregado"], 0);
        assert_eq!(v["entregados"], 1);
        assert!(v["retardo_emision_ms"].is_number());
        assert_eq!(v["reloj_offset_ms"], 7);
        assert_eq!(v["ticks_perdidos"].as_array().unwrap().len(), 2);
        assert_eq!(v["perdidos_total"], 2);
    }
        // ── Lo que trajeron las correcciones de la revisión ─────────────────────

    /// El emisor renumera `n` tras ordenar: el contador es el índice de emisión
    /// (contrato §4), no algo que traiga de fuera. Con un llamador que numerase
    /// en desorden, el móvil re-anclaría en cada tick y la tanda se perdería sin
    /// ruido — y aquí se vería todo correcto.
    #[test]
    fn el_emisor_renumera_ordenando_por_instante_de_modelo() {
        let desorden = vec![
            Tick::nuevo(42, 2_000, 40.0, -3.7, 36.0, 4.0, true),
            Tick::nuevo(7, 0, 40.0, -3.7, 36.0, 4.0, true),
            Tick::nuevo(99, 1_000, 40.0, -3.7, 36.0, 4.0, true),
        ];
        let mut e = EmisorTicks::nuevo(desorden, 0);
        let salen = e.vencer(10_000, 10_000);
        let ns: Vec<u64> = salen.iter().map(|t| t.n).collect();
        assert_eq!(ns, vec![0, 1, 2], "renumerados en el orden de emisión");
        let instantes: Vec<i64> = salen.iter().map(|t| t.t_modelo_ms).collect();
        assert_eq!(instantes, vec![0, 1_000, 2_000], "y en el orden del modelo");
    }

    /// Un latido no puede encolar una traza entera si el reloj de emisión
    /// adelantó de golpe: sale un máximo, y lo demás sale después, tarde pero
    /// en orden y sin perder ni agrupar un solo tick (SM-C3).
    #[test]
    fn un_latido_no_vuelca_la_traza_entera() {
        let total = VENCER_MAX_POR_LATIDO + 300;
        let mut e = EmisorTicks::nuevo(tanda(0, total), 0);
        let primero = e.vencer(10_000_000, 0);
        assert_eq!(primero.len(), VENCER_MAX_POR_LATIDO, "un latido se acota");
        let segundo = e.vencer(10_000_000, 0);
        assert_eq!(
            segundo.first().unwrap().n,
            VENCER_MAX_POR_LATIDO as u64,
            "lo que no cabía continúa por donde iba"
        );
        let mut vistos: Vec<u64> = primero.iter().map(|t| t.n).collect();
        vistos.extend(segundo.iter().map(|t| t.n));
        while !e.terminado() {
            vistos.extend(e.vencer(10_000_000, 0).iter().map(|t| t.n));
        }
        assert_eq!(vistos.len(), total, "no se perdió ninguno");
        assert_eq!(vistos, (0..total as u64).collect::<Vec<u64>>(), "y en orden");
    }

    /// Fila «Corte a mitad» vuelta a arrancar: tras `parar()` puede seguir
    /// llegando un `n` mayor (quien llama no es este tipo). Soltar la base no
    /// puede costar un pánico en un slot de Qt: re-ancla.
    #[test]
    fn tras_parar_un_n_que_avanza_reancla_en_vez_de_reventar() {
        let mut r = ReceptorTicks::nuevo();
        r.recibir(&Tick::nuevo(0, 0, 40.0, -3.7, 36.0, 4.0, true), 0).unwrap();
        r.recibir(&Tick::nuevo(1, 1_000, 40.0, -3.7, 36.0, 4.0, true), 1_000)
            .unwrap();
        r.parar();
        match r
            .recibir(&Tick::nuevo(2, 9_000, 40.0, -3.7, 36.0, 4.0, true), 9_000)
            .expect("re-ancla, no panica")
        {
            Entrega::Iniciar(j) => {
                let v: serde_json::Value = serde_json::from_str(&j).unwrap();
                assert_eq!(v[0]["t_ms"], PRE_BUFFER_MS, "la base es la del tick nuevo");
            }
            otro => panic!("se esperaba plan nuevo, llegó {otro:?}"),
        }
        assert!(r.activo());
    }

    /// Los huecos son de la emisión, no de la sesión: una re-emisión no arrastra
    /// los de la tanda anterior, o el «0 ticks perdidos» describiría otra cosa.
    #[test]
    fn la_reemision_no_arrastra_los_huecos_de_antes() {
        let mut r = ReceptorTicks::nuevo();
        r.recibir(&Tick::nuevo(0, 0, 40.0, -3.7, 36.0, 4.0, true), 0).unwrap();
        r.recibir(&Tick::nuevo(5, 5_000, 40.0, -3.7, 36.0, 4.0, true), 5_000)
            .unwrap();
        assert_eq!(r.perdidos_total(), 4, "1, 2, 3 y 4 no llegaron");
        // Emisión nueva: el emisor vuelve al tick 0.
        r.recibir(&Tick::nuevo(0, 20_000, 40.0, -3.7, 36.0, 4.0, true), 20_000)
            .unwrap();
        assert_eq!(r.perdidos(), &[] as &[u64], "la cuenta de huecos empieza de cero");
        assert_eq!(r.perdidos_total(), 0);
    }

    /// La ventana del plan es acotada, y si el contador del feed señala más
    /// atrás de lo recordado se publica el último `n` conocido: un `n` adivinado
    /// en la pantalla del diseñador es peor que uno viejo y honesto.
    #[test]
    fn la_ventana_del_plan_se_acota_sin_inventar_n() {
        let mut r = ReceptorTicks::nuevo();
        for i in 0..(MAX_PLAN_ENTREGAS + 10) as u64 {
            r.recibir(&Tick::nuevo(i, i as i64 * 1_000, 40.0, -3.7, 36.0, 4.0, true), 0)
                .unwrap();
        }
        // Lo que la ventana recuerda todavía se traduce bien.
        assert_eq!(
            r.n_entregado(MAX_PLAN_ENTREGAS + 10),
            (MAX_PLAN_ENTREGAS + 9) as i64
        );
        // Y lo que quedó fuera se responde con el último `n`, no con el primero.
        assert_eq!(r.n_entregado(1), r.ultimo_n().unwrap() as i64);
    }

    /// `emision_fin` (tipo 16) viaja por `ctl` y por el de `tick` es error de
    /// protocolo: el registro está cerrado por canal también para el aviso de
    /// fin.
    #[test]
    fn el_fin_de_emision_va_por_ctl_y_solo_por_ctl() {
        use crate::enlace::canal::mensajes::Mensaje;
        let fin = EmisionFin::nuevo("sess-1", 12, EmisionFin::TERMINADA);
        let bytes = encuadrar(TipoCtl::EmitioFin, Canal::Ctl, 3, &serde_json::to_vec(&fin).unwrap());
        let mut copia = bytes.clone();
        let cuadro = match crate::enlace::canal::quadro::descuadrar(&mut copia) {
            crate::enlace::canal::quadro::Absorcion::Cuadro(c) => c,
            otro => panic!("{otro:?}"),
        };
        match Mensaje::analizar_cuadro(&cuadro).expect("aviso por ctl").mensaje {
            Mensaje::EmisionFin(f) => {
                assert_eq!(f, fin);
                assert!(f.es_terminada());
            }
            otro => panic!("{otro:?}"),
        }
        // Por el canal de los ticks no entra.
        let mal = encuadrar(TipoCtl::EmitioFin, Canal::Tick, 4, &serde_json::to_vec(&fin).unwrap());
        let mut copia = mal;
        let cuadro = match crate::enlace::canal::quadro::descuadrar(&mut copia) {
            crate::enlace::canal::quadro::Absorcion::Cuadro(c) => c,
            otro => panic!("{otro:?}"),
        };
        let err = Mensaje::analizar_cuadro(&cuadro).expect_err("un aviso de fin por `tick`");
        assert!(err.contains("ctl"), "el error dice por dónde iba: {err}");
        // El motivo viaja tal cual: «terminada» no vacía la cola; «cortada», sí.
        assert!(!EmisionFin::nuevo("s", 1, EmisionFin::CORTADA).es_terminada());
    }

    /// Fila «Final de emisión»: tras `emision_fin` el teléfono NO calla de
    /// golpe. El feed aún tiene pre-buffer por delante y lo que se entrega
    /// después hay que contarlo; si no, el diseñador se queda con «entregados
    /// N−2» siempre, y el humo con un umbral imposible.
    #[test]
    fn tras_el_fin_se_sigue_informando_hasta_que_la_cola_se_agota() {
        let mut r = ReceptorTicks::nuevo();
        for i in 0..3u64 {
            r.recibir(&Tick::nuevo(i, i as i64 * 1_000, 40.0, -3.7, 36.0, 4.0, true), 0)
                .unwrap();
        }
        assert!(r.siguiente_informe(1), "en marcha: se informa cada segundo");
        r.finalizar();
        assert!(!r.activo(), "el diseñador ya no manda ticks");
        assert!(r.informa_aun() && r.en_cierre());
        // El feed sigue entregando: cada informe con cifra nueva sale.
        assert!(r.siguiente_informe(2));
        assert!(r.siguiente_informe(3), "la cola se está vaciando");
        // Y cuando se para, se aguantan INFORMES_QUIETO informes más (el
        // contador se sondea y puede ir uno por detrás) antes de callar.
        assert!(r.siguiente_informe(3));
        assert!(r.siguiente_informe(3), "el último informe lleva la cifra final");
        assert!(!r.siguiente_informe(3), "después, silencio");
        assert!(!r.informa_aun(), "y el teléfono vuelve a reposar");
    }

    /// Un `emision_fin` no es un corte: si el diseñador sigue mandando (re-emisión
    /// sin mediar «Dejar emitir»), el aviso queda anulado y se sigue contando.
    #[test]
    fn un_tick_despues_del_fin_anula_el_aviso() {
        let mut r = ReceptorTicks::nuevo();
        r.recibir(&Tick::nuevo(0, 0, 40.0, -3.7, 36.0, 4.0, true), 0).unwrap();
        r.finalizar();
        assert!(r.en_cierre());
        r.recibir(&Tick::nuevo(0, 5_000, 40.0, -3.7, 36.0, 4.0, true), 5_000)
            .unwrap();
        assert!(!r.en_cierre(), "volvió la emisión");
        assert!(r.activo());
        // El corte sí calla al instante: no hay cola que vaciar.
        r.parar();
        assert!(!r.informa_aun());
        assert!(!r.siguiente_informe(9));
    }

    /// El constructor desde el modelo hace la conversión de unidades del
    /// contrato (km/h → m/s) y `tanda_json` escribe las claves congeladas: es lo
    /// que firma la capa Qt, para que no haya dos versiones del documento.
    #[test]
    fn desde_el_modelo_se_convierten_unidades_y_escribe_serde() {
        let t = Tick::desde_modelo(3, 1_000, 40.4168, -3.7038, 36.0, 4.0, true);
        assert!((t.spd_ms - 10.0).abs() < 1e-12, "36 km/h son 10 m/s");
        let s = Tick::tanda_json(&[t]).unwrap();
        let v: serde_json::Value = serde_json::from_str(&s).unwrap();
        assert_eq!(v.as_array().unwrap().len(), 1);
        for clave in ["n", "t_modelo_ms", "lat", "lon", "spd_ms", "acc_m", "ok", "t_emit_ms"] {
            assert!(v[0].get(clave).is_some(), "falta {clave} en {s}");
        }
        assert_eq!(v[0]["n"], 3);
    }

    // ── 2.6: el control de la reproducción ───────────────────────────────

    /// Emisor con el que se puede jugar: diez ticks a 1 Hz desde el instante 0.
    fn emisor(n: usize) -> EmisorTicks {
        EmisorTicks::nuevo(tanda(0, n), 0)
    }

    /// Fila «pause con cola llena» y «resume»: las dos puntas se congelan. Al
    /// reanudar no sale una ráfaga con lo que venció durante la pausa, y el
    /// espaciado sigue siendo el del modelo (D2).
    #[test]
    fn la_pausa_congela_el_emisor_y_reanudar_continua_sin_rafaga() {
        let mut e = emisor(10);
        assert_eq!(e.vencer(0, 0).len(), 1, "el tick 0 sale en su instante");
        assert_eq!(e.desde_n(), 1, "el siguiente es el 1");
        assert!(e.pausar(500));
        // Diez segundos parado: no sale nada, ni ahora ni más tarde.
        for ahora in [1_000, 5_000, 10_000] {
            assert!(e.vencer(ahora, ahora).is_empty(), "en pausa no sale nada");
        }
        assert!(!e.pausar(600), "ya estaba en pausa");
        assert!(e.reanudar(10_000));
        assert!(!e.reanudar(10_000), "reanudar sin pausa no inventa nada");
        // El tick 1 estaba previsto en 1_000; la ancla corrió 9_500 → toca a
        // 10_500. Ni antes (no se adelanta) ni en bloque (no se agrupa ni se
        // dispara).
        assert!(e.vencer(10_000, 10_000).is_empty());
        let salio = e.vencer(10_500, 10_500);
        assert_eq!(salio.len(), 1);
        assert_eq!(salio[0].n, 1);
        assert_eq!(e.vencer(11_500, 11_500)[0].n, 2, "el ritmo sigue a 1 Hz");
    }

    /// Un control aplicado *durante* la pausa mueve la ancla, y el contador de la
    /// pausa se pone en ese instante: si no, al reanudar se sumaría el rato
    /// parado de antes y el primer tick del ritmo nuevo saldría con ese retraso
    /// encima — un `2×` que sale tarde es un `2×` roto.
    #[test]
    fn un_control_durante_la_pausa_no_se_compra_el_reloj() {
        let mut e = emisor(10);
        e.pausar(0);
        e.velocidad(200, 700_000); // doce minutos parado y un cambio de ritmo en medio
        e.reanudar(720_000);
        assert_eq!(e.vencer(720_000, 720_000).len(), 1, "el primer tick sale al reanudar");
        assert_eq!(e.plazo_emision_ms(1), Some(720_500), "y el ritmo nuevo cuenta desde ahí");
        // Igual con un salto: el cursor se mueve en pausa y al reanudar manda él.
        let mut f = emisor(10);
        f.ir_a_ms(5_000, 0).expect("dentro");
        f.pausar(10);
        f.ir_a_ms(1_000, 300_000).expect("dentro");
        f.reanudar(400_000);
        assert_eq!(
            f.vencer(400_000, 400_000)[0].t_modelo_ms,
            1_000,
            "el salto pedido en pausa manda"
        );
    }

    /// Un `speed` o un `seek` con la emisión congelada no la descongela: mientras
    /// el emisor no suelte ticks, el teléfono tiene que decir «en pausa» — lo
    /// mismo que su dueño. Deshacerla aquí pintaría un «en marcha» sobre un enlace
    /// mudo.
    #[test]
    fn cortar_el_plan_no_deshace_la_pausa() {
        let mut r = ReceptorTicks::nuevo();
        r.recibir(&Tick::nuevo(0, 0, 40.0, -3.7, 36.0, 4.0, true), 0).unwrap();
        r.control(&Reproduccion::pausar(1), 10).unwrap();
        r.control(&Reproduccion::velocidad(200, 1), 20).unwrap();
        assert!(r.en_pausa(), "la pausa la manda el emisor, no un corte de plan");
        assert_eq!(r.progreso("s", 0, None).factor_x100, 200, "el ritmo nuevo sí se apunta");
    }

    /// Un salto ATRÁS visto por el móvil. Es el caso que el humo del 22/11 sacó:
    /// con `n` atado al índice de la traza, retroceder daba un `desde_n` más
    /// pequeño que lo ya entregado, y los ticks del punto anterior que aún volaban
    /// se aceptaban como si fueran del nuevo. Con el contador de emisión por
    /// delante del cursor, el corte los alcanza y el plan arranca limpio.
    #[test]
    fn un_salto_atras_corta_lo_que_vuela_del_punto_antiguo() {
        let mut e = emisor(30);
        let vuelan = e.vencer(19_000, 19_000);
        assert_eq!(vuelan.len(), 20, "veinte ticks de una traza a 1 Hz");
        let ultimo_viejo = vuelan.last().map(|t| t.n).unwrap_or(0);
        e.ir_a_ms(2_000, 19_000).expect("dentro");
        let desde_n = e.desde_n();
        assert!(desde_n > ultimo_viejo, "el corte va por delante de lo que vuela");
        let nuevos = e.vencer(19_000, 19_000);
        assert_eq!(nuevos.len(), 1);
        assert_eq!(nuevos[0].t_modelo_ms, 2_000, "y lo que sale es el punto pedido");
        // El teléfono iba por el 19 cuando llega el `ctl`; después se presentan
        // tardes los dos últimos del punto viejo.
        let mut r = ReceptorTicks::nuevo();
        for t in &vuelan {
            r.recibir(t, 0).expect("entregable");
        }
        r.control(&Reproduccion::buscar_ms(2_000, desde_n), 0).expect("el salto es válido");
        for t in &vuelan[18..20] {
            assert_eq!(
                r.recibir(t, 0).unwrap(),
                Entrega::Descartado,
                "el {} llegó tarde del punto viejo",
                t.n
            );
        }
        let Entrega::Reanclar(c) = r.recibir(&nuevos[0], 0).unwrap() else {
            panic!("el primer tick del punto nuevo re-ancla");
        };
        assert!(c.contains("\"t_ms\":400"), "colchón de control: {c}");
        assert_eq!(r.perdidos_total(), 0, "retroceder por orden humana no es un hueco");
    }

    /// Fila «speed 2»: el espaciado se divide y la velocidad declarada se
    /// multiplica (FR-21), porque la misma distancia en la mitad de tiempo es el
    /// doble de velocidad.
    #[test]
    fn la_velocidad_nueva_divide_el_espaciado_y_reescala_lo_que_sale() {
        let mut e = emisor(10);
        assert_eq!(e.vencer(0, 0)[0].spd_ms, 10.0, "36 km/h = 10 m/s");
        e.velocidad(200, 1_000);
        let a_1000 = e.vencer(1_000, 1_000);
        assert_eq!(a_1000.len(), 1, "el tick 1 sale al cambiar el ritmo");
        assert_eq!(a_1000[0].n, 1);
        assert_eq!(a_1000[0].spd_ms, 20.0, "a 2× la velocidad declarada se duplica");
        assert!(e.vencer(1_200, 1_200).is_empty(), "el 2 aún no toca");
        let despues = e.vencer(1_500, 1_500);
        assert_eq!(despues[0].n, 2, "espaciado de 500 ms: la mitad");
        assert_eq!(despues[0].spd_ms, 20.0);
        // Y a 1,5× el redondeo no se acumula: cada plazo se mide desde el ancla,
        // no sumando el anterior (eso derivaría 0,33 ms por tick, tres segundos
        // cada dos horas de traza).
        let mut f = emisor(10);
        f.velocidad(150, 0);
        let plazos: Vec<i64> = (0..6).map(|i| f.plazo_emision_ms(i).unwrap()).collect();
        assert_eq!(plazos, vec![0, 666, 1_333, 2_000, 2_666, 3_333], "sin arrastre del resto");
    }

    /// Fila «speed 2» pero en el **móvil**: el plan se aprieta. El emisor ya
    /// soltaba los ticks a la mitad de espaciado, pero el teléfono planifica sobre
    /// los `t_modelo` de la traza, y mientras no los dividiera el coche seguía
    /// andando al ritmo viejo: el 22/11 se midió recibiendo 20/s y entregando 10/s.
    #[test]
    fn el_ritmo_nuevo_aprieta_el_plan_del_movil() {
        let mut r = ReceptorTicks::nuevo();
        let t0 = Tick::nuevo(0, 0, 40.0, -3.7, 36.0, 4.0, true);
        let Entrega::Iniciar(cero) = r.recibir(&t0, 0).unwrap() else {
            panic!("debería empezar un plan");
        };
        assert!(cero.contains("\"t_ms\":2000"), "a 1× los 2 s del contrato: {cero}");
        r.control(&Reproduccion::velocidad(200, 1), 0).unwrap();
        let t1 = Tick::nuevo(1, 100, 40.0, -3.7, 72.0, 4.0, true);
        let Entrega::Reanclar(primero) = r.recibir(&t1, 0).unwrap() else {
            panic!("el 2× empieza plan nuevo");
        };
        assert!(
            primero.contains("\"t_ms\":400"),
            "el colchón es tiempo de cable, no de traza: {primero}"
        );
        let t2 = Tick::nuevo(2, 200, 40.0, -3.7, 72.0, 4.0, true);
        let Entrega::Anadir(sigue) = r.recibir(&t2, 0).unwrap() else {
            panic!("el plan continúa");
        };
        assert!(sigue.contains("\"t_ms\":450"), "100 ms de traza a 2× son 50: {sigue}");
        // Y al volver a 1× el plan recobra el espaciado de la traza: el factor es
        // del momento de planificar, no una marca que se queda en el tick.
        r.control(&Reproduccion::velocidad(100, 2), 0).unwrap();
        let t3 = Tick::nuevo(3, 300, 40.0, -3.7, 36.0, 4.0, true);
        let Entrega::Reanclar(vuelta) = r.recibir(&t3, 0).unwrap() else {
            panic!("el 1× empieza plan nuevo");
        };
        assert!(vuelta.contains("\"t_ms\":400"), "de vuelta a 1×: {vuelta}");
        let t4 = Tick::nuevo(4, 400, 40.0, -3.7, 36.0, 4.0, true);
        let Entrega::Anadir(otra) = r.recibir(&t4, 0).unwrap() else {
            panic!("el plan continúa");
        };
        assert!(otra.contains("\"t_ms\":500"), "100 ms otra vez: {otra}");
    }

    /// Un factor que no divide justo (3× sobre una traza de 100 ms) no debe
    /// arrastrar el plan: cada distancia se redondea contra la base, no se suma el
    /// anterior truncado. 40 ticks a 33,33 ms no pueden acabar en 1320.
    #[test]
    fn un_factor_que_no_divide_justo_no_arrastra_el_plan() {
        let mut saltos = Vec::new();
        let mut anterior = PRE_BUFFER_CONTROL_MS;
        for i in 1..=40i64 {
            let t = Tick::nuevo(i as u64, i * 100, 40.0, -3.7, 36.0, 4.0, true);
            let t_feed = t.t_feed_ms(0, PRE_BUFFER_CONTROL_MS, 300);
            saltos.push(t_feed - anterior);
            anterior = t_feed;
        }
        assert!(
            saltos.iter().all(|s| (33..=34).contains(s)),
            "100 ms de traza a 3× son 33 o 34: {saltos:?}"
        );
        assert_eq!(
            anterior,
            1_333 + PRE_BUFFER_CONTROL_MS,
            "40 ticks después sigue en su sitio, sin deriva"
        );
    }

    /// El plan renace con el control y la cuenta del feed no. Sin casar las dos en
    /// el corte, el índice se come lo entregado antes: el 22/11 el panel decía
    /// `n=170` con `entregados=77`.
    #[test]
    fn el_corte_de_un_control_no_desplaza_el_n_publicado() {
        let mut r = ReceptorTicks::nuevo();
        for i in 0..30u64 {
            let t = Tick::nuevo(i, i as i64 * 100, 40.0, -3.7, 36.0, 4.0, true);
            r.recibir(&t, 0).unwrap();
        }
        assert_eq!(r.n_entregado(30), 29, "a 1× el feed va por el 29");
        r.control(&Reproduccion::velocidad(200, 30), 0).unwrap();
        r.marcar_base_entregados(30);
        assert_eq!(r.n_entregado(30), -1, "del plan nuevo aún no ha salido nada");
        for i in 30..35u64 {
            let t = Tick::nuevo(i, i as i64 * 100, 40.0, -3.7, 72.0, 4.0, true);
            r.recibir(&t, 0).unwrap();
        }
        assert_eq!(r.n_entregado(31), 30, "lo primero del plan nuevo es el 30");
        assert_eq!(r.n_entregado(35), 34, "y cinco entregas después, el 34");
        // Una emisión nueva sí reinicia las dos cuentas a la vez.
        r.parar();
        let Entrega::Iniciar(_) = r
            .recibir(&Tick::nuevo(0, 0, 40.0, -3.7, 36.0, 4.0, true), 0)
            .unwrap()
        else {
            panic!("emisión nueva: plan nuevo");
        };
        assert_eq!(r.n_entregado(1), 0, "el feed volvió a nacer con el plan");
    }

    /// AC «ningún control modifica el contenido ya generado»: lo que se reescala
    /// es la copia que sale. Volver al principio a 1× tiene que dar el tick
    /// original, no uno con la velocidad de hace un rato multiplicada.
    #[test]
    fn un_control_no_toca_lo_generado() {
        let originales = tanda(0, 6);
        let mut e = EmisorTicks::nuevo(originales.clone(), 0);
        let mut vistos = Vec::new();
        e.velocidad(200, 0);
        for ahora in [0, 500, 1_000, 1_500, 2_000, 2_500, 3_000] {
            vistos.extend(e.vencer(ahora, ahora));
        }
        assert!(vistos.len() >= 4, "a 2× salen más de cuatro");
        assert!(vistos.iter().all(|t| t.spd_ms == 20.0));
        // Se vuelve al principio a 1× y el tick 0 es el de la traza, bit a bit.
        e.velocidad(100, 3_000);
        e.ir_a_ms(0, 3_000).expect("el principio siempre está dentro");
        let t0 = &e.vencer(3_000, 3_000)[0];
        assert_eq!(t0.spd_ms, originales[0].spd_ms, "la velocidad guardada no se tocó");
        assert_eq!(t0.lat, originales[0].lat);
        assert_eq!(t0.lon, originales[0].lon);
        assert_eq!(t0.t_modelo_ms, originales[0].t_modelo_ms);
        assert_eq!(t0.acc_m, originales[0].acc_m, "la precisión no depende del ritmo");
    }

    /// Filas «seek atrás» y «seek adelante»: se entrega el tick del punto y
    /// fuera de la traza no se mueve nada.
    #[test]
    fn el_seek_va_al_tick_del_punto_y_no_sal_de_la_traza() {
        let mut e = emisor(20);
        assert_eq!(e.duracion_ms(), 19_000, "20 ticks a 1 Hz");
        assert_eq!(e.ir_a_ms(15_000, 1_000), Ok(15), "15 s dentro = el tick 15");
        let salio = e.vencer(1_000, 1_000);
        assert_eq!(salio[0].t_modelo_ms, 15_000, "con el instante del modelo pedido");
        assert_eq!(salio[0].n, 0, "`n` es el de emisión, no el índice de la traza");
        assert_eq!(e.ir_a_ms(3_000, 2_000), Ok(3), "y hacia atrás igual");
        let atras = e.vencer(2_000, 2_000);
        assert_eq!(atras[0].t_modelo_ms, 3_000, "el salto atrás entrega el punto pedido");
        // El contador NO rebobina. Es lo que sostiene el `desde_n`: si el tick del
        // 3 s trajera otra vez el `n` 3, el móvil no podría distinguir lo que aún
        // vuela del ritmo viejo de lo que nace del salto.
        assert_eq!(atras[0].n, 1, "el `n` sigue contando aunque la traza retroceda");
        assert_eq!(e.ir_a_ms(19_000, 2_000), Ok(19), "el último instante es alcanzable");
        for fuera in [-1, 19_001, 9_999_999] {
            let antes = e.desde_n();
            let r = e.ir_a_ms(fuera, 3_000);
            assert_eq!(r.err().map(|e| e.motivo), Some(Reproduccion::M_RANGO), "{fuera} fuera");
            assert_eq!(e.desde_n(), antes, "fuera de rango no mueve el cursor");
        }
        assert!(EmisorTicks::default().ir_a_ms(0, 0).is_err(), "sin tanda no hay a dónde ir");
        // Y el deslizador sabe dónde está: la posición se lee en la MISMA escala a
        // la que se manda (0…duración), no en el reloj absoluto del modelo. Fuera de
        // rango no la mueve, y sin tanda no hay posición.
        assert_eq!(e.t_cursor_ms(), 19_000, "el cursor sigue en el último punto pedido");
        e.ir_a_ms(4_000, 4_000).expect("dentro");
        assert_eq!(e.t_cursor_ms(), 4_000);
        assert_eq!(EmisorTicks::default().t_cursor_ms(), 0, "sin tanda, sin posición");
    }

    /// Fila «el ctl se adelanta a los ticks en vuelo»: con el corte pendiente, lo
    /// que traiga un `n` anterior se tira sin tocar el feed, y el primero del
    /// ritmo nuevo arranca un plan con el colchón de control (D3, D4).
    #[test]
    fn el_control_llega_antes_que_los_ticks_del_ritmo_viejo() {
        let mut r = ReceptorTicks::nuevo();
        let mut ahora = 0i64;
        for i in 0..5u64 {
            let t = Tick::nuevo(i, 1_000 + (i as i64) * 100, 40.0, -3.7, 36.0, 4.0, true);
            r.recibir(&t, ahora).expect("entregable");
            ahora += 100;
        }
        assert_eq!(r.colchon_plan_ms(), PRE_BUFFER_MS, "el plan de «Emitir» usa los 2 s");
        let efecto = r
            .control(&Reproduccion::velocidad(200, 5), ahora)
            .expect("el teléfono acepta el 2×");
        assert_eq!(efecto, EfectoControl::VaciarYEsperar);
        assert_eq!(r.espera_desde_n(), Some(5));
        assert_eq!(r.factor_x100(), 200);
        // El tick 4 ya iba en vuelo: del ritmo viejo, se tira.
        let viejo = Tick::nuevo(4, 1_400, 40.0, -3.7, 36.0, 4.0, true);
        assert_eq!(r.recibir(&viejo, ahora).unwrap(), Entrega::Descartado);
        // El 5 es el primero nuevo: plan nuevo, con colchón de control. Y es
        // `Reanclar`, no `Iniciar`: la emisión es la misma, sólo cambió el ritmo.
        // Con `Iniciar` el teléfono haría `cargar_ticks` + `iniciar`, que pone la
        // cuenta de entregados a cero —y el diseñador vería retroceder lo que está
        // leyendo, con lo que medir el ritmo sobre esa cifra sería mentira.
        let nuevo = Tick::nuevo(5, 1_500, 40.0, -3.7, 72.0, 4.0, true);
        let Entrega::Reanclar(carga) = r.recibir(&nuevo, ahora).unwrap() else {
            panic!("el primer tick del ritmo nuevo tiene que re-anclar");
        };
        assert!(carga.contains("\"t_ms\":400"), "colchón de 400 ms, no 2 s: {carga}");
        assert_eq!(r.colchon_plan_ms(), PRE_BUFFER_CONTROL_MS);
        assert_eq!(r.perdidos_total(), 0, "lo tirado por una orden no es pérdida");
        // El siguiente ya es `Anadir`, y mantiene el colchón del plan: si no, la
        // mitad de la tanda iría a un ritmo y la otra a otro. La traza sigue a 100
        // ms (el payload cuenta la verdad), lo que se divide es la distancia al
        // anclar el plan: 100 de traza a 2× son 50 de espera.
        let t6 = Tick::nuevo(6, 1_600, 40.0, -3.7, 72.0, 4.0, true);
        let Entrega::Anadir(c6) = r.recibir(&t6, ahora).unwrap() else {
            panic!("el 6 continúa el plan");
        };
        assert!(c6.contains("\"t_ms\":450"), "400 de colchón + 50 de traza a 2×: {c6}");
        // Y el próximo plan vuelve a los 2 s del contrato: el colchón corto es de
        // un control, no un ajuste permanente.
        r.parar();
        let Entrega::Iniciar(c0) = r
            .recibir(&Tick::nuevo(0, 0, 40.0, -3.7, 36.0, 4.0, true), 0)
            .unwrap()
        else {
            panic!("sin plan: a empezar uno nuevo");
        };
        assert!(c0.contains("\"t_ms\":2000"), "de vuelta a los 2 s: {c0}");
    }

    /// D8: un corte por control no borra los huecos contados antes. Si los
    /// borrara, el «0 ticks perdidos» de después describiría otra emisión.
    #[test]
    fn un_corte_por_control_conserva_los_huecos_de_antes() {
        let mut r = ReceptorTicks::nuevo();
        r.recibir(&Tick::nuevo(0, 0, 40.0, -3.7, 36.0, 4.0, true), 0).unwrap();
        // Salta del 0 al 5: cuatro ticks que no llegaron.
        r.recibir(&Tick::nuevo(5, 500, 40.0, -3.7, 36.0, 4.0, true), 500).unwrap();
        assert_eq!(r.perdidos_total(), 4);
        assert_eq!(r.perdidos(), &[1, 2, 3, 4]);
        r.control(&Reproduccion::buscar_ms(8_000, 10), 600).expect("seek dentro");
        r.recibir(&Tick::nuevo(10, 8_000, 40.0, -3.7, 36.0, 4.0, true), 700).unwrap();
        assert_eq!(r.perdidos_total(), 4, "el seek no limpia la cuenta");
        assert_eq!(r.perdidos(), &[1, 2, 3, 4]);
        // Un hueco DETRAS del seek sí se sigue contando.
        r.recibir(&Tick::nuevo(13, 8_300, 40.0, -3.7, 36.0, 4.0, true), 800).unwrap();
        assert_eq!(r.perdidos_total(), 6);
    }

    /// Filas «pause sin emisión», «ya en pausa» y «no en pausa»: rechazo
    /// semántico, con motivo legible, y el estado se queda como estaba (D9).
    #[test]
    fn las_ordenes_sin_emision_o_repuestas_se_rechazan_sin_cerrar() {
        let mut r = ReceptorTicks::nuevo();
        let sin = r.control(&Reproduccion::pausar(0), 0).err().unwrap();
        assert_eq!(sin.motivo, Reproduccion::M_SIN_EMISION);
        // Con emisión en curso: pausa y reanudar normales, y sus dos abuso.
        r.recibir(&Tick::nuevo(0, 0, 40.0, -3.7, 36.0, 4.0, true), 0).unwrap();
        assert_eq!(r.control(&Reproduccion::pausar(1), 10).unwrap(), EfectoControl::PausarFeed);
        assert!(r.en_pausa());
        assert_eq!(
            r.control(&Reproduccion::pausar(1), 20).err().unwrap().motivo,
            Reproduccion::M_EN_PAUSA
        );
        assert_eq!(r.control(&Reproduccion::reanudar(1), 30).unwrap(), EfectoControl::ReanudarFeed);
        assert!(!r.en_pausa());
        assert_eq!(
            r.control(&Reproduccion::reanudar(1), 40).err().unwrap().motivo,
            Reproduccion::M_NO_EN_PAUSA
        );
        // `stop` idempotente: un segundo stop no corta dos veces.
        assert_eq!(r.control(&Reproduccion::parar(2), 50).unwrap(), EfectoControl::Parar);
        assert_eq!(r.control(&Reproduccion::parar(2), 60).unwrap(), EfectoControl::Parar);
        // Y la pausa no es el final: hay que seguir informando a 1 Hz.
        let mut s = ReceptorTicks::nuevo();
        s.recibir(&Tick::nuevo(0, 0, 40.0, -3.7, 36.0, 4.0, true), 0).unwrap();
        s.control(&Reproduccion::pausar(1), 10).unwrap();
        assert!(s.informa_aun(), "en pausa se sigue informando");
        assert!(s.siguiente_informe(0), "a 1 Hz, igual que en marcha");
    }

    /// El contrato escribe `{op, v?, s_m?, t_ms?}`. Todo lo que no sea una orden
    /// aplicable tiene su motivo estable, y `stop` no necesita `desde_n`.
    #[test]
    fn la_orden_se_escribe_como_dic_el_contrato() {
        let s = Mensaje::Reproduccion(Reproduccion::velocidad(150, 77)).sobre();
        let carga = String::from_utf8(s.carga.clone()).unwrap();
        let v: serde_json::Value = serde_json::from_str(&carga).unwrap();
        assert_eq!(v["op"], "speed");
        assert_eq!(v["v"], 1.5);
        assert_eq!(v["desde_n"], 77);
        assert_eq!(s.canal, Canal::Ctl);
        assert_eq!(s.tipo, TipoCtl::Reproduccion);
        let ida = Mensaje::analizar(TipoCtl::Reproduccion, &s.carga).unwrap();
        assert_eq!(ida, Mensaje::Reproduccion(Reproduccion::velocidad(150, 77)));
        // Un `seek` normal, y el mismo sin `t_ms` pero con `s_m` (D6).
        let buscar = Reproduccion::buscar_ms(4_500, 9);
        assert_eq!(buscar.validar(), Ok(Orden::Buscar));
        let por_distancia = Reproduccion {
            op: "seek".into(),
            v: None,
            s_m: Some(312.5),
            t_ms: None,
            desde_n: Some(9),
        };
        assert_eq!(
            por_distancia.validar().err().unwrap().motivo,
            Reproduccion::M_SEEK_SIN_TIEMPO
        );
        // Lo que no es aplicable, con su motivo por delante.
        let casos: Vec<(Reproduccion, &'static str)> = vec![
            (Reproduccion { op: "vamos".into(), v: None, s_m: None, t_ms: None, desde_n: None },
             Reproduccion::M_ORDEN),
            (Reproduccion { op: "speed".into(), v: Some(7.0), s_m: None, t_ms: None, desde_n: Some(1) },
             Reproduccion::M_VELOCIDAD),
            (Reproduccion { op: "speed".into(), v: None, s_m: None, t_ms: None, desde_n: Some(1) },
             Reproduccion::M_VELOCIDAD),
            (Reproduccion { op: "speed".into(), v: Some(2.0), s_m: None, t_ms: None, desde_n: None },
             Reproduccion::M_FALTA_DESDE_N),
            (Reproduccion { op: "seek".into(), v: None, s_m: None, t_ms: None, desde_n: Some(1) },
             Reproduccion::M_RANGO),
        ];
        for (r, motivo) in casos {
            let e = r.validar().err().unwrap_or_else(|| panic!("{r:?} tenía que rechazarse"));
            assert_eq!(e.motivo, motivo, "{r:?} se rechazó por «{}»", e.motivo);
        }
        // Un factor escrito como 1,5 o 2 entra; un `pause` no necesita nada.
        assert_eq!(Reproduccion::velocidad(100, 0).validar(), Ok(Orden::Velocidad));
        assert_eq!(Reproduccion::velocidad(200, 0).validar(), Ok(Orden::Velocidad));
        assert_eq!(Reproduccion::pausar(3).validar(), Ok(Orden::Pausar));
        assert_eq!(Reproduccion::parar(0).validar(), Ok(Orden::Parar));
    }

    /// D10: el estado del reproduce viaja en el `session_progress`, para que las
    /// dos pantallas digan lo mismo sin adivinarlo.
    #[test]
    fn el_progreso_cuenta_la_pausa_y_el_factor() {
        let mut r = ReceptorTicks::nuevo();
        let p = r.progreso("s", 0, None);
        assert!(!p.en_pausa);
        assert_eq!(p.factor_x100, 100);
        r.recibir(&Tick::nuevo(0, 0, 40.0, -3.7, 36.0, 4.0, true), 0).unwrap();
        r.control(&Reproduccion::velocidad(150, 1), 0).unwrap();
        let p = r.progreso("s", 0, None);
        assert_eq!(p.factor_x100, 150, "el 1,5× llega al diseñador");
        r.control(&Reproduccion::pausar(1), 10).unwrap();
        assert!(r.progreso("s", 0, None).en_pausa);
        // Y la carga JSON lleva las claves, para que un cliente nuevo las lea.
        let carga = serde_json::to_string(&r.progreso("s", 0, None)).unwrap();
        assert!(carga.contains("\"en_pausa\":true") && carga.contains("\"factor_x100\":150"), "{carga}");
        // Un progreso de un teléfono anterior a 2.6: sin claves, 1× y sin pausa.
        let viejo: ProgresoSesion =
            serde_json::from_str(r#"{"sesion_id":"s","n_entregado":-1,"entregados":0,
                "retardo_emision_ms":-1,"reloj_offset_ms":0}"#).unwrap();
        assert!(!viejo.en_pausa);
        assert_eq!(viejo.factor_x100, 0, "0 es «no lo dijo», no «es 1×»");
        // El estado del ritmo tampoco sobrevive a la emisión.
        let mut n = ReceptorTicks::nuevo();
        n.recibir(&Tick::nuevo(0, 0, 40.0, -3.7, 36.0, 4.0, true), 0).unwrap();
        n.control(&Reproduccion::velocidad(200, 1), 0).unwrap();
        n.control(&Reproduccion::pausar(1), 0).unwrap();
        n.parar();
        assert!(!n.en_pausa());
        assert_eq!(n.factor_x100(), 100, "la siguiente emisión nace a 1×");
        assert_eq!(n.espera_desde_n(), None);
    }

    // ── replanificar (3.4) ─────────────────────────────────────────────
    #[test]
    fn replanificar_duplica_espaciado_y_dobra_la_velocidad() {
        let plan = [Punto { t_ms: 1_000, kmh: 30.0 }, Punto { t_ms: 2_000, kmh: 42.5 }];
        let r = replanificar(&plan, 200, 0).unwrap();
        assert_eq!(r[0].t_ms, 500);
        assert_eq!(r[1].t_ms, 1_000);
        assert!((r[0].kmh - 60.0).abs() < 1e-9);
        assert!((r[1].kmh - 85.0).abs() < 1e-9);
    }

    #[test]
    fn replanificar_un_y_meio_no_acumula_deriva() {
        // Nueve segundos a 1,5× (el plan va de 0 a 9 s): 1000·100/1,5 no es
        // entero; el redondeo a medio ritmo deja cada tick en el entero más
        // cercano (667, 1333, …), no truncado. Truncar 1 ms por tick deja el
        // plan atrás sin techo (la lección del 22/11).
        let plan: Vec<Punto> = (0..10).map(|i| Punto { t_ms: i * 1_000, kmh: 10.0 }).collect();
        let r = replanificar(&plan, 150, 0).unwrap();
        assert_eq!(r[1].t_ms, 667);
        assert_eq!(r[2].t_ms, 1_333);
        assert_eq!(r[9].t_ms, 6_000);
        assert_eq!(r[0].t_ms, 0);
    }

    #[test]
    fn replanificar_respeta_lo_que_hay_delante_de_la_base() {
        // Con base en 5 s, lo de delante se reescala alrededor de ahí; lo de
        // detrás no se toca (el reloj en curso no retrocede).
        let plan = [Punto { t_ms: 3_000, kmh: 10.0 }, Punto { t_ms: 7_000, kmh: 20.0 }];
        let r = replanificar(&plan, 200, 5_000).unwrap();
        assert_eq!(r[0].t_ms, 4_000); // 5000 + (−2000)/2, con suelo en el redondeo
        assert_eq!(r[1].t_ms, 6_000);  // 5000 + (2000)/2, el resto al doble de ritmo
    }

    #[test]
    fn replanificar_rechaza_factores_que_no_existen() {
        let plan = [Punto { t_ms: 1_000, kmh: 30.0 }];
        for f in [0, 99, 101, 250, 300, u32::MAX] {
            assert!(replanificar(&plan, f, 0).is_err(), "factor {} pasó", f);
        }
        for f in [100, 150, 200] {
            assert!(replanificar(&plan, f, 0).is_ok(), "factor {} debió pasar", f);
        }
    }

    #[test]
    fn replanificar_casco_vacio_es_casco_vacio() {
        assert_eq!(replanificar(&[], 200, 0).unwrap(), vec![]);
    }
}
