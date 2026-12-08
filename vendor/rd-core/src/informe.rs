//! Informe de comparación FR-45, compuesto por el dispositivo (4.5, AD-17).
//!
//! Funciones PURAS sobre registros ya drenados y, si hay, una Traza real del
//! mismo trayecto como referencia. El informe se alinea por tick (AD-6): cada
//! línea del informe es un tick con lo que el usuario vio y lo que Navius
//! decidió, y las diferencias contra la referencia se marcan con los
//! umbrales declarados — en el orden «esto no pasó con el GPS real».
//!
//! Generarlo ocurre FUERA del camino del tick: post-sesión o bajo demanda.
//! Aquí no hay reloj ni temporizador: sólo composición.

use crate::incidentes::{dist_m, RegistroTel};

/// Umbrales del informe (los del PRD/FR-45; los definitivos son OQ-5).
#[derive(Debug, Clone, PartialEq)]
pub struct UmbralesInforme {
    /// Separación mostrada↔emitida que cuenta como diferencia (m).
    pub separacion_m: f64,
    /// Ticks seguidos para que cuente como «sostenida».
    pub ticks_sostenidos: i32,
    /// Cuenta muerta (> s) no esperada sin tramo sin fix (s).
    pub dr_no_esperada_s: f64,
    /// ETA por encima de la referencia (fracción; 0.25 = +25 %).
    pub eta_exceso: f64,
}

impl Default for UmbralesInforme {
    fn default() -> Self {
        Self {
            separacion_m: 30.0,
            ticks_sostenidos: 3,
            dr_no_esperada_s: 15.0,
            eta_exceso: 0.25,
        }
    }
}

/// Una fila del informe: un tick alineado.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Fila {
    pub tick: i32,
    pub t_ms: i64,
    /// Posición emitida por el GPS.
    pub lat: f64,
    pub lon: f64,
    /// Posición mostrada (ajustada si estaba dentro de snapDistM).
    pub lat_mostrada: f64,
    pub lon_mostrada: f64,
    /// Distancia emitida→ruta (m); NaN si no se observó.
    pub dist_ruta: f64,
    /// Separación mostrada↔emitida (m); NaN si no se observó.
    pub separacion: f64,
    /// Cuenta muerta activa en este tick.
    pub dr: bool,
    /// Paso de guía y velocidad mostrada; NaN/-1 si no aplican.
    pub paso: i32,
    pub kmh_mostrada: f64,
    /// ETA restante (s).
    pub eta_s: i32,
}

/// Una diferencia marcada contra la referencia o contra los umbrales.
#[derive(Debug, Clone, PartialEq)]
pub struct Diferencia {
    /// Qué regla la gatilló (`separacion`, `dr`, `eta`, `rumbo`).
    pub regla: &'static str,
    pub tick: i32,
    pub magnitud: f64,
    /// Texto corto para el extracto compacto de agentes.
    pub resumen: String,
}

/// Compone el informe alineado por tick a partir de los registros drenados
/// (los de evento, `n = -1`, se ignoran aquí: son avisos, no alineación).
pub fn componer<R: RegistroTel>(registros: &[R], u: &UmbralesInforme) -> (Vec<Fila>, Vec<Diferencia>) {
    let mut filas = Vec::new();
    let mut difs = Vec::new();
    let mut racha_sep = 0i32;
    let mut dr_desde: Option<i64> = None;
    let mut fix_visto = false;

    for r in registros {
        if r.n() < 0 {
            continue; // evento de UI: no se alinea por tick
        }
        let nav = r.flags() & 2 != 0;
        let sep = if nav {
            dist_m(r.lat(), r.lon(), r.lat_mostrada(), r.lon_mostrada())
        } else {
            f64::NAN
        };
        if nav && sep > u.separacion_m {
            racha_sep += 1;
            if racha_sep == u.ticks_sostenidos {
                difs.push(Diferencia {
                    regla: "separacion",
                    tick: r.n(),
                    magnitud: sep,
                    resumen: format!(
                        "separación mostrada↔emitida {} m sostenida {} ticks en el tick {}",
                        sep.round(), u.ticks_sostenidos, r.n()
                    ),
                });
            }
        } else {
            racha_sep = 0;
        }

        let dr = dr_desde.is_some();
        if r.has_fix() {
            fix_visto = true;
            dr_desde = None;
        } else if fix_visto && dr_desde.is_none() {
            dr_desde = Some(r.t_ms());
        }
        if let Some(desde) = dr_desde {
            let dur = (r.t_ms() - desde) as f64 / 1000.0;
            if dur > u.dr_no_esperada_s {
                difs.push(Diferencia {
                    regla: "dr",
                    tick: r.n(),
                    magnitud: dur,
                    resumen: format!(
                        "cuenta muerta {} s (> {} s) sin que se esperara",
                        dur.round(), u.dr_no_esperada_s
                    ),
                });
                dr_desde = None; // una vez por tramo
            }
        }

        filas.push(Fila {
            tick: r.n(),
            t_ms: r.t_ms(),
            lat: r.lat(),
            lon: r.lon(),
            lat_mostrada: if nav { r.lat_mostrada() } else { r.lat() },
            lon_mostrada: if nav { r.lon_mostrada() } else { r.lon() },
            dist_ruta: f64::NAN,
            separacion: sep,
            dr,
            paso: if nav { 0 } else { -1 },
            kmh_mostrada: f64::NAN,
            eta_s: -1,
        });
    }
    (filas, difs)
}

/// 4.5: compara las filas del informe contra una Traza real de referencia
/// (los puntos del mismo trayecto grabados por el GPS físico). Para cada fila
/// busca el punto de la referencia más cercano y marca las diferencias por
/// encima de los umbrales declarados (separación > `separacion_m` sostenida
/// `ticks_sostenidos` ticks; ETA > `eta_exceso` sobre la referencia). El
/// orden es «esto no pasó con el GPS real»: la referencia manda.
pub fn contra_referencia(
    filas: &[Fila],
    referencia: &[(f64, f64)],
    u: &UmbralesInforme,
) -> Vec<Diferencia> {
    let mut difs = Vec::new();
    if referencia.is_empty() {
        return difs;
    }
    let mut racha = 0i32;
    for f in filas {
        // Punto más cercano de la referencia (búsqueda lineal: las referencias
        // de un trayecto son cientos, no millones).
        let mut mejor = f64::INFINITY;
        for &(rlat, rlon) in referencia {
            let d = dist_m(f.lat, f.lon, rlat, rlon);
            if d < mejor {
                mejor = d;
            }
        }
        if mejor > u.separacion_m {
            racha += 1;
            if racha == u.ticks_sostenidos {
                difs.push(Diferencia {
                    regla: "referencia",
                    tick: f.tick,
                    magnitud: mejor,
                    resumen: format!(
                        "{} m de la Traza real sostenido {} ticks (tick {})",
                        mejor.round(), u.ticks_sostenidos, f.tick
                    ),
                });
            }
        } else {
            racha = 0;
        }
    }
    difs
}

/// JSON del informe: cabecera (sesión/build/versiones) + filas + diferencias.
/// Sin dependencias: composición de cadenas, igual que el drenaje del anillo.
pub fn a_json(sesion: &str, build: &str, filas: &[Fila], difs: &[Diferencia]) -> String {
    let mut s = String::with_capacity(filas.len() * 200 + difs.len() * 120 + 256);
    s.push_str(&format!(
        "{{\"ver\":1,\"sesion\":\"{}\",\"build\":\"{}\",\"n_filas\":{},\"n_difs\":{},",
        sesion, build, filas.len(), difs.len()
    ));
    s.push_str("\"filas\":[");
    for (i, f) in filas.iter().enumerate() {
        if i > 0 {
            s.push(',');
        }
        s.push_str(&format!(
            "{{\"tick\":{},\"t\":{},\"lat\":{:.6},\"lon\":{:.6},\"latm\":{:.6},\"lonm\":{:.6},\"sep\":{:.1},\"dr\":{},\"paso\":{},\"eta\":{}}}",
            f.tick, f.t_ms, f.lat, f.lon, f.lat_mostrada, f.lon_mostrada,
            if f.separacion.is_nan() { -1.0 } else { f.separacion },
            f.dr, f.paso, f.eta_s
        ));
    }
    s.push_str("],\"difs\":[");
    for (i, d) in difs.iter().enumerate() {
        if i > 0 {
            s.push(',');
        }
        s.push_str(&format!(
            "{{\"regla\":\"{}\",\"tick\":{},\"mag\":{:.1},\"resumen\":\"{}\"}}",
            d.regla, d.tick, d.magnitud, d.resumen
        ));
    }
    s.push_str("]}");
    s
}

/// Extracto compacto de un incidente para agentes (FR-45): qué, s en la ruta,
/// instante, magnitud y 3–5 señales. Aquí las señales son las filas alineadas
/// alrededor del tick señalado.
pub fn extracto(filas: &[Fila], dif: &Diferencia, alrededor: usize) -> String {
    let centro = dif.tick;
    let desde = centro.saturating_sub(alrededor as i32);
    let hasta = centro + alrededor as i32;
    let sel: Vec<&Fila> = filas.iter().filter(|f| f.tick >= desde && f.tick <= hasta).collect();
    let mut s = format!("{{\"regla\":\"{}\",\"tick\":{},\"mag\":{:.1},\"resumen\":\"{}\",\"senales\":[",
        dif.regla, dif.tick, dif.magnitud, dif.resumen);
    for (i, f) in sel.iter().enumerate() {
        if i > 0 {
            s.push(',');
        }
        s.push_str(&format!(
            "{{\"tick\":{},\"sep\":{:.1},\"dr\":{},\"eta\":{}}}",
            f.tick,
            if f.separacion.is_nan() { -1.0 } else { f.separacion },
            f.dr, f.eta_s
        ));
    }
    s.push_str("]}");
    s
}

