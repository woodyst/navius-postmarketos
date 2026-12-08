//! Detección de incidentes sobre la Telemetría (historia 4.6, FR-38).
//!
//! Funciones PURAS sobre registros ya drenados: quien llama decide cuándo
//! evaluar (al drenar, al pedir `incidentes.listar`), nunca el camino del
//! tick. El anillo no sabe de incidentes; esto los DERIVA.
//!
//! Reglas iniciales documentadas (las 4.6 del épico):
//!
//! 1. **Separación mostrada↔emitida sostenida**: la posición MOSTRADA
//!    (`lat_mostrada`, grupo nav) se separa de la EMITIDA (`lat/lon`) más de
//!    `separacion_m` durante `ticks_sostenidos` ticks seguidos.
//! 2. **Aviso de radar esperado y ausente**: en la ventana de `radio_m`
//!    alrededor de un radar del trayecto no hay ningún evento
//!    `AVISO_RADAR`. (El contraste con los radares del Fichero lo trae quien
//!    llama; aquí sólo se contrasta lo que hay.)
//! 3. **Reactividad anómala tras recuperar el fix**: tras un tramo sin fix
//!    (`has_fix=false`), el primer registro con fix llega con `acc` peor que
//!    `acc_max_ms` — la cuenta muerta no se apagó a tiempo.
//!
//! Los umbrales definitivos son OQ-5 (catálogo de incidentes M3): los valores
//! por defecto son los del PRD y se declaran como pregunta abierta con dueño.

/// Umbrales de detección (valores del PRD; OQ-5 pendientes de cerrar).
#[derive(Debug, Clone, PartialEq)]
pub struct Umbrales {
    /// M de separación mostrada↔emitida (regla 1).
    pub separacion_m: f64,
    /// Ticks seguidos por encima del umbral (regla 1).
    pub ticks_sostenidos: i32,
    /// M alrededor del radar buscando el aviso esperado (regla 2).
    pub radio_m: f64,
    /// Precisión máxima aceptable al recuperar el fix (regla 3), en metros.
    pub acc_max_ms: f32,
}

impl Default for Umbrales {
    fn default() -> Self {
        Self {
            separacion_m: 30.0,
            ticks_sostenidos: 3,
            radio_m: 400.0,
            acc_max_ms: 25.0,
        }
    }
}

/// kinds of incident. Numeric ids so the JSON stays flat and the UI can group.
pub mod tipo {
    pub const SEPARACION: u16 = 1;
    pub const RADAR_AUSENTE: u16 = 2;
    pub const REACTIVIDAD: u16 = 3;
}

/// Un incidente señalado: qué, dónde, cuándo y cuánto.
#[derive(Debug, Clone, PartialEq)]
pub struct Incidente {
    pub tipo: u16,
    /// Tick en el que se señala (el del último registro de la racha).
    pub tick: i32,
    /// Instantánea monótona del registro que lo gatilló.
    pub t_ms: i64,
    /// Magnitud observada (metros separados, metros al radar, metros de acc).
    pub magnitud: f64,
    /// Posición del incidente (la emitida, que es la que se sostiene).
    pub lat: f64,
    pub lon: f64,
}

/// Distancia haversine en metros (la misma fórmula que usa el contrato).
pub fn dist_m(lat1: f64, lon1: f64, lat2: f64, lon2: f64) -> f64 {
    let r = 6_371_000.0f64;
    let dlat = (lat2 - lat1).to_radians();
    let dlon = (lon2 - lon1).to_radians();
    let a = (dlat / 2.0).sin().powi(2)
        + lat1.to_radians().cos() * lat2.to_radians().cos() * (dlon / 2.0).sin().powi(2);
    2.0 * r * a.sqrt().asin()
}

/// Vista mínima de un registro para las reglas: el anillo real cumple este
/// contrato campo a campo (así las pruebas no necesitan el struct entero ni
/// la cáscara Qt).
pub trait RegistroTel {
    fn n(&self) -> i32;
    fn t_ms(&self) -> i64;
    fn lat(&self) -> f64;
    fn lon(&self) -> f64;
    fn has_fix(&self) -> bool;
    fn acc(&self) -> f32;
    fn flags(&self) -> u32;
    fn lat_mostrada(&self) -> f64;
    fn lon_mostrada(&self) -> f64;
    fn evento(&self) -> u16;
}

const F_NAV: u32 = 1 << 1;
const F_EVENTO: u32 = 1 << 4;
const EV_AVISO_RADAR: u16 = 1;

/// Regla 1: separación mostrada↔emitida sostenida. Recorre los registros con
/// grupo nav y señala cada racha que supera el umbral `ticks_sostenidos`
/// veces seguidas. Una racha produce UN incidente (el del último tick de la
/// racha): la lista no se infla con la misma desviación tick a tick.
pub fn separacion_sostenida<R: RegistroTel>(
    registros: &[R],
    u: &Umbrales,
) -> Vec<Incidente> {
    let mut salida = Vec::new();
    let mut racha = 0i32;
    let mut peor = 0.0f64;
    for r in registros {
        if r.flags() & F_NAV == 0 {
            continue;
        }
        let d = dist_m(r.lat(), r.lon(), r.lat_mostrada(), r.lon_mostrada());
        if d > u.separacion_m {
            racha += 1;
            peor = peor.max(d);
            if racha == u.ticks_sostenidos {
                salida.push(Incidente {
                    tipo: tipo::SEPARACION,
                    tick: r.n(),
                    t_ms: r.t_ms(),
                    magnitud: d,
                    lat: r.lat(),
                    lon: r.lon(),
                });
            }
        } else {
            racha = 0;
            peor = 0.0;
        }
    }
    let _ = peor;
    salida
}

/// Regla 2: aviso de radar esperado y ausente. `radares` son las posiciones
/// (lat, lon) del trayecto; si un registro pasa a menos de `radio_m` de uno y
/// en la ventana [llegada, salida] no hay evento `AVISO_RADAR`, se señala.
/// `ventana_regs` son los registros siguientes al cruce en los que se busca
/// el aviso (típicamente los ~2 s de la cadencia).
pub fn radar_ausente<R: RegistroTel>(
    registros: &[R],
    radares: &[(f64, f64)],
    u: &Umbrales,
    ventana_regs: usize,
) -> Vec<Incidente> {
    let mut salida = Vec::new();
    // Un incidente POR RADAR, no por registro cerca: si el trayecto pasa
    // varios registros dentro del radio, el primero que cruce sin aviso se
    // señala y el radar queda marcado.
    let mut marcados = vec![false; radares.len()];
    for (i, r) in registros.iter().enumerate() {
        if r.flags() & F_NAV == 0 {
            continue;
        }
        for (k, &(rlat, rlon)) in radares.iter().enumerate() {
            if marcados[k] {
                continue;
            }
            let d = dist_m(r.lat(), r.lon(), rlat, rlon);
            if d > u.radio_m {
                continue;
            }
            // Cruce del radar: buscar el aviso en la ventana siguiente.
            let hasta = (i + ventana_regs).min(registros.len());
            let hubo = registros[i..hasta]
                .iter()
                .any(|x| x.flags() & F_EVENTO != 0 && x.evento() == EV_AVISO_RADAR);
            if !hubo {
                marcados[k] = true;
                salida.push(Incidente {
                    tipo: tipo::RADAR_AUSENTE,
                    tick: r.n(),
                    t_ms: r.t_ms(),
                    magnitud: d,
                    lat: rlat,
                    lon: rlon,
                });
                break;
            }
        }
    }
    salida
}

/// Regla 3: reactividad anómala tras recuperar el fix. Tras un tramo sin
/// fix, el primer registro con fix llega con `acc` peor que `acc_max_ms`.
pub fn reactividad_anomala<R: RegistroTel>(registros: &[R], u: &Umbrales) -> Vec<Incidente> {
    let mut salida = Vec::new();
    let mut sin_fix = false;
    for r in registros {
        if !r.has_fix() {
            sin_fix = true;
            continue;
        }
        if sin_fix {
            sin_fix = false;
            if r.acc() > u.acc_max_ms {
                salida.push(Incidente {
                    tipo: tipo::REACTIVIDAD,
                    tick: r.n(),
                    t_ms: r.t_ms(),
                    magnitud: r.acc() as f64,
                    lat: r.lat(),
                    lon: r.lon(),
                });
            }
        }
    }
    salida
}

/// Las tres reglas juntas, en el orden «esto no pasó con el GPS real».
pub fn detectar<R: RegistroTel>(registros: &[R], radares: &[(f64, f64)], u: &Umbrales) -> Vec<Incidente> {
    let mut v = separacion_sostenida(registros, u);
    v.extend(reactividad_anomala(registros, u));
    v.extend(radar_ausente(registros, radares, u, 8));
    v
}

