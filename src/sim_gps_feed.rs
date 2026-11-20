//! Puerto de la fuente GPS planeada dentro de Navius.
//!
//! Expone **exactamente** la superficie del origen hardware
//! (`src/satellite_model.rs:155-160`): `pos_lat`, `pos_lon`, `pos_speed_kmh`,
//! `pos_accuracy`, `pos_has_fix` y la señal `position_changed`. Nada más: ni
//! rumbo, ni satélites, ni altitud, ni banderas de origen. Aguas abajo
//! (`qml/GpsSource.qml`) no hay forma de distinguir un objeto del otro, así que
//! la lógica de navegación no necesita preguntar de dónde viene el fix.
//!
//! Interior: una única cola de ticks planificados (`t_ms` relativo al arranque
//! del feed) y un `QTimer` single-shot que se rearma con el reloj del
//! dispositivo. Al disparar fija las cinco propiedades y emite
//! `position_changed` **una vez por tick**; los ticks vencidos se entregan todos,
//! en fila y en orden (nunca se descartan ni se agrupan). Cola vacía = no hay
//! entrega: el feed no fabrica fixes repitiendo la última posición, sólo lo
//! declara por la propiedad `pausado_por_cola`.
//!
//! Todo vive en el hilo de QML (patrón `cpp!` + FFI de `satellite_model.rs`): no
//! hay hilos, ni tokio, ni sockets, ni ficheros. En reposo (feed sin iniciar) no
//! existe temporizador ni cola: el objeto sólo está instanciado.
//!
//! Formato de las tandas (`cargar_ticks` / `encolar_tanda`): JSON con una lista
//! de ticks, cada uno como array `[t_ms, lat, lon, kmh, acc, fix]` o como objeto
//! `{"t_ms":…, "lat":…, "lon":…, "kmh":…, "acc":…, "has_fix":…}`. Las claves
//! extra se ignoran (campo nuevo en el canal no rompe el feed) y `fix` ausente
//! vale `true`.

use cpp::cpp;
use qmetaobject::*;
use std::ffi::c_void;

// ---------------------------------------------------------------------------
// Bloque C++ global (mismo patrón que satellite_model.rs). Lo único que se le
// pide a Qt es un QTimer single-shot rearmable; el resto es Rust puro.
// ---------------------------------------------------------------------------
cpp! {{
    #include <QtCore/QTimer>
    #include <cstdint>

    // Callback definido en Rust, disparado por el temporizador.
    extern "C" void navius_feed_tick(uintptr_t feed_ptr);

    // Se crea la primera vez que hay algo que entregar y se destruye al
    // detener: con el feed apagado no queda ningún temporizador vivo.
    extern "C" void* navius_feed_timer_new(uintptr_t feed_ptr) {
        auto *timer = new QTimer();
        timer->setSingleShot(true);
        timer->setTimerType(Qt::PreciseTimer);
        QObject::connect(timer, &QTimer::timeout, [feed_ptr]() {
            navius_feed_tick(feed_ptr);
        });
        return timer;
    }

    extern "C" void navius_feed_timer_arm(void *timer_ptr, int ms) {
        auto *timer = (QTimer*)timer_ptr;
        if (!timer) return;
        timer->setInterval(ms < 0 ? 0 : ms);
        timer->start();
    }

    extern "C" void navius_feed_timer_stop(void *timer_ptr) {
        if (timer_ptr) ((QTimer*)timer_ptr)->stop();
    }

    extern "C" void navius_feed_timer_free(void *timer_ptr) {
        if (!timer_ptr) return;
        auto *timer = (QTimer*)timer_ptr;
        timer->stop();
        timer->deleteLater();
    }
}}

extern "C" {
    fn navius_feed_timer_new(feed_ptr: usize) -> *mut c_void;
    fn navius_feed_timer_arm(timer: *mut c_void, ms: i32);
    fn navius_feed_timer_stop(timer: *mut c_void);
    fn navius_feed_timer_free(timer: *mut c_void);
}

// ---------------------------------------------------------------------------
// Reloj del dispositivo: monótono, sin dependencias y sin hilos. Los tests no
// lo usan (pasan el instante explícito), por eso la lógica de la cola recibe
// siempre `ahora` como parámetro.
// ---------------------------------------------------------------------------
fn reloj_ms() -> i64 {
    static BASE: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    BASE.get_or_init(std::time::Instant::now).elapsed().as_millis() as i64
}

// ---------------------------------------------------------------------------
// Un tick planificado: instante relativo al arranque del feed (ms) y las cinco
// magnitudes del puerto.
// ---------------------------------------------------------------------------
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Tick {
    t_ms: i64,
    lat: f64,
    lon: f64,
    kmh: f64,
    acc: f64,
    has_fix: bool,
}

// ---------------------------------------------------------------------------
// Cola única de ticks + planificación. Sin nada de Qt: se puede ejercitar
// entera desde los tests pasando un reloj de mentira.
// ---------------------------------------------------------------------------
#[derive(Default)]
struct ColaTicks {
    ticks: Vec<Tick>,
    cursor: usize,
    activo: bool,
    pausado: bool,
    // Origen del reloj del feed: plazo absoluto del tick i = t_ancla_ms + t_ms.
    t_ancla_ms: i64,
    // Lo que faltaba para el plazo en curso cuando se pausó (puede ser negativo
    // si al pausar el tick ya estaba vencido: entonces sale de inmediato).
    remanente_ms: i64,
}

impl ColaTicks {
    fn pendientes(&self) -> usize {
        self.ticks.len().saturating_sub(self.cursor)
    }

    fn plazo_actual(&self) -> Option<i64> {
        if !self.activo || self.pausado {
            return None;
        }
        self.ticks.get(self.cursor).map(|t| self.t_ancla_ms + t.t_ms)
    }

    /// Cola vacía con el feed en marcha: no hay nada que entregar y se declara.
    fn pausado_por_cola(&self) -> bool {
        self.activo && self.cursor >= self.ticks.len()
    }

    fn cargar(&mut self, mut ticks: Vec<Tick>, ahora: i64) {
        ticks.sort_by_key(|t| t.t_ms);
        self.ticks = ticks;
        self.cursor = 0;
        self.remanente_ms = 0;
        if self.activo {
            // Contenido nuevo: su reloj arranca ahora.
            self.t_ancla_ms = ahora;
        }
    }

    fn encolar(&mut self, mut nuevos: Vec<Tick>) {
        // Sólo se reordena lo que queda por entregar: lo ya entregado no se
        // toca y una tanda con instantes anteriores a los pendientes se coloca
        // donde le toca en vez de salir tarde.
        let desde = self.cursor;
        self.ticks.append(&mut nuevos);
        self.ticks[desde..].sort_by_key(|t| t.t_ms);
    }

    fn iniciar(&mut self, ahora: i64) {
        self.cursor = 0;
        self.activo = true;
        self.pausado = false;
        self.remanente_ms = 0;
        self.t_ancla_ms = ahora;
    }

    fn pausar(&mut self, ahora: i64) {
        if !self.activo || self.pausado {
            return;
        }
        self.remanente_ms = self.plazo_actual().map(|p| p - ahora).unwrap_or(0);
        self.pausado = true;
    }

    fn reanudar(&mut self, ahora: i64) {
        if !self.activo || !self.pausado {
            return;
        }
        self.pausado = false;
        if let Some(t) = self.ticks.get(self.cursor) {
            // El próximo tick vence a `remanente` de ahora, no antes.
            self.t_ancla_ms = ahora + self.remanente_ms - t.t_ms;
        }
        self.remanente_ms = 0;
    }

    fn detener(&mut self) {
        self.activo = false;
        self.pausado = false;
        self.ticks.clear();
        self.cursor = 0;
        self.remanente_ms = 0;
    }

    /// Entrega (devuelve) todos los ticks cuyo plazo ya venció, en orden y de
    /// uno en uno. Ninguno se descarta aunque lleguen varios tarde de golpe.
    fn bombear(&mut self, ahora: i64) -> Vec<Tick> {
        let mut salida = Vec::new();
        if !self.activo || self.pausado {
            return salida;
        }
        while self.cursor < self.ticks.len() {
            let plazo = self.t_ancla_ms + self.ticks[self.cursor].t_ms;
            if plazo > ahora {
                break;
            }
            salida.push(self.ticks[self.cursor]);
            self.cursor += 1;
        }
        salida
    }
}

// ---------------------------------------------------------------------------
// Objeto publicado a QML. Superficie del puerto + estado del propio feed.
// ---------------------------------------------------------------------------
#[derive(QObject, Default)]
pub struct SimGpsFeed {
    base: qt_base_class!(trait QObject),

    // ── Superficie congelada del origen GPS (idéntica a SatelliteModel) ────
    pub pos_lat:       qt_property!(f64;  NOTIFY position_changed),
    pub pos_lon:       qt_property!(f64;  NOTIFY position_changed),
    pub pos_speed_kmh: qt_property!(f64;  NOTIFY position_changed),
    pub pos_accuracy:  qt_property!(f64;  NOTIFY position_changed),
    pub pos_has_fix:   qt_property!(bool; NOTIFY position_changed),
    position_changed:  qt_signal!(),

    // ── Estado del feed (plano de control, nunca de navegación) ────────────
    pub pausado_por_cola: qt_property!(bool; NOTIFY estado_changed),
    estado_changed:       qt_signal!(),

    // ── Métodos (operaciones, no propiedades) ──────────────────────────────
    pub secuencia_estatica: qt_method!(fn secuencia_estatica(&mut self, lat: f64, lon: f64,
                                                             n: i32, cada_ms: i32) {
        let n = n.clamp(0, 100_000);
        let paso = cada_ms.max(0) as i64;
        let mut ticks = Vec::with_capacity(n as usize);
        for i in 0..n as i64 {
            ticks.push(Tick { t_ms: i * paso, lat, lon, kmh: 0.0, acc: 5.0, has_fix: true });
        }
        let ahora = reloj_ms();
        self.cola.cargar(ticks, ahora);
        self.sincronizar_estado();
        self.bombear_con(ahora);
    }),

    pub cargar_ticks: qt_method!(fn cargar_ticks(&mut self, ticks_json: QString) -> QString {
        self.recibir(ticks_json, true)
    }),

    pub encolar_tanda: qt_method!(fn encolar_tanda(&mut self, ticks_json: QString) -> QString {
        self.recibir(ticks_json, false)
    }),

    pub iniciar: qt_method!(fn iniciar(&mut self) {
        let ahora = reloj_ms();
        self.cola.iniciar(ahora);
        self.sincronizar_estado();
        // Un tick con t_ms = 0 sale ya mismo; el resto, a su hora.
        self.bombear_con(ahora);
    }),

    pub pausar: qt_method!(fn pausar(&mut self) {
        let ahora = reloj_ms();
        self.cola.pausar(ahora);
        self.sincronizar_estado();
        self.reprogramar(ahora);
    }),

    pub reanudar: qt_method!(fn reanudar(&mut self) {
        let ahora = reloj_ms();
        self.cola.reanudar(ahora);
        self.sincronizar_estado();
        self.bombear_con(ahora);
    }),

    pub detener: qt_method!(fn detener(&mut self) {
        self.cola.detener();
        self.soltar_timer();
        self.sincronizar_estado();
    }),

    pub estado: qt_method!(fn estado(&self) -> QString {
        let ahora = reloj_ms();
        let siguiente = self.cola.plazo_actual().map(|p| (p - ahora).max(0)).unwrap_or(-1);
        let s = format!(
            "{{\"activo\":{},\"pausado\":{},\"pausado_por_cola\":{},\
             \"ticks\":{},\"pendientes\":{},\"siguiente_en_ms\":{}}}",
            self.cola.activo,
            self.cola.pausado,
            self.cola.pausado_por_cola(),
            self.cola.ticks.len(),
            self.cola.pendientes(),
            siguiente
        );
        QString::from(s)
    }),

    // ── Interior ───────────────────────────────────────────────────────────
    cola:      ColaTicks,
    timer_ptr: usize, // QTimer de C++ (0 = ninguno vivo)
    bombeando: bool,  // guardia anti-reentrancia (ver `bombear_con`)
}

impl SimGpsFeed {
    /// Carga (`reemplazar = true`) o añade (`false`) una tanda de ticks.
    fn recibir(&mut self, ticks_json: QString, reemplazar: bool) -> QString {
        let texto: String = ticks_json.into();
        match parsear_ticks(&texto) {
            Ok(ticks) => {
                let ahora = reloj_ms();
                if reemplazar {
                    self.cola.cargar(ticks, ahora);
                } else {
                    self.cola.encolar(ticks);
                }
                self.sincronizar_estado();
                self.bombear_con(ahora);
                QString::from("")
            }
            Err(e) => QString::from(format!("ticks ilegibles: {e}")),
        }
    }

    /// Fija las cinco propiedades y emite UNA vez, en ese orden: el
    /// `Connections` de GpsSource las lee al disparar.
    fn entregar(&mut self, t: Tick) {
        self.fijar_posiciones(t);
        self.position_changed();
    }

    /// La mitad muda de `entregar`: separada porque sin motor QML la emisión
    /// de señales no es legal (qmetaobject exige el objeto registrado), y así
    /// los tests pueden comprobar el estado que vería un Connection.
    fn fijar_posiciones(&mut self, t: Tick) {
        self.pos_lat       = t.lat;
        self.pos_lon       = t.lon;
        self.pos_speed_kmh = t.kmh;
        self.pos_accuracy  = t.acc;
        self.pos_has_fix   = t.has_fix;
    }

    fn sincronizar_estado(&mut self) {
        let pc = self.cola.pausado_por_cola();
        if pc != self.pausado_por_cola {
            self.pausado_por_cola = pc;
            self.estado_changed();
        }
    }

    /// Entrega los vencidos y rearma el temporizador.
    ///
    /// BLINDAJE DE REENTRANCIA: `entregar` emite `position_changed`, y los
    /// `Connections` de GpsSource/Main pueden devolver llamadas al propio feed
    /// (p. ej. `detener()` al ver un fix nulo). Qt ejecuta esas señales de
    /// forma síncrona, así que sin esta guarda existirían dos `&mut Self`
    /// vivos a la vez —el de este bucle y el de la llamada entrante reborroto
    /// desde el puntero crudo—, que es UB. Con la bandera, la llamada entrante
    /// no toca el objeto y queda a merced del rearme que se hace al salir, que
    /// ve el estado ya modificado. La entrega del lote en curso termina primero.
    fn bombear_con(&mut self, ahora: i64) {
        if self.bombeando {
            return;
        }
        self.bombeando = true;
        for t in self.cola.bombear(ahora) {
            self.entregar(t);
        }
        self.bombeando = false;
        self.sincronizar_estado();
        self.reprogramar(ahora);
    }

    fn asegurar_timer(&mut self) {
        if self.timer_ptr == 0 {
            let self_ptr = self as *mut Self as usize;
            self.timer_ptr = unsafe { navius_feed_timer_new(self_ptr) } as usize;
        }
    }

    fn soltar_timer(&mut self) {
        if self.timer_ptr != 0 {
            unsafe { navius_feed_timer_free(self.timer_ptr as *mut c_void) };
            self.timer_ptr = 0;
        }
    }

    /// Un solo temporizador single-shot: se rearma con el plazo del siguiente
    /// tick sobre el reloj del dispositivo, o se para si no hay nada que dar.
    fn reprogramar(&mut self, ahora: i64) {
        match self.cola.plazo_actual() {
            Some(plazo) => {
                let espera = (plazo - ahora).clamp(0, i32::MAX as i64) as i32;
                self.asegurar_timer();
                unsafe { navius_feed_timer_arm(self.timer_ptr as *mut c_void, espera) };
            }
            None => {
                if self.timer_ptr != 0 {
                    unsafe { navius_feed_timer_stop(self.timer_ptr as *mut c_void) };
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Callback invocado desde el QTimer creado en el bloque C++ de arriba.
// ---------------------------------------------------------------------------
#[no_mangle]
pub unsafe extern "C" fn navius_feed_tick(feed_ptr: usize) {
    if feed_ptr == 0 {
        return;
    }
    let feed = &mut *(feed_ptr as *mut SimGpsFeed);
    let ahora = reloj_ms();
    feed.bombear_con(ahora);
}

// ---------------------------------------------------------------------------
// Lector JSON mínimo (sin dependencias: el crate no lleva serde). Cubre lo que
// el canal y el Reproductor mandan: lista de arrays o de objetos planos, con
// claves extra que se saltan.
// ---------------------------------------------------------------------------
struct Json<'a> {
    s: &'a [u8],
    i: usize,
}

impl<'a> Json<'a> {
    fn nuevo(s: &'a str) -> Self {
        Json { s: s.as_bytes(), i: 0 }
    }

    fn saltar_espacios(&mut self) {
        while self.i < self.s.len() && matches!(self.s[self.i], b' ' | b'\t' | b'\n' | b'\r') {
            self.i += 1;
        }
    }

    fn mirar(&mut self) -> Option<u8> {
        self.saltar_espacios();
        self.s.get(self.i).copied()
    }

    fn comer(&mut self, c: u8) -> bool {
        if self.mirar() == Some(c) {
            self.i += 1;
            true
        } else {
            false
        }
    }

    fn esperar(&mut self, c: u8) -> Result<(), String> {
        if self.comer(c) {
            Ok(())
        } else {
            Err(format!("se esperaba '{}' en la posición {}", c as char, self.i))
        }
    }

    fn numero(&mut self) -> Result<f64, String> {
        self.saltar_espacios();
        let ini = self.i;
        while self.i < self.s.len()
            && (self.s[self.i].is_ascii_digit()
                || matches!(self.s[self.i], b'.' | b'-' | b'+' | b'e' | b'E'))
        {
            self.i += 1;
        }
        let txt = std::str::from_utf8(&self.s[ini..self.i])
            .map_err(|_| "número no utf8".to_string())?;
        txt.parse::<f64>()
            .map_err(|_| format!("número ilegible en la posición {ini}"))
    }

    fn booleano(&mut self) -> Result<bool, String> {
        self.saltar_espacios();
        if self.s[self.i..].starts_with(b"true") {
            self.i += 4;
            return Ok(true);
        }
        if self.s[self.i..].starts_with(b"false") {
            self.i += 5;
            return Ok(false);
        }
        Ok(self.numero()? != 0.0)
    }

    fn clave(&mut self) -> Result<String, String> {
        self.saltar_espacios();
        if self.s.get(self.i) == Some(&b'"') {
            self.i += 1;
            let ini = self.i;
            while self.i < self.s.len() && self.s[self.i] != b'"' {
                self.i += 1;
            }
            let k = String::from_utf8_lossy(&self.s[ini..self.i]).to_string();
            self.esperar(b'"')?;
            Ok(k)
        } else {
            let ini = self.i;
            while self.i < self.s.len()
                && (self.s[self.i].is_ascii_alphanumeric() || self.s[self.i] == b'_')
            {
                self.i += 1;
            }
            if ini == self.i {
                return Err(format!("clave ilegible en la posición {ini}"));
            }
            Ok(String::from_utf8_lossy(&self.s[ini..self.i]).to_string())
        }
    }

    /// Descarta un valor que no nos interesa (clave extra de una versión
    /// posterior del canal).
    fn saltar_valor(&mut self) -> Result<(), String> {
        match self.mirar() {
            Some(b'"') => {
                self.clave()?;
                Ok(())
            }
            Some(b'[') | Some(b'{') => {
                let mut prof = 0i32;
                while self.i < self.s.len() {
                    match self.s[self.i] {
                        b'[' | b'{' => prof += 1,
                        b']' | b'}' => {
                            prof -= 1;
                            if prof == 0 {
                                self.i += 1;
                                return Ok(());
                            }
                        }
                        _ => {}
                    }
                    self.i += 1;
                }
                Err("estructura sin cerrar".to_string())
            }
            Some(b't') | Some(b'f') => self.booleano().map(|_| ()),
            Some(b'n') => {
                if self.s[self.i..].starts_with(b"null") {
                    self.i += 4;
                    Ok(())
                } else {
                    Err(format!("valor ilegible en la posición {}", self.i))
                }
            }
            Some(_) => self.numero().map(|_| ()),
            None => Err("fin de datos inesperado".to_string()),
        }
    }
}

fn parsear_tick(j: &mut Json) -> Result<Tick, String> {
    let mut t = Tick { has_fix: true, ..Default::default() };
    match j.mirar() {
        Some(b'[') => {
            j.comer(b'[');
            t.t_ms = j.numero()? as i64;
            j.esperar(b',')?;
            t.lat = j.numero()?;
            j.esperar(b',')?;
            t.lon = j.numero()?;
            j.esperar(b',')?;
            t.kmh = j.numero()?;
            j.esperar(b',')?;
            t.acc = j.numero()?;
            // `fix` es opcional: un hueco sin ok explícito se da por bueno.
            if j.comer(b',') {
                t.has_fix = j.booleano()?;
            }
            j.esperar(b']')?;
        }
        Some(b'{') => {
            j.comer(b'{');
            if !j.comer(b'}') {
                loop {
                    let clave = j.clave()?;
                    j.esperar(b':')?;
                    match clave.as_str() {
                        "t" | "t_ms" | "tms"                    => t.t_ms = j.numero()? as i64,
                        "lat"                                   => t.lat = j.numero()?,
                        "lon"                                   => t.lon = j.numero()?,
                        "kmh" | "speed_kmh" | "spd"             => t.kmh = j.numero()?,
                        "acc" | "accuracy"                      => t.acc = j.numero()?,
                        "fix" | "has_fix" | "ok"                => t.has_fix = j.booleano()?,
                        _                                       => j.saltar_valor()?,
                    }
                    if j.comer(b',') {
                        continue;
                    }
                    j.esperar(b'}')?;
                    break;
                }
            }
        }
        _ => return Err(format!("tick no reconocido en la posición {}", j.i)),
    }
    Ok(t)
}

fn parsear_ticks(texto: &str) -> Result<Vec<Tick>, String> {
    let mut j = Json::nuevo(texto);
    if j.mirar().is_none() {
        return Ok(Vec::new());
    }
    j.esperar(b'[')?;
    let mut salida = Vec::new();
    if j.comer(b']') {
        return Ok(salida);
    }
    loop {
        salida.push(parsear_tick(&mut j)?);
        if j.comer(b',') {
            continue;
        }
        j.esperar(b']')?;
        break;
    }
    Ok(salida)
}

// ---------------------------------------------------------------------------
// Tests de cola y ritmo (sin Qt: la cola recibe el instante explícito).
// ---------------------------------------------------------------------------
#[cfg(test)]
mod pruebas {
    use super::*;

    fn tick(t_ms: i64, lat: f64) -> Tick {
        Tick { t_ms, lat, lon: 0.0, kmh: 0.0, acc: 5.0, has_fix: true }
    }

    #[test]
    fn secuencia_estatica_en_orden_y_completa() {
        let mut c = ColaTicks::default();
        c.cargar(vec![tick(0, 1.0), tick(1000, 2.0), tick(2000, 3.0)], 0);
        c.iniciar(0);
        assert_eq!(c.bombear(0).len(), 1);
        assert_eq!(c.bombear(999).len(), 0);
        let d = c.bombear(1000);
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].lat, 2.0);
        let d = c.bombear(2000);
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].lat, 3.0);
        assert_eq!(c.pendientes(), 0);
        assert!(c.pausado_por_cola());
    }

    #[test]
    fn atrasados_se_entregan_todos_en_fila_sin_agrupar() {
        let mut c = ColaTicks::default();
        c.cargar((0..5).map(|i| tick(i * 1000, i as f64)).collect(), 0);
        c.iniciar(0);
        // 60 s de retraso: los cinco vencidos, cada uno por separado.
        let d = c.bombear(60_000);
        assert_eq!(d.len(), 5);
        for (i, v) in d.iter().enumerate() {
            assert_eq!(v.lat, i as f64);
            assert_eq!(v.t_ms, i as i64 * 1000);
        }
        assert_eq!(c.pendientes(), 0);
    }

    #[test]
    fn pausa_no_entrega_y_reanudar_respeta_el_remanente() {
        let mut c = ColaTicks::default();
        c.cargar(vec![tick(0, 1.0), tick(1000, 2.0)], 0);
        c.iniciar(0);
        assert_eq!(c.bombear(0).len(), 1);
        c.pausar(100); // faltaban 900 ms para el segundo
        assert_eq!(c.plazo_actual(), None);
        assert_eq!(c.bombear(5000).len(), 0); // en pausa no sale nada
        c.reanudar(5000);
        assert_eq!(c.bombear(5899).len(), 0);
        let d = c.bombear(5900);
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].lat, 2.0);
    }

    #[test]
    fn tick_vencido_tras_pausa_larga_sale_de_inmediato() {
        let mut c = ColaTicks::default();
        c.cargar(vec![tick(0, 1.0), tick(1000, 2.0), tick(2000, 3.0)], 0);
        c.iniciar(0);
        assert_eq!(c.bombear(0).len(), 1);
        c.pausar(30_000); // el plazo del tick 2 venció hace 29 s
        c.reanudar(30_000);
        let d = c.bombear(30_000);
        // Los dos vencidos salen ya, cada uno por su cuenta (sin agrupar).
        assert_eq!(d.len(), 2);
        assert_eq!(d[0].lat, 2.0);
        assert_eq!(d[1].lat, 3.0);
        assert_eq!(c.pendientes(), 0);
    }

    #[test]
    fn detener_limpia_cola_y_no_entrega_mas() {
        let mut c = ColaTicks::default();
        c.cargar(vec![tick(0, 1.0), tick(1000, 2.0)], 0);
        c.iniciar(0);
        assert_eq!(c.bombear(0).len(), 1);
        c.detener();
        assert!(c.ticks.is_empty());
        assert_eq!(c.pendientes(), 0);
        assert_eq!(c.plazo_actual(), None);
        assert!(!c.pausado_por_cola());
        assert_eq!(c.bombear(10_000).len(), 0);
    }

    #[test]
    fn cola_vacia_no_inventa_fixes() {
        let mut c = ColaTicks::default();
        c.iniciar(0);
        assert!(c.pausado_por_cola());
        assert_eq!(c.plazo_actual(), None);
        assert_eq!(c.pendientes(), 0);
        assert_eq!(c.bombear(10_000).len(), 0);
    }

    #[test]
    fn encolar_tanda_reactiva_la_cola_agotada() {
        let mut c = ColaTicks::default();
        c.cargar(vec![tick(0, 1.0), tick(1000, 2.0)], 0);
        c.iniciar(0);
        assert_eq!(c.bombear(10_000).len(), 2);
        assert!(c.pausado_por_cola());
        c.encolar(vec![tick(2000, 3.0)]);
        assert!(!c.pausado_por_cola());
        assert_eq!(c.bombear(1999).len(), 0);
        assert_eq!(c.bombear(2000).len(), 1);
    }

    #[test]
    fn parsea_tanda_en_arrays() {
        let t = parsear_ticks("[[0, 40.5, -3.7, 0, 5, 1], [1000, 40.6, -3.8, 12.5, 8, 0]]")
            .expect("tanda legible");
        assert_eq!(t.len(), 2);
        assert_eq!(t[0].lat, 40.5);
        assert_eq!(t[0].lon, -3.7);
        assert!(t[0].has_fix);
        assert_eq!(t[1].kmh, 12.5);
        assert!(!t[1].has_fix);
    }

    #[test]
    fn parsea_tanda_en_objetos_e_ignora_claves_extra() {
        let texto = r#"[{"t":0,"lat":40.5,"lon":-3.7,"kmh":10,"acc":4,"has_fix":true,"s":123},
                       {"t_ms":1000,"lat":40.6,"lon":-3.8,"extra":{"a":[1,2]}}]"#;
        let t = parsear_ticks(texto).expect("tanda legible");
        assert_eq!(t.len(), 2);
        assert_eq!(t[0].kmh, 10.0);
        assert_eq!(t[0].acc, 4.0);
        assert!(t[0].has_fix);
        assert_eq!(t[1].t_ms, 1000);
        assert_eq!(t[1].lat, 40.6);
        assert!(t[1].has_fix); // ausente = hay fix
    }

    #[test]
    fn json_roto_devuelve_error_y_vacio_es_lista_vacia() {
        assert!(parsear_ticks("[[0,1]").is_err());
        assert!(parsear_ticks("no es json").is_err());
        assert!(parsear_ticks("").expect("vacío").is_empty());
        assert!(parsear_ticks("[]").expect("lista vacía").is_empty());
    }
}
