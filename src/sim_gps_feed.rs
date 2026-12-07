//! Puerto de la fuente GPS planeada dentro de Navius.
//!
//! Expone **exactamente** la superficie del origen hardware
//! (`src/satellite_model.rs:155-160`): `pos_lat`, `pos_lon`, `pos_speed_kmh`,
//! `pos_accuracy`, `pos_has_fix` y la señal `position_changed`. Nada más: ni
//! rumbo, ni satélites, ni altitud, ni banderas de origen. Aguas abajo
//! (`qml/GpsSource.qml`) no hay forma de distinguir un objeto del otro, así que
//! la lógica de navegación no necesita preguntar de dónde viene el fix.
//!
//! Interior: una única cola de ticks planificados y un `QTimer` single-shot que
//! se rearma con el reloj monótono del dispositivo. Al disparar fija las cinco
//! propiedades y emite `position_changed` **una vez por tick**; los vencidos se
//! entregan en fila y en orden, **nunca se descartan ni se agrupan**, aunque a
//! lo sumo `MAX_POR_BOMBEO` por turno del bucle de eventos (un corte de la UT
//! congela el temporizador pero no el reloj: al reanudar, la descarga se hace
//! por bloques sin atragantar la interfaz). Cola vacía = no hay entrega: el
//! feed no fabrica fixes repitiendo la última posición, sólo lo declara por la
//! propiedad `pausado_por_cola`. `detener()` además **invalida el puerto**
//! (`pos_has_fix = false` + señal), como hace el hardware al soltar geoclue.
//!
//! Reloj de la cola: `t_ms` es relativo al ancla del feed, que se pone a `ahora`
//! en `iniciar()` y en cada `cargar_ticks`. `encolar_tanda` NO reancla: un
//! productor continuo (2.5) debe mandar `t_ms` absolutos a ese reloj; un trozo
//! que empiece en 0 con la reproducción avanzada está vencido y sale de golpe
//! (se entrega, no se pierde). Cargar-then-iniciar: `cargar_ticks` con el feed
//! parado deja plan definido pero inerte hasta `iniciar()`.
//!
//! Todo vive en el hilo de QML (patrón `cpp!` + FFI de `satellite_model.rs`): no
//! hay hilos, ni tokio, ni sockets, ni ficheros. En reposo (feed sin iniciar) no
//! existe temporizador ni cola: el objeto sólo está instanciado.
//!
//! Formato de las tandas (`cargar_ticks` / `encolar_tanda`): JSON con una lista
//! de ticks, cada uno como array `[t_ms, lat, lon, kmh, acc, fix]` o como objeto
//! con `t_ms` **obligatorio** y `lat`, `lon`, `kmh`, `acc`, `has_fix` opcionales.
//! Las claves extra se ignoran (campo nuevo en el canal no rompe el feed), `fix`
//! ausente vale `true` y `acc` ausente vale -1 (el centinela de «desconocida»
//! del hardware; 0 sería precisión perfecta). Se rechaza la tanda entera con
//! error legible si algo falla: coordenadas fuera de ±90/±180, no finitos,
//! `t_ms` fuera de rango, cadena vacía (vaciar es `[]`) o datos tras el cierre.
//! Techo: `MAX_TICKS` en cola.

use cpp::cpp;
use qmetaobject::*;
use rd_core::enlace::canal::streaming::{replanificar, Punto};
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

    // Solo desde el hilo de QML y NUNCA desde el callback del propio timer
    // (ver `navius_feed_timer_postergar_free`): borrar un QTimer mientras su
    // slot `timeout` está en la pila es un use-after-free.
    extern "C" void navius_feed_timer_free(void *timer_ptr) {
        if (!timer_ptr) return;
        auto *timer = (QTimer*)timer_ptr;
        timer->stop();
        // `delete` directo, no `deleteLater`: al cerrar la app el bucle de
        // eventos puede dejar de girar antes de procesar el diferido, y el
        // temporizador quedaría vivo con el puntero al feed ya destruido.
        delete timer;
    }

    // Liberación segura cuando se pide desde DENTRO del callback del timer
    // (cierre diferido de la puerta, 2.2): `stop()` + `deleteLater`, para que
    // la destrucción ocurra en un turno del bucle de eventos, ya fuera del
    // slot. Si el bucle dejara de girar antes, el timer vive un turno más con
    // el feed todavía válido: no hay lectura colgada (está parada).
    extern "C" void navius_feed_timer_postergar_free(void *timer_ptr) {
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
    fn navius_feed_timer_postergar_free(timer: *mut c_void);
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

/// Tope de entrega por turno del bombeo (ver `SimGpsFeed::bombear_con`).
const MAX_POR_BOMBEO: usize = 64;
/// Techo de ticks en cola: una tanda del tamaño de una emisión entera cabe de
/// sobra (1 h a 1 Hz = 3600); un productor desbocado no puede tumbar la app.
///
/// `pub(crate)` desde la 3.1: el lector del Fichero (`gps_reproductor`)
/// rechaza por el mismo techo y no puede tener su propio literal (dos fuentes
/// del mismo límite derivan el día que alguien toque una). La superficie del
/// puerto (propiedades y métodos) no cambia: ésta es una constante interna.
pub(crate) const MAX_TICKS: usize = 20_000;

/// `f64 -> i64` sin la saturación silenciosa del cast (`1e19 as i64` se queda
/// en i64::MAX y el plazo desborda al sumar): fuera de rango, se rechaza.
fn ms_entero(v: f64) -> Result<i64, String> {
    if v.is_finite() && v.abs() <= 4.0e14 { Ok(v as i64) } // ±4148 años: de sobra
    else { Err(format!("t_ms fuera de rango: {v}")) }
}

// ---------------------------------------------------------------------------
// Orden `source_set` (historia 2.2, AC): el valor del mensaje de control → la
// nueva fuente (true = la del diseñador, false = hardware). Función PURA: no
// toca el puerto ni el estado — quien cambia la fuente es la puerta de
// `Main.qml` al escribir el ajuste. Todo lo que no sea exactamente `sim` o
// `hardware` (ignorando mayúsculas y espacios) se rechaza con `None`.
// ---------------------------------------------------------------------------
fn fuente_desde_orden(valor: Option<&str>) -> Option<bool> {
    match valor.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
        Some("sim") => Some(true),
        Some("hardware") => Some(false),
        _ => None,
    }
}

/// La generación de `secuencia_estatica`, pura y sin Qt para poder testearla
/// (es el método de prueba del AC: n ticks equidistantes, en parado, con fix).
fn generar_secuencia(lat: f64, lon: f64, n: i32, cada_ms: i32) -> Vec<Tick> {
    let n = n.clamp(0, 3600) as i64; // una hora a 1 Hz de sobra para el humo
    let paso = cada_ms.clamp(0, 3_600_000) as i64;
    (0..n)
        .map(|i| Tick { t_ms: i.saturating_mul(paso), lat, lon, kmh: 0.0, acc: 5.0, has_fix: true })
        .collect()
}

// ---------------------------------------------------------------------------
// Un tick planificado: instante relativo al arranque del feed (ms) y las cinco
// magnitudes del puerto.
// ---------------------------------------------------------------------------
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Tick {
    pub(crate) t_ms: i64,
    pub(crate) lat: f64,
    pub(crate) lon: f64,
    pub(crate) kmh: f64,
    pub(crate) acc: f64,
    pub(crate) has_fix: bool,
}

// ---------------------------------------------------------------------------
// Cola única de ticks + planificación. Sin nada de Qt: se puede ejercitar
// entera desde los tests pasando un reloj de mentira.
// ---------------------------------------------------------------------------
/// Cómo entra una tanda por el cable del canal. Las tres formas que hay, y lo que
/// cada una hace con la cuenta de entregados:
///
/// | modo | plan | ancla | `entregados` |
/// |---|---|---|---|
/// | `Nueva` | reemplaza | ahora | a cero |
/// | `Sigue` | añade | no se toca | sigue |
/// | `Reanclar` | reemplaza | ahora | **sigue** |
///
/// La tercera es de 2.6: `speed` y `seek` mandan un plan nuevo dentro de la misma
/// emisión, y poner la cuenta a cero haría retroceder en pantalla lo que el
/// diseñador está leyendo.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Carga {
    Nueva,
    Sigue,
    Reanclar,
}

impl Default for ColaTicks {
    fn default() -> Self {
        Self {
            ticks: Vec::new(),
            cursor: 0,
            activo: false,
            pausado: false,
            t_ancla_ms: 0,
            remanente_ms: 0,
            entregados: 0,
            factor_x100: 100,
        }
    }
}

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
    // Ticks entregados desde que el plan actual arrancó. Es el contador plano
    // de control que 2.5 devuelve al canal (`session_progress.entregados`): el
    // feed es el único que sabe qué salió de verdad por el puerto. Se pone a
    // cero al cargar un plan y al iniciarlo, que es cuando el receptor re-ancla.
    entregados: usize,
    /// 3.4: ritmo con el que se está entregando el plan actual (centécimas).
    /// El plan nace a 1× y `velocidad` lo cambia; `estado` lo enseña.
    factor_x100: u32,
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
        self.factor_x100 = 100;
        self.ticks = ticks;
        self.cursor = 0;
        self.remanente_ms = 0;
        // Plan nuevo = cuenta nueva (el receptor cuenta desde cero también).
        self.entregados = 0;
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
        self.factor_x100 = 100;
        self.cursor = 0;
        self.activo = true;
        self.pausado = false;
        self.remanente_ms = 0;
        self.t_ancla_ms = ahora;
        // El ancla cambia: lo entregado antes de este instante no cuenta en el
        // plan nuevo (y el receptor re-ancla su propio contador a la vez).
        self.entregados = 0;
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

    /// 2.6 (`speed`, `seek`): se tira lo que no se ha entregado y el plan queda
    /// vivo. Lo ya entregado no se toca, y su cuenta tampoco: `entregados` es lo
    /// que el diseñador está leyendo ahora mismo.
    ///
    /// No es `detener()`: cambiar de ritmo o saltar de punto no desconecta el GPS,
    /// y el último fix tiene que seguir en pie. Con la cola vacía el feed se
    /// declara `pausado_por_cola`, que es exactamente lo que diría un receptor real
    /// mientras no le llega nada nuevo.
    fn vaciar_pendientes(&mut self) {
        self.ticks.truncate(self.cursor);
        self.remanente_ms = 0;
    }

    /// 2.6 (`speed`, `seek`): entra el plan nuevo del ritmo nuevo y se ancla AHORA,
    /// tirando lo pendiente, pero **conservando** `entregados`. Es lo que distingue
    /// un cambio de ritmo de una emisión nueva: aquí el coche no volvió a nacer,
    /// sólo cambió de paso, y el contador que lee el diseñador tiene que seguir
    /// sumando (si no, el `2×` se mediría sobre un número que acaba de reiniciarse).
    fn recargar(&mut self, mut ticks: Vec<Tick>, ahora: i64) {
        ticks.sort_by_key(|t| t.t_ms);
        self.ticks = ticks;
        self.cursor = 0;
        self.remanente_ms = 0;
        // Un plan que llega es un plan que tiene que sonar: si el feed estaba
        // congelado por una pausa, el emisor ya reanudó — no emitiría — y el ritmo
        // nuevo arranca con la ancla de este instante.
        self.activo = true;
        self.pausado = false;
        self.t_ancla_ms = ahora;
    }

    /// 3.4 (`velocidad`): reescala los pendientes alrededor del tick en curso
    /// (el que sale a continuación) y la velocidad declarada, con el mecanismo
    /// puro de `rd-core` —el mismo que usa el emisor para el `speed` remoto—
    /// para que no haya dos interpretaciones del ritmo (FR-21). Lo ya
    /// entregado no se toca. Devuelve el factor aplicado o el motivo.
    fn velocidad(&mut self, factor_x100: u32) -> Result<(), String> {
        let base = match self.ticks.get(self.cursor) {
            Some(t) => t.t_ms,
            // Sin pendientes no hay nada que reescalar; el factor queda
            // registrado para el próximo plan (el desplegable lo enseña).
            None => return Ok(()),
        };
        let pendientes: Vec<Punto> = self.ticks[self.cursor..]
            .iter()
            .map(|t| Punto { t_ms: t.t_ms, kmh: t.kmh })
            .collect();
        let nuevos = replanificar(&pendientes, factor_x100, base)?;
        for (t, p) in self.ticks[self.cursor..].iter_mut().zip(nuevos) {
            t.t_ms = p.t_ms;
            t.kmh = p.kmh;
        }
        self.factor_x100 = factor_x100;
        Ok(())
    }

    /// 3.4 (`saltar_a`): lleva el cursor al primer tick con `t_ms >= objetivo`
    /// y re-ancla para que salga ya. Sin rollback de estado (FR-21): lo
    /// entregado sigue entregado y el último fix se queda en pie. Si el
    /// objetivo pasa del final, no se toca nada y se dice.
    fn saltar_a(&mut self, objetivo_ms: i64, ahora: i64) -> Result<(), String> {
        if !self.activo {
            return Err("sin emisión en curso".into());
        }
        let idx = self.ticks[self.cursor..]
            .iter()
            .position(|t| t.t_ms >= objetivo_ms)
            .map(|i| self.cursor + i);
        match idx {
            Some(i) => {
                self.cursor = i;
                self.t_ancla_ms = ahora - self.ticks[i].t_ms;
                self.remanente_ms = 0;
                self.pausado = false;
                Ok(())
            }
            None => Err("el objetivo pasa del final del plan".into()),
        }
    }

    /// Re-ancla para que el tick en curso (el que va a salir) se entregue ya.
    fn t_ancla_para_cursor(&mut self, ahora: i64) {
        if let Some(t) = self.ticks.get(self.cursor) {
            self.t_ancla_ms = ahora - t.t_ms;
            self.remanente_ms = 0;
            self.pausado = false;
        }
    }

    /// 3.4: salta al tick siguiente (el que se salta NO se entrega) y lo
    /// re-ancla. Error si ya no hay nada delante.
    fn avanzar(&mut self, ahora: i64) -> Result<(), String> {
        if self.cursor + 1 >= self.ticks.len() {
            return Err("ya está en el final del plan".into());
        }
        self.cursor += 1;
        self.t_ancla_para_cursor(ahora);
        Ok(())
    }

    /// 3.4: vuelve al tick anterior y lo re-ancla. Sin rollback de estado
    /// (FR-21): la cuenta y el último fix se quedan; sólo se re-entrega el
    /// punto anterior. Error si ya estamos en el principio.
    fn retroceder(&mut self, ahora: i64) -> Result<(), String> {
        if self.cursor == 0 {
            return Err("ya está en el principio del plan".into());
        }
        self.cursor -= 1;
        self.t_ancla_para_cursor(ahora);
        Ok(())
    }

    fn detener(&mut self) {
        self.factor_x100 = 100;
        self.activo = false;
        self.pausado = false;
        self.ticks.clear();
        self.cursor = 0;
        self.remanente_ms = 0;
        self.entregados = 0;
    }

    /// Entrega (devuelve) los ticks cuyo plazo ya venció, en orden y de uno en
    /// uno, como mucho `tope`. Ninguno se descarta: lo que no cabe sale en el
    /// siguiente bombeo (ver `SimGpsFeed::bombear_con`).
    fn bombear_limited(&mut self, ahora: i64, tope: usize) -> Vec<Tick> {
        let mut salida = Vec::new();
        if !self.activo || self.pausado {
            return salida;
        }
        while salida.len() < tope && self.cursor < self.ticks.len() {
            let plazo = self.t_ancla_ms.checked_add(self.ticks[self.cursor].t_ms)
                .unwrap_or(i64::MIN); // un plazo desbordado se entrega: nunca se pierde
            if plazo > ahora {
                break;
            }
            salida.push(self.ticks[self.cursor]);
            self.cursor += 1;
            self.entregados += 1;
        }
        salida
    }

    /// Versión sin tope de `bombear_limited`, usada por los tests.
    #[cfg(test)]
    fn bombear(&mut self, ahora: i64) -> Vec<Tick> {
        self.bombear_limited(ahora, usize::MAX)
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
    /// Ticks entregados por el puerto desde que arrancó el plan actual. Es un
    /// contador de control, no una magnitud de navegación: 2.5 lo devuelve al
    /// canal (`Main.qml` lo sondea una vez por segundo y lo escribe en
    /// `SimCanal.entregados_feed`; no se enlaza con `Binding` porque la escritura
    /// caería dentro de `Canal::drenar`) para que el diseñador sepa lo entregado
    /// sin adivinar.
    pub entregados: qt_property!(i32; NOTIFY estado_changed),
    // Cierre de la puerta pedido durante una entrega (ver `detener`/`bombear_con`).
    parar_pendiente: bool,
    /// Vaciado pendiente por el mismo motivo (2.6): la orden llega desde el canal y
    /// una señal del propio feed puede devolver la llamada al mismo método.
    vaciar_pendiente: bool,
    estado_changed:       qt_signal!(),

    // ── Métodos (operaciones, no propiedades) ──────────────────────────────
    pub secuencia_estatica: qt_method!(fn secuencia_estatica(&mut self, lat: f64, lon: f64,
                                                             n: i32, cada_ms: i32) {
        if self.bombeando { return; }
        if !(-90.0..=90.0).contains(&lat) || !(-180.0..=180.0).contains(&lon) { return; }
        let ahora = reloj_ms();
        self.cola.cargar(generar_secuencia(lat, lon, n, cada_ms), ahora);
        // `cargar` no reanima un feed parado (cargar-then-iniciar, ver doc del
        // módulo): sin `iniciar` la cola queda plan definido pero inerte y
        // `bombear_con` no entrega nada. El humo del dispositivo lo detectó:
        // estado() decía activo:false, pendientes:600 con 16 s transcurridos.
        self.cola.iniciar(ahora);
        self.sincronizar_estado();
        self.bombear_con(ahora);
    }),

    pub cargar_ticks: qt_method!(fn cargar_ticks(&mut self, ticks_json: QString) -> QString {
        if self.bombeando { return QString::from("ocupado: dentro de una entrega"); }
        self.recibir(ticks_json, Carga::Nueva)
    }),

    pub encolar_tanda: qt_method!(fn encolar_tanda(&mut self, ticks_json: QString) -> QString {
        if self.bombeando { return QString::from("ocupado: dentro de una entrega"); }
        self.recibir(ticks_json, Carga::Sigue)
    }),

    /// 2.6: plan nuevo por orden de reproduce (`speed`, `seek`). Es `cargar_ticks`
    /// + `iniciar` **sin** poner a cero la cuenta de entregados: el coche simulado
    /// no dejó de estar en marcha porque Edu mueva el deslizador, y esa cuenta es
    /// lo que el diseñador lee como progreso y como ritmo. Empezar de cero haría que
    /// el número fuera hacia atrás a mitad de emisión.
    pub recargar: qt_method!(fn recargar(&mut self, ticks_json: QString) -> QString {
        if self.bombeando { return QString::from("ocupado: dentro de una entrega"); }
        self.recibir(ticks_json, Carga::Reanclar)
    }),

    pub iniciar: qt_method!(fn iniciar(&mut self) {
        if self.bombeando { return; }
        let ahora = reloj_ms();
        self.cola.iniciar(ahora);
        self.sincronizar_estado();
        // Un tick con t_ms = 0 sale ya mismo; el resto, a su hora.
        self.bombear_con(ahora);
    }),

    pub pausar: qt_method!(fn pausar(&mut self) {
        if self.bombeando { return; }
        let ahora = reloj_ms();
        self.cola.pausar(ahora);
        self.sincronizar_estado();
        self.reprogramar(ahora);
    }),

    pub reanudar: qt_method!(fn reanudar(&mut self) {
        if self.bombeando { return; }
        let ahora = reloj_ms();
        self.cola.reanudar(ahora);
        self.sincronizar_estado();
        self.bombear_con(ahora);
    }),

    /// Parar e **invalidar el puerto**, como `SatelliteModel::clear_data` al
    /// soltar el hardware: sin esto quedaría un fix rancio (`pos_has_fix =
    /// true` con la última lat/lon) que el mapa pintaría como válido.
    pub detener: qt_method!(fn detener(&mut self) {
        // Durante una entrega no se puede tocar el objeto (ver `bombear_con`):
        // se marca y se detiene al terminar el lote. Quitar esto era la trampa
        // E13 de la revisión: un `return` a secas perdía el cierre de la puerta.
        if self.bombeando {
            self.parar_pendiente = true;
            return;
        }
        self.detener_con_invalidacion();
    }),

    /// Tira lo pendiente **sin** invalidar el fix (2.6: una orden `speed` o `seek`
    /// del diseñador). Se encola si cae dentro de una entrega, igual que `detener`.
    pub vaciar_pendientes: qt_method!(fn vaciar_pendientes(&mut self) {
        if self.bombeando {
            self.vaciar_pendiente = true;
            return;
        }
        let ahora = reloj_ms();
        self.vaciar_con(ahora);
    }),

    /// 3.4: velocidad de reproducción local ({1, 1,5, 2} en centécimas).
    /// Vacío = aplicada; con texto, el motivo. Misma puerta que `vaciar_pendientes`:
    /// si cae dentro de una entrega, se dice «ocupado» y no se toca nada.
    pub velocidad: qt_method!(fn velocidad(&mut self, factor_x100: i32) -> QString {
        if self.bombeando { return QString::from("ocupado: dentro de una entrega"); }
        let factor = factor_x100 as u32;
        if !matches!(factor, 100 | 150 | 200) {
            return QString::from("factor fuera de {1, 1,5, 2}");
        }
        let mut error = None;
        if self.cola.velocidad(factor).is_err() {
            error = Some("el plan no se pudo reescalar");
        }
        let ahora = reloj_ms();
        self.sincronizar_estado();
        self.reprogramar(ahora);
        match error {
            Some(e) => QString::from(e),
            None => QString::from(""),
        }
    }),

    /// 3.4: saltar a un instante del plan (el desplegable de «ir a un punto»).
    /// Vacío = aplicado. Sin rollback: lo entregado no vuelve atrás.
    pub saltar_a: qt_method!(fn saltar_a(&mut self, t_ms: i64) -> QString {
        if self.bombeando { return QString::from("ocupado: dentro de una entrega"); }
        let ahora = reloj_ms();
        let r = self.cola.saltar_a(t_ms, ahora);
        self.sincronizar_estado();
        match r {
            Ok(()) => { self.bombear_con(ahora); QString::from("") }
            Err(e) => QString::from(e.as_str()),
        }
    }),

    /// 3.4: «avanzar» — salta al tick siguiente del plan y lo re-ancla para
    /// que salga ya. El tick que se salta NO se entrega (ese es el gesto).
    /// Vacío = aplicado.
    pub avanzar: qt_method!(fn avanzar(&mut self) -> QString {
        if self.bombeando { return QString::from("ocupado: dentro de una entrega"); }
        let ahora = reloj_ms();
        let r = self.cola.avanzar(ahora);
        if r.is_ok() {
            self.sincronizar_estado();
            self.bombear_con(ahora);
        }
        match r {
            Ok(()) => QString::from(""),
            Err(e) => QString::from(e.as_str()),
        }
    }),

    /// 3.4: «retroceder» — vuelve al tick anterior al del reloj en curso y lo
    /// re-ancla. Sin rollback de estado (FR-21): la cuenta de entregados y el
    /// último fix se quedan como están; sólo se re-entrega el punto anterior.
    pub retroceder: qt_method!(fn retroceder(&mut self) -> QString {
        if self.bombeando { return QString::from("ocupado: dentro de una entrega"); }
        let ahora = reloj_ms();
        let r = self.cola.retroceder(ahora);
        if r.is_ok() {
            self.sincronizar_estado();
            self.bombear_con(ahora);
        }
        match r {
            Ok(()) => QString::from(""),
            Err(e) => QString::from(e.as_str()),
        }
    }),

    /// Envoltorio para QML de la parsera pura de `source_set` (historia 2.2):
    /// devuelve "sim"/"hardware" si el valor es válido y cadena vacía si no. Es
    /// una función sin estado: ni toca la cola ni marca ni desmarca nada — la
    /// puerta real la mueve `Main.qml` al escribir el ajuste persistente.
    pub fuente_desde_orden_texto: qt_method!(fn fuente_desde_orden_texto(&self, valor: QString) -> QString {
        let texto: String = valor.into();
        match fuente_desde_orden(Some(texto.as_str())) {
            Some(true)  => QString::from("sim"),
            Some(false) => QString::from("hardware"),
            None        => QString::from(""),
        }
    }),

    pub estado: qt_method!(fn estado(&self) -> QString {
        // Revisión ciega 2.2: `estado` lee la cola; si algún día se llamara
        // desde un handler de `position_changed` (dentro de una entrega), un
        // segundo préstamo reborrotado sobre el puntero crudo sería UB. El ack
        // (único consumidor hoy) nunca corre dentro de una entrega, pero la
        // guardia deja el método a salvo de futuros usos.
        if self.bombeando {
            return QString::from("{\"bombeando\":true}");
        }
        let ahora = reloj_ms();
        let siguiente = self.cola.plazo_actual().map(|p| (p - ahora).max(0)).unwrap_or(-1);
        // 3.4: `factor_x100` y `n` (el tick en curso) los necesitan los
        // controles locales para pintar el estado de una línea. Se añaden al
        // final: quien ya leía este JSON (ack del humo, `sim_canal`) no lo
        // rompe —es un objeto, no una posición—, y el formato sigue siendo el
        // mismo contrato: un objeto con las mismas claves de siempre.
        let s = format!(
            "{{\"activo\":{},\"pausado\":{},\"pausado_por_cola\":{},\
             \"ticks\":{},\"pendientes\":{},\"siguiente_en_ms\":{},\"entregados\":{},\
             \"factor_x100\":{},\"n\":{}}}",
            self.cola.activo,
            self.cola.pausado,
            self.cola.pausado_por_cola(),
            self.cola.ticks.len(),
            self.cola.pendientes(),
            siguiente,
            self.cola.entregados,
            self.cola.factor_x100,
            (self.cola.cursor + 1).min(self.cola.ticks.len())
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
    fn recibir(&mut self, ticks_json: QString, modo: Carga) -> QString {
        let texto: String = ticks_json.into();
        match parsear_ticks(&texto) {
            Ok(ticks) => {
                if ticks.len() > MAX_TICKS {
                    return QString::from(format!("tanda demasiado grande (max {MAX_TICKS})"));
                }
                let ahora = reloj_ms();
                match modo {
                    Carga::Nueva => self.cola.cargar(ticks, ahora),
                    Carga::Sigue => self.cola.encolar(ticks),
                    Carga::Reanclar => self.cola.recargar(ticks, ahora),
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
    /// de señales no es legal (qmetaobject exige el objeto registrado). Ojo:
    /// en el arnés de `cargo test` no se instancia este QObject (revienta por
    /// dentro de qmetaobject), así que la escritura de las cinco propiedades y
    /// la señal se verifican en el humo del dispositivo, no aquí.
    fn fijar_posiciones(&mut self, t: Tick) {
        self.pos_lat       = t.lat;
        self.pos_lon       = t.lon;
        self.pos_speed_kmh = t.kmh;
        self.pos_accuracy  = t.acc;
        self.pos_has_fix   = t.has_fix;
    }

    /// Cuerpo de `vaciar_pendientes()`, invocable con `&mut` libre. Autocurativo
    /// con la bandera, igual que `detener_con_invalidacion`: si se re-entra desde
    /// las señales que emite, no puede quedar clavada y vaciar el feed para siempre.
    fn vaciar_con(&mut self, ahora: i64) {
        self.vaciar_pendiente = false;
        self.cola.vaciar_pendientes();
        self.sincronizar_estado();
        // Sin pendientes no hay plazo: `reprogramar` para el temporizador, que es
        // lo que deja el teléfono en reposo hasta que llegue el plan nuevo.
        self.reprogramar(ahora);
    }

    /// Cuerpo de `detener()`, invocable con `&mut` libre (fuera de una entrega
    /// o al fin del lote, ver `bombear_con`). Autocurativo: limpia
    /// `parar_pendiente` aunque se re-entre desde las señales que emite, para
    /// que la bandera no pueda quedar clavada y matar el feed de por vida
    /// (revisión ciega 2.2).
    fn detener_con_invalidacion(&mut self) {
        self.parar_pendiente = false;
        self.cola.detener();
        self.soltar_timer();
        self.sincronizar_estado();
        if self.pos_has_fix {
            self.pos_has_fix = false;
            self.position_changed();
        }
    }

    fn sincronizar_estado(&mut self) {
        let pc = self.cola.pausado_por_cola();
        let entregados = self.cola.entregados as i32;
        let mut cambio = false;
        if pc != self.pausado_por_cola {
            self.pausado_por_cola = pc;
            cambio = true;
        }
        // El contador viaja por `estado_changed` (una señal por tick entregado
        // como mucho): es lo que despierta el enlace de `Main.qml` hacia el
        // canal, sin el cual el diseñador no sabría qué se entregó.
        if entregados != self.entregados {
            self.entregados = entregados;
            cambio = true;
        }
        if cambio {
            self.estado_changed();
        }
    }

    /// Entrega los vencidos (a lo sumo `MAX_POR_BOMBEO`) y rearma.
    ///
    /// BLINDAJE DE REENTRANCIA: `entregar` emite `position_changed`, y los
    /// `Connections` de GpsSource/Main pueden devolver llamadas al propio feed
    /// (p. ej. `detener()` al ver un fix nulo). Qt ejecuta esas señales de
    /// forma síncrona, así que sin esta guarda existirían dos `&mut Self`
    /// vivos a la vez —el de este bucle y el de la llamada entrante reborrota
    /// desde el puntero crudo—, que es UB. Con la bandera, la llamada entrante
    /// sale sin tocar el objeto: las órdenes de control dadas durante una
    /// entrega se DESCARTAN — salvo `detener()`, que desde 2.2 sí puede llegar
    /// así (la puerta cierra desde un `Connections`): se difiere ver
    /// `parar_pendiente`, porque perder un cierre dejaría dos fuentes vivas.
    /// `iniciar`/`pausar`/`reanudar` siguen descartándose (llegarían del canal
    /// en 2.5-2.6, donde se encolarán fuera de la entrega).
    ///
    /// TOPE POR TURNO: en un teléfono la congelación de la app (corte de la
    /// UT al pasar a segundo plano) congela el temporizador pero NO el reloj
    /// monótono: al reanudar hay N ticks vencidos. Entregarlos todos en un solo
    /// turno bloquea el hilo de QML segundos (cada uno corre la tubería completa
    /// de GpsSource) e inunda el mapa. Se entregan de `MAX_POR_BOMBEO` en
    /// `MAX_POR_BOMBEO` con turno inmediato (espera 0): ningún tick se pierde
    /// ni se agrupa, pero el bucle de eventos respira entre bloques.
    fn bombear_con(&mut self, ahora: i64) {
        // Cierre ya pedido (rama diferida pendiente): no se entrega nada más.
        if self.bombeando || self.parar_pendiente {
            return;
        }
        self.bombeando = true;
        for t in self.cola.bombear_limited(ahora, MAX_POR_BOMBEO) {
            self.entregar(t);
        }
        // Cierre pedido durante una entrega (la puerta de 2.2 puede cerrarse
        // desde un `Connections` síncrono): se ejecuta ahora, fuera de la
        // entrega, con `&mut` libre. Perder este cierre dejaría el feed emitiendo
        // con la fuente ya cambiada a hardware: dos fuentes vivas. Ojo: se hace
        // todavía con `bombeando = true` para que `soltar_timer` use la vía
        // diferida (`deleteLater`): estamos DENTRO del callback del QTimer y
        // un `delete` aquí sería un use-after-free (crítico 2, revisión 2.2).
        if self.parar_pendiente {
            self.detener_con_invalidacion(); // limpia la bandera
            self.bombeando = false;
            return;
        }
        self.bombeando = false;
        // Vaciado pedido durante la entrega: se ejecuta ya, con `&mut` libre.
        // Perderlo dejaría el móvil reproduciendo el ritmo viejo que el diseñador
        // acaba de cortar, que es justo lo que la orden decía que no pasara.
        if self.vaciar_pendiente {
            self.vaciar_con(reloj_ms());
            return;
        }
        self.sincronizar_estado();
        // Releer el reloj: la entrega del lote es síncrona y puede haber
        // costado milisegundos; rearma con el instante viejo atrasaría el feed
        // de forma acumulativa en cada lote.
        let despues = reloj_ms();
        if self.cola.pendientes() > 0 && !self.cola.pausado {
            // Queda atraso pendiente: siguiente bloque en el próximo turno.
            unsafe { navius_feed_timer_arm(self.timer_ptr_en_aseguro() as *mut c_void, 0) };
        } else {
            self.reprogramar(despues);
        }
    }

    /// El temporizador existe desde la primera entrega pendiente; este helper
    /// lo crea si falta (mismo camino que `reprogramar`).
    fn timer_ptr_en_aseguro(&mut self) -> usize {
        self.asegurar_timer();
        self.timer_ptr
    }

    fn asegurar_timer(&mut self) {
        if self.timer_ptr == 0 {
            let self_ptr = self as *mut Self as usize;
            self.timer_ptr = unsafe { navius_feed_timer_new(self_ptr) } as usize;
        }
    }

    fn soltar_timer(&mut self) {
        if self.timer_ptr == 0 {
            return;
        }
        if self.bombeando {
            // Dentro del callback del propio timer: `delete` aquí sería un
            // use-after-free (el slot `timeout` sigue en la pila). Se detiene
            // ya y se libera en el siguiente turno (`deleteLater`). Que
            // `asegurar_timer` creara un timer nuevo mientras el viejo espera
            // al colector es inofensivo: está parado y no se rearma solo; el
            // `deleteLater` sólo toca la instancia vieja. Crítico 2 de la
            // revisión 2.2.
            unsafe { navius_feed_timer_postergar_free(self.timer_ptr as *mut c_void) };
        } else {
            unsafe { navius_feed_timer_free(self.timer_ptr as *mut c_void) };
        }
        self.timer_ptr = 0;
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
    // `acc` arranca en -1: el centinela del hardware para «precisión
    // desconocida». 0 significaría precisión perfecta y engañaría al filtro.
    let mut t = Tick { has_fix: true, acc: -1.0, ..Default::default() };
    match j.mirar() {
        Some(b'[') => {
            j.comer(b'[');
            t.t_ms = ms_entero(j.numero()?)?;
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
            let mut trajo_t = false;
            j.comer(b'{');
            if !j.comer(b'}') {
                loop {
                    let clave = j.clave()?;
                    j.esperar(b':')?;
                    match clave.as_str() {
                        "t" | "t_ms" | "tms"                    => { t.t_ms = ms_entero(j.numero()?)?; trajo_t = true; },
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
            // Sin instante no hay planificación posible: mejor rechazar la
            // tanda que entregar ticks alocados (t_ms = 0 sale de inmediato).
            if !trajo_t {
                return Err(format!("tick sin t_ms en la posición {}", j.i));
            }
        }
        _ => return Err(format!("tick no reconocido en la posición {}", j.i)),
    }
    // Coordenadas y escalares finos y en rango: un NaN o un lon absurdo
    // envenenan el haversine, el snapping y el mapa sin dejar rastro.
    if !(-90.0..=90.0).contains(&t.lat) || !(-180.0..=180.0).contains(&t.lon) {
        return Err(format!("coordenada fuera de rango: {},{}", t.lat, t.lon));
    }
    if !t.kmh.is_finite() || t.kmh < 0.0 || !t.acc.is_finite() || t.acc < -1.0 {
        return Err(format!("velocidad/precisión fuera de rango: {},{}", t.kmh, t.acc));
    }
    Ok(t)
}

/// `pub(crate)` desde la 3.1: la prueba de la tanda del Reproductor la mete por
/// el MISMO parser que `cargar_ticks`/`encolar_tanda`, en vez de mirar
/// subcadenas del JSON (un formato que sólo se parece no es el que come el
/// feed). El puerto no se toca: es una función interna.
pub(crate) fn parsear_ticks(texto: &str) -> Result<Vec<Tick>, String> {
    let mut j = Json::nuevo(texto);
    // Cadena vacía NO es «cola vacía»: vaciar se pide con `[]`. Si se aceptara,
    // un descuido del productor limpiaría la reproducción en silencio.
    if j.mirar().is_none() {
        return Err("tanda vacía (para vaciar, manda [])".to_string());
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
    // Datos tras el cierre = dos tandas concatenadas: mejor rechazar que
    // descartar la segunda sin avisar.
    j.saltar_espacios();
    if j.i != j.s.len() {
        return Err(format!("datos tras el cierre en la posición {}", j.i));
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

    // El método de prueba (AC-3) genera el plan esperado: n ticks equidistantes,
    // en parado, con fix y acc declaradas, con el clamp aplicado. La emisión se
    // comprueba en el humo del dispositivo (ver comentario de `fijar_posiciones`).
    #[test]
    fn generar_secuencia_produce_el_plan_anunciado() {
        let v = generar_secuencia(40.5, -3.7, 4, 1000);
        assert_eq!(v.len(), 4);
        assert_eq!(v.iter().map(|t| t.t_ms).collect::<Vec<_>>(), vec![0, 1000, 2000, 3000]);
        assert!(v.iter().all(|t| t.lat == 40.5 && t.lon == -3.7 && t.kmh == 0.0
                               && t.acc == 5.0 && t.has_fix));
        // clamp: n negativo -> vacío; n enorme -> 3600; paso negativo -> 0.
        assert!(generar_secuencia(0.0, 0.0, -5, 1000).is_empty());
        assert_eq!(generar_secuencia(0.0, 0.0, 100_000, 1000).len(), 3600);
        assert_eq!(generar_secuencia(0.0, 0.0, 3, -7)[2].t_ms, 0);
    }

    // El tope por turno: un atraso grande no inunda un solo turno del bucle de
    // eventos, pero lo que no cabe NO se pierde: sale en el siguiente bombeo.
    #[test]
    fn bombeo_limited_no_inunda_y_no_pierde() {
        let mut c = ColaTicks::default();
        c.cargar((0..200).map(|i| tick(i * 1000, i as f64)).collect(), 0);
        c.iniciar(0);
        let d = c.bombear_limited(1_000_000, MAX_POR_BOMBEO);
        assert_eq!(d.len(), MAX_POR_BOMBEO);
        assert_eq!(c.pendientes(), 200 - MAX_POR_BOMBEO);
        let d2 = c.bombear_limited(1_000_000, MAX_POR_BOMBEO);
        assert_eq!(d2[0].lat, MAX_POR_BOMBEO as f64); // continúa por donde iba
        let resto = c.bombear(1_000_000);
        assert_eq!(resto.len(), 200 - 2 * MAX_POR_BOMBEO);
        assert_eq!(c.pendientes(), 0);
    }

    // Orden garantizado de las tandas: un tick anterior a los pendientes se
    // interpola en el sufijo sin tocar lo ya entregado.
    #[test]
    fn encolar_desordenada_se_intercala_entre_pendientes() {
        let mut c = ColaTicks::default();
        c.cargar(vec![tick(0, 1.0), tick(3000, 3.0), tick(5000, 5.0)], 0);
        c.iniciar(0);
        assert_eq!(c.bombear(0).len(), 1);      // entregado t=0
        c.encolar(vec![tick(1000, 1.5), tick(4000, 4.0)]);
        let d = c.bombear(9000);
        assert_eq!(d.iter().map(|t| t.t_ms).collect::<Vec<_>>(), vec![1000, 3000, 4000, 5000]);
    }

    // Recargar sobre un feed en marcha reinicia el reloj del plan: si no, una
    // ruta nueva se entregaría entera de golpe contra el ancla vieja.
    #[test]
    fn cargar_con_feed_activo_reancla_el_reloj() {
        let mut c = ColaTicks::default();
        c.cargar(vec![tick(0, 1.0)], 0);
        c.iniciar(0);
        c.cargar(vec![tick(0, 2.0), tick(1000, 3.0)], 500_000); // a los 500 s
        assert_eq!(c.plazo_actual(), Some(500_000));            // el de t=0 es ahora
        assert_eq!(c.bombear(500_000).len(), 1);
        assert_eq!(c.bombear(500_999).len(), 0);                // el otro no vence aún
    }

    // El parser endurecido: sin t_ms no hay plan; acc ausente es el centinela
    // -1 y no «precisión perfecta»; coordenadas absurdas se rechazan; cadena
    // vacía y datos colados tras el cierre también.
    #[test]
    fn parser_rechaza_entradas_peligrosas() {
        assert!(parsear_ticks(r#"[{"lat":40.0,"lon":-3.0}]"#).is_err());   // sin t_ms
        let t = parsear_ticks(r#"[{"t_ms":0,"lat":40.0,"lon":-3.0}]"#).unwrap();
        assert_eq!(t[0].acc, -1.0);                                          // centinela
        assert!(parsear_ticks("[[0,91.0,-3.0,0,5,1]]").is_err());            // lat>90
        assert!(parsear_ticks("[[0,40.0,-3.0,0,5,1]] extra").is_err());      // datos tras ]
        assert!(parsear_ticks("").is_err());                                 // vacía != []
        assert!(parsear_ticks("[[1e19,0,0,0,0,1]]").is_err());               // t_ms desborda
        assert!(parsear_ticks("[[0,40.0,-3.0,-5,5,1]]").is_err());           // kmh negativo
    }

    /// El contador plano de control (2.5, D5): cuenta lo que el feed entrega de
    /// verdad —no lo que se encola— y empieza de cero en cada plan, porque el
    /// receptor re-ancla su propio contador en el mismo instante.
    #[test]
    fn el_contador_de_entregados_cuenta_lo_que_sale_por_el_puerto() {
        let mut c = ColaTicks::default();
        c.cargar((0..4).map(|i| tick(i * 1000, i as f64)).collect(), 0);
        c.iniciar(0);
        assert_eq!(c.entregados, 0, "nada entregado todavía");
        c.bombear(0);
        assert_eq!(c.entregados, 1, "sólo el que venció");
        c.bombear(10_000);
        assert_eq!(c.entregados, 4, "los cuatro, uno por uno");
        // Plan nuevo: cuenta nueva (el receptor también re-ancla).
        c.cargar(vec![tick(0, 9.0)], 20_000);
        assert_eq!(c.entregados, 0);
        c.iniciar(20_000);
        c.bombear(20_000);
        assert_eq!(c.entregados, 1);
        // Y `detener` la deja a cero (el puerto se invalida).
        c.detener();
        assert_eq!(c.entregados, 0);
    }

    /// 2.5 (D5): la tanda que prepara el receptor de rd-core tiene que ser
    /// legible por esta parsera **sin tocar nada**. Es el contrato entre las dos
    /// mitades del cable —el anclaje y el hueco se deciden en rd-core, el formato
    /// y el reloj viven aquí— y no lo comprueba ninguna otra prueba.
    #[test]
    fn la_tanda_del_receptor_es_legible_por_el_feed() {
        use rd_core::enlace::canal::streaming::{Entrega, ReceptorTicks, Tick, PRE_BUFFER_MS};
        let mut r = ReceptorTicks::nuevo();
        let t0 = Tick::nuevo(0, 1_700_000_000_000, 40.4168, -3.7038, 36.0, 4.0, true);
        let json = match r.recibir(&t0, 0).expect("tick bueno") {
            Entrega::Iniciar(j) => j,
            otro => panic!("el primero tiene que arrancar el plan: {otro:?}"),
        };
        let plan = parsear_ticks(&json).expect("el feed lee la tanda del receptor");
        assert_eq!(plan.len(), 1);
        assert_eq!(plan[0].t_ms, PRE_BUFFER_MS, "el primero va 2 s por delante");
        assert!((plan[0].kmh - 36.0).abs() < 1e-9, "el canal va en m/s y el feed en km/h");
        assert!((plan[0].lat - 40.4168).abs() < 1e-9);
        assert!(plan[0].has_fix);

        // Y el segundo, con el espaciado del modelo, también: es la tanda que
        // QML pasa a `encolar_tanda` sin re-anclar.
        let t1 = Tick::nuevo(1, 1_700_000_001_000, 40.4169, -3.7038, 36.0, 4.0, true);
        let json = match r.recibir(&t1, 1_000).expect("tick bueno") {
            Entrega::Anadir(j) => j,
            otro => panic!("{otro:?}"),
        };
        let plan = parsear_ticks(&json).expect("el feed lee la continuación");
        assert_eq!(plan[0].t_ms, PRE_BUFFER_MS + 1_000);

        // Y de punta a punta: con la tanda cargada e iniciada en 0, el primer
        // tick no sale antes del pre-buffer y el segundo, un segundo después.
        // Es la fila «Emisión normal» de la matriz de 2.5 vista desde el feed.
        let mut c = ColaTicks::default();
        c.cargar(
            vec![
                tick(PRE_BUFFER_MS, 1.0),
                tick(PRE_BUFFER_MS + 1_000, 2.0),
            ],
            0,
        );
        c.iniciar(0);
        assert_eq!(c.bombear(PRE_BUFFER_MS - 1).len(), 0, "antes del pre-buffer no hay nada");
        assert_eq!(c.bombear(PRE_BUFFER_MS).len(), 1);
        assert_eq!(c.bombear(PRE_BUFFER_MS + 999).len(), 0);
        assert_eq!(c.bombear(PRE_BUFFER_MS + 1_000).len(), 1);
    }

    #[test]
    fn cola_entrega_en_orden_y_completa() {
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

    // ── 3.4: velocidad y salto por la cola ───────────────────────────────

    fn tick_kmh(t_ms: i64, lat: f64, kmh: f64) -> Tick {
        Tick { t_ms, lat, lon: 0.0, kmh, acc: 5.0, has_fix: true }
    }

    /// `velocidad` reescala los pendientes alrededor del tick en curso y
    /// también la velocidad declarada (FR-21). Lo entregado no se toca.
    #[test]
    fn velocidad_reescala_lo_pendiente_y_la_velocidad() {
        let mut c = ColaTicks::default();
        c.cargar(vec![
            tick_kmh(0, 1.0, 30.0),
            tick_kmh(1000, 2.0, 36.0),
            tick_kmh(2000, 3.0, 42.0),
        ], 0);
        c.iniciar(0);
        assert_eq!(c.bombear(1000).len(), 2, "salen el 0 y el 1");
        c.velocidad(200).unwrap();
        assert_eq!(c.factor_x100, 200);
        // La base es el tick en curso (el de 2000, el único pendiente): se
        // reescala a su alrededor y queda en su sitio; lo que cambia es la
        // velocidad declarada. Sale a su plazo (ancla 0 + 2000).
        let salida = c.bombear(2000);
        assert_eq!(salida.len(), 1);
        assert!((salida[0].kmh - 84.0).abs() < 1e-9, "la velocidad declarada se dobla");
    }

    /// Factores inventados: la cola no se toca y se dice por qué.
    #[test]
    fn velocidad_rechaza_lo_que_no_existe() {
        let mut c = ColaTicks::default();
        c.cargar(vec![tick(0, 1.0), tick(1000, 2.0)], 0);
        c.iniciar(0);
        assert!(c.velocidad(175).is_err());
        assert!(c.velocidad(0).is_err());
        assert_eq!(c.factor_x100, 100, "el factor no cambió");
        assert_eq!(c.ticks[1].t_ms, 1000, "el plan no se tocó");
    }

    /// `saltar_a` lleva el cursor al tick objetivo y lo re-ancla para que
    /// salga ya; la cuenta de entregados sigue (sin rollback de la cuenta).
    #[test]
    fn saltar_a_reancla_y_sigue_contando() {
        let mut c = ColaTicks::default();
        c.cargar(vec![
            tick(0, 1.0), tick(1000, 2.0), tick(2000, 3.0), tick(3000, 4.0),
        ], 0);
        c.iniciar(0);
        assert_eq!(c.bombear(1000).len(), 2);
        c.saltar_a(2500, 5000).unwrap();
        assert_eq!(c.entregados, 2, "lo entregado no vuelve atrás");
        // El objetivo cae en el tick de 3000, re-anclado para salir ya.
        let salida = c.bombear(5000);
        assert_eq!(salida.len(), 1);
        assert_eq!(salida[0].lat, 4.0);
        assert_eq!(c.pendientes(), 0);
    }

    /// «avanzar» se salta el tick en curso y «retroceder» lo rehace, sin
    /// rollback de la cuenta (FR-21).
    #[test]
    fn avanzar_y_retroceder_mueven_el_cursor_sin_rollback() {
        let mut c = ColaTicks::default();
        c.cargar(vec![tick(0, 1.0), tick(1000, 2.0), tick(2000, 3.0)], 0);
        c.iniciar(0);
        assert_eq!(c.bombear(0).len(), 1, "sale el tick 0");
        assert_eq!(c.cursor, 1, "el cursor señala ahora el tick de 1000");
        c.avanzar(1000).unwrap();
        assert_eq!(c.cursor, 2, "avanzar se salta el de 1000 y señala el de 2000");
        assert_eq!(c.entregados, 1, "la cuenta no se toca");
        let salida = c.bombear(1000);
        assert_eq!(salida.len(), 1, "re-anclado, el de 2000 sale ya");
        assert_eq!(salida[0].lat, 3.0);
        // Tras entregar el de 2000, el cursor señala el final; «retroceder»
        // vuelve un tick: el de 2000 se re-entrega (la cuenta sigue sumando,
        // que es lo que FR-21 llama «sin rollback»).
        c.retroceder(1000).unwrap();
        assert_eq!(c.cursor, 2, "vuelve un tick atrás");
        let salida = c.bombear(1000);
        assert_eq!(salida.len(), 1, "se re-entrega el punto anterior");
        assert_eq!(salida[0].lat, 3.0);
        assert_eq!(c.entregados, 3, "retroceder vuelve a contar lo que re-entrega");
    }

    /// Un objetivo que pasa del final no mueve nada.
    #[test]
    fn saltar_a_fuera_de_plan_no_toca_nada() {
        let mut c = ColaTicks::default();
        c.cargar(vec![tick(0, 1.0), tick(1000, 2.0)], 0);
        c.iniciar(0);
        assert!(c.saltar_a(9999, 0).is_err());
        assert_eq!(c.cursor, 0);
    }

    /// Sin emisión en curso, saltar se rechaza (no hay plan que re-anclar).
    #[test]
    fn saltar_a_sin_emision_se_rechaza() {
        let mut c = ColaTicks::default();
        assert!(c.saltar_a(0, 0).is_err());
    }

    /// 2.6 (`speed`, `seek`): se tira lo pendiente, no lo entregado. El plan sigue
    /// vivo y la cola vacía se declara como está: un receptor real sin datos nuevos
    /// dice eso, no «sin fix».
    #[test]
    fn vaciar_pendientes_deja_lo_entregado_y_el_plan_vivo() {
        let mut c = ColaTicks::default();
        c.cargar(vec![tick(0, 1.0), tick(1000, 2.0), tick(2000, 3.0), tick(3000, 4.0)], 0);
        c.iniciar(0);
        assert_eq!(c.bombear(1000).len(), 2, "salen el 0 y el 1");
        c.vaciar_pendientes();
        assert_eq!(c.pendientes(), 0, "lo que quedaba (2 y 3) se tiró");
        assert_eq!(c.entregados, 2, "la cuenta de lo entregado no se toca");
        assert!(c.activo, "el plan sigue en marcha: no es un `detener()`");
        assert!(c.pausado_por_cola(), "y se declara cola vacía, que es la verdad");
        assert_eq!(c.bombear(9_000).len(), 0, "no reaparece nada de lo tirado");
        // El plan nuevo entra encima sin reordenar lo de antes.
        c.encolar(vec![tick(0, 9.0), tick(500, 9.5)]);
        assert_eq!(c.bombear(0)[0].lat, 9.0);
        assert_eq!(c.entregados, 3, "la cuenta sigue contando");
    }

    /// 2.6: `recargar` (plan nuevo por control) re-ancla y tira lo pendiente, pero
    /// NO pone la cuenta a cero. Eso es lo que distingue un cambio de ritmo de una
    /// emisión nueva, y es lo que sacó el humo del 22/11: con `cargar` + `iniciar`
    /// el contador del móvil caía a 0 a mitad de emisión y el ritmo medido sobre él
    /// no quería decir nada.
    #[test]
    fn recargar_conserva_lo_entregado_y_ancla_el_plan_nuevo() {
        let mut c = ColaTicks::default();
        c.cargar(vec![tick(0, 1.0), tick(1000, 2.0), tick(2000, 3.0)], 0);
        c.iniciar(0);
        assert_eq!(c.bombear(1000).len(), 2);
        assert_eq!(c.entregados, 2);
        // El plan del ritmo nuevo (2×): más apretado y anclado ahora.
        c.recargar(vec![tick(0, 7.0), tick(500, 7.5), tick(1000, 8.0)], 5_000);
        assert_eq!(c.entregados, 2, "la cuenta sigue donde estaba");
        assert!(c.activo && !c.pausado, "el plan nuevo suena");
        assert_eq!(c.plazo_actual(), Some(5_000), "anclado al instante de recibir");
        assert_eq!(c.bombear(5_000)[0].lat, 7.0, "lo que entra es lo que se entrega");
        assert_eq!(c.bombear(5_500)[0].lat, 7.5);
        assert_eq!(c.entregados, 4, "y la cuenta sigue sumando");
    }

    /// El vaciado puede pedirce dentro de una entrega (una señal del propio feed
    /// devuelve la llamada al método): se encola y se ejecuta al acabar el lote, no
    /// se pierde — perderlo dejaría el móvil reproduciendo el ritmo que acaban de
    /// cortar.
    #[test]
    fn vaciar_pendientes_se_encola_si_cae_dentro_de_una_entrega() {
        let mut c = ColaTicks::default();
        c.cargar(vec![tick(0, 1.0), tick(1000, 2.0)], 0);
        c.iniciar(0);
        c.pausar(0);
        assert_eq!(c.plazo_actual(), None, "en pausa no hay plazo");
        c.reanudar(500);
        assert_eq!(c.plazo_actual(), Some(500), "el plazo se corre, no se pierde");
        c.vaciar_pendientes();
        assert_eq!(c.plazo_actual(), None, "vacío: nada que planificar");
        assert!(c.activo && !c.pausado, "el vaciar no congela ni para");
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
        assert!(parsear_ticks("").is_err()); // vaciar se pide con []
        assert!(parsear_ticks("[]").expect("lista vacía").is_empty());
    }

    // Regresión del humo del dispositivo (2.1): `cargar` sobre feed parado deja
    // plan definido pero inerte (cargar-then-iniciar, doc del módulo). El
    // método de prueba `secuencia_estatica` no puede instanciarse aquí (límite
    // qmetaobject, ver D11 del spec), así que se fija el contrato de la cola
    // que aquel debe respetar: sin `iniciar` no se entrega NADA; con él, el
    // tick t=0 sale en el mismo instante del arranque.
    #[test]
    fn cargar_sin_iniciar_no_entrega_e_iniciar_saca_el_primer_tick() {
        let mut c = ColaTicks::default();
        c.cargar(generar_secuencia(52.52, 13.405, 3, 1000), 1_000);
        assert!(c.bombear(1_000).is_empty(), "plan inerte no entrega");
        c.iniciar(1_000);
        let t = c.bombear(1_000);
        assert_eq!(t.len(), 1);
        assert_eq!((t[0].lat, t[0].lon), (52.52, 13.405));
        assert_eq!(c.bombear(1_499).len(), 0); // el siguiente vence a los 1000 ms
        assert_eq!(c.bombear(2_001).len(), 1);
    }

    // `source_set` (historia 2.2): sólo dos valores legítimos; el resto se
    // rechaza sin adivinar (un «simular», «on» o «1» no son la orden).
    #[test]
    fn source_set_solo_acepta_sim_y_hardware() {
        assert_eq!(fuente_desde_orden(Some("sim")), Some(true));
        assert_eq!(fuente_desde_orden(Some("hardware")), Some(false));
        assert_eq!(fuente_desde_orden(Some("  SIM ")), Some(true));
        assert_eq!(fuente_desde_orden(Some("HaRdWaRe")), Some(false));
        assert_eq!(fuente_desde_orden(None), None);
        assert_eq!(fuente_desde_orden(Some("")), None);
        for basura in ["1", "on", "si", "simular", "gps", "sim hardware", "hardwares"] {
            assert_eq!(fuente_desde_orden(Some(basura)), None, "{basura}");
        }
    }
}
