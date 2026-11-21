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

    /// Instante de entrega en el reloj del feed: `t_modelo - base` más el
    /// pre-buffer. El primer tick de una tanda cae exactamente en
    /// [`PRE_BUFFER_MS`].
    pub fn t_feed_ms(&self, base_modelo_ms: i64) -> i64 {
        self.t_modelo_ms
            .saturating_sub(base_modelo_ms)
            .saturating_add(PRE_BUFFER_MS)
    }

    /// La forma que come `SimGpsFeed` (`{t_ms, lat, lon, kmh, acc, has_fix}`):
    /// el feed es el único que sabe de su formato y aquí no se inventa otro.
    fn a_feed(&self, base_modelo_ms: i64) -> String {
        format!(
            "{{\"t_ms\":{},\"lat\":{},\"lon\":{},\"kmh\":{},\"acc\":{},\"has_fix\":{}}}",
            self.t_feed_ms(base_modelo_ms),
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
    fn tanda_feed(&self, base_modelo_ms: i64) -> String {
        format!("[{}]", self.a_feed(base_modelo_ms))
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
}

// ══════════════════════════════════════════════════════════════════════════
// Emisor (diseñador)
// ══════════════════════════════════════════════════════════════════════════

/// La secuencia compuesta que el diseñador va soltando hacia el móvil.
///
/// El emisor no sabe nada del cable: se le pregunta «¿qué toca ahora?» en cada
/// latido de 10 ms y devuelve los ticks cuyo instante de modelo ya llegó. La
/// cola (`ColaEmision`) y el socket son de quien lo llama.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct EmisorTicks {
    tanda: Vec<Tick>,
    cursor: usize,
    /// `t_modelo_ms` del primer tick: el origen del espaciado (D3).
    t0_modelo_ms: i64,
    /// Reloj de pared del diseñador al pulsar «Emitir».
    inicio_ms: i64,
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
            tanda,
            cursor: 0,
            t0_modelo_ms,
            inicio_ms: reloj_emision_ms,
        }
    }

    pub fn total(&self) -> usize {
        self.tanda.len()
    }

    pub fn emitidos(&self) -> u64 {
        self.cursor as u64
    }

    /// Ya salió todo: la emisión termina (el canal sigue vivo, contrato §5).
    pub fn terminado(&self) -> bool {
        self.cursor >= self.tanda.len()
    }

    /// Instante (en el reloj de emisión) en que se **emite** el tick `i`: el del
    /// modelo, contado desde el ancla. Como el móvil entrega `PRE_BUFFER_MS`
    /// después, cada tick sale con ≥ 2 s de margen.
    pub fn plazo_emision_ms(&self, i: usize) -> Option<i64> {
        self.tanda
            .get(i)
            .map(|t| self.inicio_ms.saturating_add(t.t_modelo_ms.saturating_sub(self.t0_modelo_ms)))
    }

    /// Instante en que el móvil entregará el primer tick, si el enlace va como
    /// va: el ancla más el pre-buffer. Es lo que se le enseña al humano cuando
    /// pregunta «¿cuándo empieza esto?».
    pub fn primera_entrega_ms(&self) -> i64 {
        self.inicio_ms.saturating_add(PRE_BUFFER_MS)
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
    pub fn vencer(&mut self, reloj_emision_ms: i64, sellado_pared_ms: i64) -> Vec<Tick> {
        let mut salida = Vec::new();
        while salida.len() < VENCER_MAX_POR_LATIDO
            && self
                .plazo_emision_ms(self.cursor)
                .map(|p| p <= reloj_emision_ms)
                .unwrap_or(false)
        {
            let mut t = self.tanda[self.cursor].clone();
            t.t_emit_ms = sellado_pared_ms;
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
}

/// El receptor de la tanda: decide la base del anclaje, cuenta los huecos y
/// re-ancla cuando el emisor vuelve a empezar.
///
/// Lo que queda aquí dentro es todo lo que hay que poder probar sin Qt: la
/// base, el plan entregado (para traducir el contador del feed a un `n`), los
/// huecos y el retardo. Nada de sockets ni de señales.
#[derive(Debug, Clone, Default, PartialEq)]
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
}

impl ReceptorTicks {
    pub fn nuevo() -> Self {
        Self::default()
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
            self.base_modelo_ms = Some(t.t_modelo_ms);
            self.plan.clear();
            self.plan_olvidados = 0;
            // Los huecos son de la emisión, no de la sesión: sin limpiarlos, los
            // de la tanda anterior viajarían en el progreso de la nueva y un
            // «0 ticks perdidos» describiría otra emisión.
            self.perdidos.clear();
            self.perdidos_total = 0;
            self.plan.push_back(t.n);
            self.ultimo_n = Some(t.n);
            self.activo = true;
            return Ok(Entrega::Iniciar(t.tanda_feed(t.t_modelo_ms)));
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
            self.base_modelo_ms = Some(t.t_modelo_ms);
            self.plan.clear();
            self.plan_olvidados = 0;
            // También aquí: los huecos son de la emisión (contrato §4bis), y
            // este es el segundo camino de re-ancla.
            self.perdidos.clear();
            self.perdidos_total = 0;
            self.plan.push_back(t.n);
            self.ultimo_n = Some(t.n);
            self.activo = true;
            return Ok(Entrega::Iniciar(t.tanda_feed(t.t_modelo_ms)));
        };
        self.ultimo_n = Some(t.n);
        self.registrar_en_plan(t.n);
        Ok(Entrega::Anadir(t.tanda_feed(base)))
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
        self.base_modelo_ms = None;
        // `ultimo_n` y los huecos se conservan: si el enlace vuelve y el emisor
        // re-emite desde un `n` menor, la re-ancla se reconoce sola.
    }

    /// `n` del último tick entregado, sabiendo los que lleva entregados el feed
    /// (su contador plano de control, D5). `-1` si aún no entregó ninguno.
    pub fn n_entregado(&self, entregados: usize) -> i64 {
        if entregados == 0 {
            return -1;
        }
        let idx = entregados - 1;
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
}
