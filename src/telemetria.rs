//! Telemetría pasiva (historias 4.1 + 4.2, AD-17).
//!
//! Un anillo de structs fijos por tick: `anotar_pos` mete un registro en
//! O(1) desde la llamada que Main.qml ya hace en `position_changed`; no hay
//! JSON, no hay cadenas, no hay heap por registro. La serialización ocurre
//! EXCLUSIVAMENTE en `drenar` (lotes o demanda), nunca al recoger.
//!
//! Coste cero en reposo (AD-19): QML instancia este objeto dentro del mismo
//! Loader que el Reproductor (`active: root.simGpsRealActivo`), así que con la
//! puerta de Debug cerrada no existe el objeto — no hay anillo, ni llamada, ni
//! temporizador asociado.
//!
//! 4.2 — el registro es ANCHO: además del GPS del tick, lleva los grupos de
//! navegación, avisos y mapa que QML pasa por parámetro (QML es el único
//! orquestador; aquí sólo se guardan). Los grupos que no aplican llevan su
//! bandera (`flags`) a 0. Además existe `anotar_evento`: los cambios de UI
//! fuera de tick (aparece un aviso, cambia la indicación) producen registro
//! sin esperar un tick nuevo, con `n = -1`.
//!
//! El anillo es una estructura de datos pura (`Anillo`), testeable sin Qt;
//! `Telemetria` es sólo su cáscara publicada a QML.
//!
//! Esquema versionado: `VER = 1`. Documentado en
//! `docs/TELEMETRIA-ESQUEMA.md` (repo del teléfono), con los sensibles
//! marcados. La posición (lat/lon) es sensible: el drenaje la anuncia en la
//! cabecera (`"sens"`), no registro a registro.

use qmetaobject::*;
use std::collections::VecDeque;

/// Versión del esquema de campos (D3 de la 4.2). Todo drenaje la anuncia.
pub const VER: u32 = 1;

/// Versión del binario que la Cabecera del drenaje anuncia (AD-18). Se
/// actualiza a mano junto al APKBUILD: es la misma cifra que recibe el
/// usuario, y el esquema de telemetría se lee contra ella.
pub const BUILD: &str = env!("CARGO_PKG_VERSION");

/// Capacidad del anillo en registros. Con el struct de 4.2 (~160 B) son
/// ~650 kB por sesión: acotado y holgado para la RAM del epo2; un productor
/// desbocado sólo puede descartar registros viejos.
pub const CAPACIDAD: usize = 4096;

/// Techo declarado del tamaño del registro (4.2 lo sube de 128 a 256). La
/// prueba lo verifica con `size_of`: si alguien añade un campo que lo haga
/// crecer, el test falla y obliga a decidir.
// Lo usan las pruebas de tamaño y los consumidores del esquema (documentado
// en TELEMETRIA-ESQUEMA.md); el compilador no ve el uso desde tests.
#[allow(dead_code)]
pub const TAM_MAX_B: usize = 256;

// Banderas del registro (`flags`): qué grupos son reales.
pub const F_GPS: u32 = 1 << 0;      // el GPS del tick (siempre en anotar_pos)
pub const F_NAV: u32 = 1 << 1;      // navegación activa (ruta, paso, ETA…)
#[allow(dead_code)]  // contrato del esquema; lo usan tests/consumidores
pub const F_AVISO: u32 = 1 << 2;    // hay un aviso asociado al registro
pub const F_MAPA: u32 = 1 << 3;     // centro/zoom/orientación capturados
pub const F_EVENTO: u32 = 1 << 4;   // registro de cambio de UI fuera de tick

/// Origen del registro. Bandera, no cadena: el anillo no almacena texto.
#[allow(dead_code)]  // contrato del esquema; los usa la serialización
pub const FUENTE_FEED: u8 = 0;      // SimGpsFeed (fichero reproduciendo)
#[allow(dead_code)]  // contrato del esquema; los usa la serialización
pub const FUENTE_CANAL: u8 = 1;     // ticks que vienen del diseñador
#[allow(dead_code)]  // contrato del esquema; los usa la serialización
pub const FUENTE_HARDWARE: u8 = 2;  // GPS físico

/// Códigos de evento de UI (4.2, D2). Ids numéricos: el anillo no guarda
/// texto. Los que QML ya dispara se mapean aquí sin lógica nueva.
pub mod evento {
    // Ids del contrato de UI (TELEMETRIA-ESQUEMA.md); los dispara QML vía
    // nombres, el compilador no ve el uso desde fuera.
    #![allow(dead_code)]
    pub const AVISO_RADAR: u16 = 1;
    pub const AVISO_QUITA: u16 = 2;
    pub const INDICACION_CAMBIA: u16 = 3;
    pub const RECALCULO: u16 = 4;
    pub const DR_ENTRA: u16 = 5;
    pub const DR_SALE: u16 = 6;
}

/// Un registro por tick (o por cambio de UI declarado). Campos fijos:
/// enteros y flotantes de tamaño conocido, sin punteros ni heap. `sesion`
/// lleva los 4 hex de `session_id` como u32 (AD-18), no la cadena.
#[derive(Clone, Copy, Debug, PartialEq)]
#[repr(C)]
pub struct Registro {
    /// Monótono en ms desde el arranque del proceso (reloj de `reloj_ms`).
    pub t_ms: i64,
    /// Número de tick que lo generó (`entregados` del feed); -1 si no hay
    /// tick (registro de evento fuera de tick).
    pub n: i32,
    pub lat: f64,
    pub lon: f64,
    pub kmh: f32,
    pub acc: f32,
    pub has_fix: bool,
    pub fuente: u8,
    /// u32 con los 4 hex del `session_id` (AD-18).
    pub sesion: u32,
    /// Banderas de grupos reales (F_GPS, F_NAV, F_AVISO, F_MAPA, F_EVENTO).
    pub flags: u32,

    // ── Navegación (sólo reales con F_NAV) ─────────────────────────────────
    /// Paso activo de la guía (-1 si no hay).
    pub paso: i32,
    /// Distancia al paso siguiente (m); -1 desconocida.
    pub dist_paso_m: f32,
    /// Distancia restante al destino (m); -1 desconocida.
    pub restante_m: f32,
    /// ETA restante (s); -1 desconocida.
    pub eta_s: i32,
    /// Velocidad MOSTRADA por la navegación (km/h) — puede diferir de la
    /// emitida por el GPS: ésa es la comparación que interesa (FR-45).
    pub kmh_mostrada: f32,
    /// Id de la ruta activa (hash u32 del shape; 0 si no hay).
    pub ruta_id: u32,
    /// Indicaciones de la vía: rumbo real (grados, 0 = norte) del shape en
    /// el punto ajustado; -1 si no se puede leer.
    rumbo_via: f32,

    // ── Ajuste a ruta (sólo reales con F_NAV) ──────────────────────────────
    /// Posición MOSTRADA (ajustada a ruta si dentro de snapDistM): lat/lon.
    pub lat_mostrada: f64,
    pub lon_mostrada: f64,
    /// Distancia de la posición emitida a la ruta (m); -1 desconocida.
    pub dist_ruta_m: f32,
    /// Cuenta muerta activa y desde cuándo (ms monótonos; 0 si no hay).
    pub dr_desde_ms: i64,

    // ── Mapa (sólo reales con F_MAPA) ───────────────────────────────────────
    pub mapa_lat: f64,
    pub mapa_lon: f64,
    pub mapa_zoom: f32,
    /// Orientación del mapa (grados) e inclinación (pitch3d).
    pub mapa_bearing: f32,
    pub mapa_pitch: f32,

    // ── Evento de UI (sólo con F_EVENTO) ───────────────────────────────────
    /// Código del evento (módulo `evento`).
    pub evento: u16,
    /// Magnitud asociada al evento (distancia del radar, rumbo, …).
    pub magnitud: f32,
}

/// Anillo de registros: `VecDeque` con capacidad fija y descarte del viejo
/// con contador. El llenado nunca bloquea: es un push y, si no cupo, un pop
/// del frente más el contador.
#[derive(Debug)]
pub struct Anillo {
    registros: VecDeque<Registro>,
    descartados: u64,
    sesion: u32,
}

impl Default for Anillo {
    fn default() -> Self {
        Self::nueva(0)
    }
}

impl Anillo {
    /// Anillo nuevo para una sesión dada. `sesion`=0 significa «sin sesión
    /// anotada todavía» (el arranque de la app antes de iniciar sesión).
    pub fn nueva(sesion: u32) -> Self {
        Self {
            registros: VecDeque::with_capacity(CAPACIDAD),
            descartados: 0,
            sesion,
        }
    }

    /// Mete un registro. Si el anillo está lleno, descarta el más viejo e
    /// incrementa el contador — nunca espera, nunca falla.
    pub fn anotar(&mut self, r: Registro) {
        if self.registros.len() == CAPACIDAD {
            self.registros.pop_front();
            self.descartados += 1;
        }
        self.registros.push_back(r);
    }

    /// Registros vivos ahora mismo.
    pub fn len(&self) -> usize {
        self.registros.len()
    }

    #[allow(dead_code)]  // API del anillo; la usan consumidores externos
    pub fn is_empty(&self) -> bool {
        self.registros.is_empty()
    }

    /// Lotes descartados por llenura desde `iniciar_sesion` (o el arranque).
    pub fn descartados(&self) -> u64 {
        self.descartados
    }

    pub fn sesion(&self) -> u32 {
        self.sesion
    }

    /// Abre una sesión nueva: anillo vacío, contador a cero, sesión anotada.
    /// Lo que hubiera dentro queda descartado a propósito — las sesiones no se
    /// mezclan (AC 4.4; en la 4.1 es la garantía de que un `iniciar` no deja
    /// registros huérfanos de la sesión anterior).
    pub fn iniciar_sesion(&mut self, sesion: u32) {
        self.registros.clear();
        self.descartados = 0;
        self.sesion = sesion;
    }

    /// Drena hasta `max` registros (los más viejos primero), CONSUMIéndolos.
    /// `max` acota el lote: drenar(2) sobre 5 deja 3 dentro. Drenar(0) no
    /// consume nada. Es el único punto donde el anillo se toca para leer.
    pub fn drenar(&mut self, max: usize) -> Vec<Registro> {
        let n = max.min(self.registros.len());
        (0..n).map(|_| self.registros.pop_front().unwrap()).collect()
    }

    /// Vista sin consumo (para `estado` y pruebas): los más viejos primero.
    pub fn vista(&self) -> impl DoubleEndedIterator<Item = &Registro> {
        self.registros.iter()
    }

    /// Serialización del drenaje: SOLO aquí (AD-17). Cabecera de esquema
    /// (versión, sesión, build, aviso de sensibles) seguida del array de
    /// registros (D3/D5 de la 4.2). Formato plano, sin dependencias.
    pub fn a_json(lote: &[Registro]) -> String {
        let mut s = String::with_capacity(lote.len() * 320 + 256);
        s.push_str(&format!(
            "{{\"ver\":{},\"sesion\":\"{:08x}\",\"build\":\"{}\",\"sens\":[\"lat\",\"lon\"],\"n_reg\":{}", 
            VER,
            if lote.is_empty() { 0 } else { lote[0].sesion },
            BUILD,
            lote.len()
        ));
        // La cabecera NO se cierra aquí: el objeto termina al cerrar el array
        // de registros (`]}` al final), para que todo el drenaje sea un solo
        // documento JSON.
        s.push_str(",\"reg\":[");
        for (i, r) in lote.iter().enumerate() {
            if i > 0 {
                s.push(',');
            }
            s.push_str("{\"t\":");
            s.push_str(&r.t_ms.to_string());
            s.push_str(",\"n\":");
            s.push_str(&r.n.to_string());
            s.push_str(",\"lat\":");
            s.push_str(&r.lat.to_string());
            s.push_str(",\"lon\":");
            s.push_str(&r.lon.to_string());
            s.push_str(",\"kmh\":");
            s.push_str(&r.kmh.to_string());
            s.push_str(",\"acc\":");
            s.push_str(&r.acc.to_string());
            s.push_str(",\"fix\":");
            s.push_str(if r.has_fix { "true" } else { "false" });
            s.push_str(",\"fuente\":");
            s.push_str(&r.fuente.to_string());
            s.push_str(",\"sesion\":\"");
            s.push_str(&format!("{:08x}", r.sesion));
            s.push_str("\",\"flags\":");
            s.push_str(&r.flags.to_string());
            if r.flags & F_NAV != 0 {
                s.push_str(",\"paso\":");
                s.push_str(&r.paso.to_string());
                s.push_str(",\"dist_paso\":");
                s.push_str(&r.dist_paso_m.to_string());
                s.push_str(",\"restante\":");
                s.push_str(&r.restante_m.to_string());
                s.push_str(",\"eta\":");
                s.push_str(&r.eta_s.to_string());
                s.push_str(",\"kmh_mostrada\":");
                s.push_str(&r.kmh_mostrada.to_string());
                s.push_str(",\"ruta_id\":");
                s.push_str(&r.ruta_id.to_string());
                s.push_str(",\"rumbo_via\":");
                s.push_str(&r.rumbo_via.to_string());
                s.push_str(",\"lat_mostrada\":");
                s.push_str(&r.lat_mostrada.to_string());
                s.push_str(",\"lon_mostrada\":");
                s.push_str(&r.lon_mostrada.to_string());
                s.push_str(",\"dist_ruta\":");
                s.push_str(&r.dist_ruta_m.to_string());
                s.push_str(",\"dr_desde\":");
                s.push_str(&r.dr_desde_ms.to_string());
            }
            if r.flags & F_MAPA != 0 {
                s.push_str(",\"mapa_lat\":");
                s.push_str(&r.mapa_lat.to_string());
                s.push_str(",\"mapa_lon\":");
                s.push_str(&r.mapa_lon.to_string());
                s.push_str(",\"mapa_zoom\":");
                s.push_str(&r.mapa_zoom.to_string());
                s.push_str(",\"mapa_bearing\":");
                s.push_str(&r.mapa_bearing.to_string());
                s.push_str(",\"mapa_pitch\":");
                s.push_str(&r.mapa_pitch.to_string());
            }
            if r.flags & F_EVENTO != 0 {
                s.push_str(",\"evento\":");
                s.push_str(&r.evento.to_string());
                s.push_str(",\"magnitud\":");
                s.push_str(&r.magnitud.to_string());
            }
            s.push('}');
        }
        s.push_str("]}");
        s
    }
}

/// Puente 4.6: el `Registro` del anillo cumple el contrato de
/// `rd_core::incidentes::RegistroTel`, así la detección pura se corre sobre
/// registros ya drenados sin copiar ni serializar nada.
impl rd_core::incidentes::RegistroTel for Registro {
    fn n(&self) -> i32 { self.n }
    fn t_ms(&self) -> i64 { self.t_ms }
    fn lat(&self) -> f64 { self.lat }
    fn lon(&self) -> f64 { self.lon }
    fn has_fix(&self) -> bool { self.has_fix }
    fn acc(&self) -> f32 { self.acc }
    fn flags(&self) -> u32 { self.flags }
    fn lat_mostrada(&self) -> f64 { self.lat_mostrada }
    fn lon_mostrada(&self) -> f64 { self.lon_mostrada }
    fn evento(&self) -> u16 { self.evento }
}

/// Reloj monótono del proceso, el mismo que usa el feed (`sim_gps_feed.rs`).
fn reloj_ms() -> i64 {
    static BASE: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    BASE.get_or_init(std::time::Instant::now).elapsed().as_millis() as i64
}

/// Valores neutros de los grupos que no aplican: un campo neutro con su
/// bandera a 0 significa «no observado», y ésa es la diferencia con «0» real.
fn neutro() -> Registro {
    Registro {
        t_ms: 0,
        n: -1,
        lat: 0.0,
        lon: 0.0,
        kmh: 0.0,
        acc: 0.0,
        has_fix: false,
        fuente: 0,
        sesion: 0,
        flags: 0,
        paso: -1,
        dist_paso_m: -1.0,
        restante_m: -1.0,
        eta_s: -1,
        kmh_mostrada: -1.0,
        ruta_id: 0,
        rumbo_via: -1.0,
        lat_mostrada: 0.0,
        lon_mostrada: 0.0,
        dist_ruta_m: -1.0,
        dr_desde_ms: 0,
        mapa_lat: 0.0,
        mapa_lon: 0.0,
        mapa_zoom: -1.0,
        mapa_bearing: -1.0,
        mapa_pitch: -1.0,
        evento: 0,
        magnitud: 0.0,
    }
}

// ---------------------------------------------------------------------------
// Cáscara publicada a QML. Métodos: el anillo no tiene propiedades
// notificadoras porque NADIE lo lee por tick — se consulta al drenar o en
// `estado`, y eso lo hace el consumidor, no el camino del tick.
// ---------------------------------------------------------------------------
#[derive(QObject, Default)]
pub struct Telemetria {
    base: qt_base_class!(trait QObject),
    anillo: Anillo,
    /// Diagnóstico 4.x: cuántas veces ha ENTRADO en `anotar_pos`. Lo enseña
    /// `estado`: si sube pero `registros` no, el fallo está dentro del push;
    /// si no sube, el enganche de QML no dispara.
    intentos: u64,

    /// Un registro por tick con los grupos que QML pueda pasar. Lo llama
    /// Main.qml desde el handler de `position_changed` del feed (una llamada,
    /// cero lógica). `t_ms` se sella aquí con el reloj monótono del proceso:
    /// QML no aporta relojes. Los grupos `nav_*`/`mapa_*` llegan DESACTIVADOS
    /// (banderas a 0) salvo que QML pase `con_nav`/`con_mapa` en 1, y sólo
    /// entonces se rellenan con los valores dados: si la navegación no está
    /// activa, no se inventa un paso 0.
    pub anotar_pos: qt_method!(fn anotar_pos(
        &mut self,
        lat: f64,
        lon: f64,
        kmh: f32,
        acc: f32,
        has_fix: bool,
        n: i32,
        fuente: u8,
        // Grupos opcionales (D2): 0 = ausente. Los valores de navegación se
        // pasan SIEMPRE; sólo se guardan si `con_nav` es 1.
        con_nav: u8,
        paso: i32,
        dist_paso_m: f32,
        restante_m: f32,
        eta_s: i32,
        kmh_mostrada: f32,
        ruta_id: u32,
        rumbo_via: f32,
        lat_mostrada: f64,
        lon_mostrada: f64,
        dist_ruta_m: f32,
        dr_desde_ms: i64,
        con_mapa: u8,
        mapa_lat: f64,
        mapa_lon: f64,
        mapa_zoom: f32,
        mapa_bearing: f32,
        mapa_pitch: f32,
    ) {
        self.intentos += 1;
        let mut r = neutro();
        r.t_ms = reloj_ms();
        r.n = n;
        r.lat = lat;
        r.lon = lon;
        r.kmh = kmh;
        r.acc = acc;
        r.has_fix = has_fix;
        r.fuente = fuente;
        r.sesion = self.anillo.sesion();
        r.flags = F_GPS;
        if con_nav == 1 {
            r.flags |= F_NAV;
            r.paso = paso;
            r.dist_paso_m = dist_paso_m;
            r.restante_m = restante_m;
            r.eta_s = eta_s;
            r.kmh_mostrada = kmh_mostrada;
            r.ruta_id = ruta_id;
            r.rumbo_via = rumbo_via;
            r.lat_mostrada = lat_mostrada;
            r.lon_mostrada = lon_mostrada;
            r.dist_ruta_m = dist_ruta_m;
            r.dr_desde_ms = dr_desde_ms;
        }
        if con_mapa == 1 {
            r.flags |= F_MAPA;
            r.mapa_lat = mapa_lat;
            r.mapa_lon = mapa_lon;
            r.mapa_zoom = mapa_zoom;
            r.mapa_bearing = mapa_bearing;
            r.mapa_pitch = mapa_pitch;
        }
        self.anillo.anotar(r);
    }),

    /// Cambio de UI fuera de tick (D2): aparece un aviso, cambia la
    /// indicación, entra o sale la cuenta muerta. Lleva `n = -1` y su
    /// instante; la magnitud es lo que cuantifica el cambio (distancia del
    /// radar, rumbo nuevo…). `codigo` usa los ids del módulo `evento`.
    pub anotar_evento: qt_method!(fn anotar_evento(
        &mut self,
        codigo: u16,
        magnitud: f32,
        lat: f64,
        lon: f64,
    ) {
        let mut r = neutro();
        r.t_ms = reloj_ms();
        r.n = -1;
        r.lat = lat;
        r.lon = lon;
        r.sesion = self.anillo.sesion();
        r.flags = F_GPS | F_EVENTO;
        r.evento = codigo;
        r.magnitud = magnitud;
        self.anillo.anotar(r);
    }),

    /// Anota la sesión en curso (AD-18) y vacía el anillo: las sesiones no se
    /// mezclan. `sesion` es el u32 con los 4 hex del `session_id`.
    pub iniciar_sesion: qt_method!(fn iniciar_sesion(&mut self, sesion: u32) {
        self.anillo.iniciar_sesion(sesion);
    }),

    /// Drena hasta `max` registros como JSON. Único punto de serialización;
    /// lotes o demanda, nunca al recoger (AD-17). La 4.3 lo llamará el flujo
    /// en vivo; en la 4.1/4.2 lo prueba el guion.
    // `QString`, no `String`: qmetaobject de este Qt 5 sólo conoce los tipos
    // de Qt como retorno de `qt_method` (la convención del repo: `tracks_json`,
    // `estado_json`, `estado` del feed). Con `String` el método ni se
    // registraba: «Unknown method return type: String» en el banco.
    pub drenar: qt_method!(fn drenar(&mut self, max: i32) -> QString {
        let lote = self.anillo.drenar(max.max(0) as usize);
        Anillo::a_json(&lote).into()
    }),

    /// 4.4: lista los expedientes de Telemetría del directorio dado
    /// (`ficheros_sim/`): `["telemetria-….jsonl",…]` con su tamaño. Es la
    /// fuente del `tel_exp listar`: el registro (3.5) dice QUÉ sesiones hubo;
    /// esto dice QUÉ expedientes hay en disco (sobreviven a reiniciar).
    pub expedientes_json: qt_method!(fn expedientes_json(&self, dir: QString) -> QString {
        let mut nombres: Vec<String> = Vec::new();
        if let Ok(rd) = std::fs::read_dir(dir.to_string()) {
            for entrada in rd.flatten() {
                let nombre = entrada.file_name().to_string_lossy().into_owned();
                if nombre.starts_with("telemetria-") && nombre.ends_with(".jsonl") {
                    let tam = entrada.metadata().map(|m| m.len()).unwrap_or(0);
                    nombres.push(format!("{nombre}:{tam}"));
                }
            }
        }
        nombres.sort();
        QString::from(format!("[\"{}\"]", nombres.join("\",\"")))
    }),

    /// 4.4: borra un expediente por nombre (AC 4.4: borrar sesiones es posible
    /// desde la propia herramienta). Sólo `telemetria-*.jsonl` dentro del
    /// directorio dado — nunca cualquier ruta (la validación fuerte vive en
    /// QML, que pasa el nombre ya comprobado; aquí se rechaza cualquier cosa
    /// con barra o `..`).
    pub borrar_expediente: qt_method!(fn borrar_expediente(&self, dir: QString, nombre: QString) -> QString {
        let n = nombre.to_string();
        if n.contains('/') || n.contains("..") || !n.starts_with("telemetria-") || !n.ends_with(".jsonl") {
            return QString::from("nombre no válido");
        }
        let ruta = std::path::Path::new(&dir.to_string()).join(&n);
        match std::fs::remove_file(&ruta) {
            Ok(()) => QString::from("borrado"),
            Err(e) => QString::from(format!("no se pudo borrar: {e}")),
        }
    }),

    /// 4.6 (FR-38): detección de incidentes sobre lo que hay en el anillo
    /// SIN consumirlo (vista, no drenaje): separación mostrada↔emitida
    /// sostenida, radar esperado ausente y reactividad anómala tras recuperar
    /// el fix. `radares` es JSON `[[lat,lon],…]` (los del trayecto del
    /// Fichero, que pasa QML). Devuelve JSON
    /// `[{tipo,tick,t_ms,magnitud,lat,lon},…]`; con detección apagada la
    /// llamada ni existe (la bandera la pone QML, no el anillo).
    pub incidentes_json: qt_method!(fn incidentes_json(&self, radares: QString) -> QString {
        use rd_core::incidentes::{detectar, Umbrales};
        let rs: Vec<Registro> = self.anillo.vista().copied().collect();
        // Parseo plano de `[[lat,lon],…]` sin serde_json (el crate del
        // teléfono no lo trae y no se añade una dependencia por esto): los
        // pares se separan por comas y cada uno por espacios.
        let texto = radares.to_string();
        let limpio = texto.trim_start_matches('[').trim_end_matches(']');
        let mut radares_ref: Vec<(f64, f64)> = Vec::new();
        for par in limpio.split("],[") {
            let mut campos = par.split([',', ' ', '[', ']']).filter(|s| !s.is_empty());
            if let (Some(a), Some(b)) = (campos.next(), campos.next()) {
                if let (Ok(lat), Ok(lon)) = (a.parse::<f64>(), b.parse::<f64>()) {
                    radares_ref.push((lat, lon));
                }
            }
        }
        let v = detectar(&rs, &radares_ref, &Umbrales::default());
        let partes: Vec<String> = v.iter().map(|i| format!(
            "{{\"tipo\":{},\"tick\":{},\"t\":{},\"mag\":{:.1},\"lat\":{:.6},\"lon\":{:.6}}}",
            i.tipo, i.tick, i.t_ms, i.magnitud, i.lat, i.lon)).collect();
        QString::from(format!("[{}]", partes.join(",")))
    }),

    /// 4.5 (FR-45): compone el informe alineado por tick sobre lo que hay en
    /// el anillo SIN consumirlo. Fuera del camino del tick: lo llama el
    /// comando `informe` de Debug o el diseñador al acaba la sesión. La
    /// comparación contra una Traza real llega con la referencia (el
    /// `report_req` del diseñador la adjunta); por ahora el informe lleva lo
    /// que la sesión dice de sí misma.
    pub informe_json: qt_method!(fn informe_json(&self) -> QString {
        use rd_core::informe::{a_json, componer, UmbralesInforme};
        let rs: Vec<Registro> = self.anillo.vista().copied().collect();
        let (filas, difs) = componer(&rs, &UmbralesInforme::default());
        let sesion = format!("{:08x}", self.anillo.sesion());
        QString::from(a_json(&sesion, BUILD, &filas, &difs))
    }),

    /// 4.5 (FR-45): informe contrastado contra una Traza real (GPX con
    /// `<trkpt>`). Lee los puntos de la referencia con quick-xml (la misma
    /// dependencia del lector del Reproductor), compone el informe y añade
    /// las diferencias «esto no pasó con el GPS real». Devuelve el JSON o un
    /// error en español.
    pub informe_referencia: qt_method!(fn informe_referencia(&self, ruta: QString) -> QString {
        use rd_core::informe::{a_json, componer, contra_referencia, UmbralesInforme};
        use std::io::Read;
        let mut texto = String::new();
        if std::fs::File::open(ruta.to_string())
            .and_then(|mut f| f.read_to_string(&mut texto))
            .is_err()
        {
            return QString::from(format!("no se pudo leer la referencia: {}", ruta));
        }
        // Extracción plana de `<trkpt lat="…" lon="…">`: la referencia es una
        // traza grabada, no un Fichero del contrato — no hace falta el lector
        // completo del Reproductor.
        let mut referencia: Vec<(f64, f64)> = Vec::new();
        let mut resto = texto.as_str();
        while let Some(pos) = resto.find("<trkpt") {
            resto = &resto[pos + 7..];
            let lat = resto.find("lat=\"").and_then(|i| {
                let s = &resto[i + 6..];
                let j = s.find('\"')?;
                s[..j].parse::<f64>().ok()
            });
            let lon = resto.find("lon=\"").and_then(|i| {
                let s = &resto[i + 6..];
                let j = s.find('\"')?;
                s[..j].parse::<f64>().ok()
            });
            if let (Some(a), Some(b)) = (lat, lon) {
                referencia.push((a, b));
            }
        }
        if referencia.is_empty() {
            return QString::from("la referencia no trae ningún trkpt");
        }
        let rs: Vec<Registro> = self.anillo.vista().copied().collect();
        let (filas, mut difs) = componer(&rs, &UmbralesInforme::default());
        difs.extend(contra_referencia(&filas, &referencia, &UmbralesInforme::default()));
        let sesion = format!("{:08x}", self.anillo.sesion());
        QString::from(a_json(&sesion, BUILD, &filas, &difs))
    }),

    /// 4.4: vuelca un lote DRENADO a un fichero de expediente (append, una
    /// línea JSON por lote). La serialización ya ocurrió en `drenar`; aquí
    /// sólo se escribe lo que salió del anillo (AD-17). Devuelve "" o el
    /// motivo en español. El llamante (QML) pasa el `session_id` en la ruta:
    /// el expediente se llama `<session_id>.jsonl` y vive en `ficheros_sim/`.
    pub volcar_json: qt_method!(fn volcar_json(&mut self, ruta: QString, json: QString) -> QString {
        use std::io::Write;
        let ruta_str = ruta.to_string();
        let p = std::path::Path::new(ruta_str.as_str());
        if let Some(dir) = p.parent() {
            if let Err(e) = std::fs::create_dir_all(dir) {
                return QString::from(format!("no se pudo crear {}: {e}", dir.display()));
            }
        }
        match std::fs::OpenOptions::new().create(true).append(true).open(p) {
            Ok(mut f) => {
                if writeln!(f, "{json}").is_err() {
                    return QString::from("no se pudo escribir el expediente");
                }
                QString::from("")
            }
            Err(e) => QString::from(format!("no se pudo abrir {}: {e}", p.display())),
        }
    }),

    /// Estado corriente para el plano de control: `{ver, activa, registros,
    /// descartados, capacidad, sesion}`. `activa` es siempre true dentro del
    /// objeto — la puerta AD-19 se verifica por la EXISTENCIA del objeto, no
    /// por una bandera suya.
    pub estado: qt_method!(fn estado(&self) -> QString {
        format!(
            "{{\"ver\":{},\"activa\":true,\"registros\":{},\"descartados\":{},\"capacidad\":{},\"sesion\":\"{:08x}\",\"intentos\":{}}}",
            VER,
            self.anillo.len(),
            self.anillo.descartados(),
            CAPACIDAD,
            self.anillo.sesion(),
            self.intentos
        ).into()
    }),
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reg(n: i32) -> Registro {
        let mut r = neutro();
        r.t_ms = n as i64;
        r.n = n;
        r.lat = 40.0 + n as f64 / 1e5;
        r.lon = -3.0;
        r.kmh = 30.0;
        r.acc = 5.0;
        r.has_fix = true;
        r.fuente = FUENTE_FEED;
        r.sesion = 0x0badc0de;
        r.flags = F_GPS;
        r
    }

    /// El struct de registro cabe en su tamaño declarado: campos fijos sin
    /// crecimiento silencioso (AC: «structs fijos»). 4.2 lo amplió a 256 B.
    #[test]
    fn el_registro_cabe_en_su_tamanio_declarado() {
        assert!(
            std::mem::size_of::<Registro>() <= TAM_MAX_B,
            "Registro mid {} B, el techo declarado son {}",
            std::mem::size_of::<Registro>(),
            TAM_MAX_B
        );
    }

    /// Llenar el doble de la capacidad descarta exactamente la capacidad de
    /// los más viejos, con contador exacto, y conserva los últimos en orden.
    #[test]
    fn llenura_descarta_lo_viejo_con_contador_exacto() {
        let mut a = Anillo::nueva(1);
        for i in 0..(CAPACIDAD as i32 * 2) {
            a.anotar(reg(i));
        }
        assert_eq!(a.len(), CAPACIDAD);
        assert_eq!(a.descartados(), CAPACIDAD as u64);
        // Los vivos son los últimos CAPACIDAD ticks, en orden.
        let vivos: Vec<i32> = a.vista().map(|r| r.n).collect();
        assert_eq!(vivos.first(), Some(&(CAPACIDAD as i32)));
        assert_eq!(vivos.last(), Some(&(CAPACIDAD as i32 * 2 - 1)));
    }

    /// El llenado con el anillo lleno no bloquea ni pierde el orden: el
    /// registro nuevo entra SIEMPRE, viejos fuera.
    #[test]
    fn un_registro_nuevo_entra_aunque_el_anillo_este_lleno() {
        let mut a = Anillo::nueva(1);
        for i in 0..CAPACIDAD {
            a.anotar(reg(i as i32));
        }
        a.anotar(reg(9999));
        assert_eq!(a.vista().next_back().unwrap().n, 9999);
        assert_eq!(a.descartados(), 1);
    }

    /// `drenar(max)` acota el lote y consume sólo lo drenado.
    #[test]
    fn drenar_acota_el_lote_y_no_consume_el_anillo_entero() {
        let mut a = Anillo::nueva(1);
        for i in 0..5 {
            a.anotar(reg(i));
        }
        let lote = a.drenar(2);
        assert_eq!(lote.len(), 2);
        assert_eq!(lote[0].n, 0);
        assert_eq!(lote[1].n, 1);
        assert_eq!(a.len(), 3);
        // Drenar más de lo que hay devuelve lo que hay y deja el anillo vacío.
        let resto = a.drenar(100);
        assert_eq!(resto.len(), 3);
        assert!(a.is_empty());
        // Drenar cero no consume.
        a.anotar(reg(7));
        assert!(a.drenar(0).is_empty());
        assert_eq!(a.len(), 1);
    }

    /// Dos sesiones no se mezclan: `iniciar_sesion` vacía y re-anota.
    #[test]
    fn las_sesiones_no_se_mezclan() {
        let mut a = Anillo::nueva(0x11111111);
        a.anotar(reg(1));
        a.anotar(reg(2));
        a.iniciar_sesion(0x22222222);
        assert!(a.is_empty());
        assert_eq!(a.descartados(), 0);
        assert_eq!(a.sesion(), 0x22222222);
        // El registro que entra después lleva la sesión vigente: en la cáscara
        // QML lo sella `anotar_pos` con `anillo.sesion()`; aquí se simula
        // igual (el anillo guarda lo que se le entrega, no lo re-anota).
        let mut r3 = reg(3);
        r3.sesion = 0x22222222;
        a.anotar(r3);
        assert_eq!(a.vista().next().unwrap().sesion, 0x22222222);
        let j = Anillo::a_json(&[r3]);
        assert!(j.contains("\"sesion\":\"22222222\""), "el JSON lleva la sesión: {j}");
    }

    /// El JSON del drenaje abre con la cabecera de esquema (4.2, D3/D5):
    /// versión, sesión, build y los sensibles marcados.
    #[test]
    fn el_drenaje_lleva_cabecera_de_esquema() {
        let lote = vec![reg(0)];
        let j = Anillo::a_json(&lote);
        assert!(j.starts_with("{\"ver\":1,"), "cabecera al principio: {j}");
        assert!(j.contains("\"build\":\""), "la build viaja en la cabecera");
        assert!(j.contains("\"sens\":[\"lat\",\"lon\"]"), "los sensibles marcados");
        assert!(j.contains("\"n_reg\":1"));
        for clave in ["\"t\":", "\"n\":", "\"lat\":", "\"lon\":", "\"kmh\":",
                      "\"acc\":", "\"fix\":", "\"fuente\":", "\"flags\":"] {
            assert!(j.contains(clave), "falta la clave {clave} en {j}");
        }
        assert_eq!(Anillo::a_json(&[]),
                   "{\"ver\":1,\"sesion\":\"00000000\",\"build\":\""
                   .to_owned() + BUILD + "\",\"sens\":[\"lat\",\"lon\"],\"n_reg\":0,\"reg\":[]}");
    }

    /// Sin banderas de grupo, el JSON NO inventa navegación ni mapa: los
    /// campos neutros (paso -1, eta -1…) no aparecen — «no observado» y
    /// «0» no se confunden (D1).
    #[test]
    fn los_grupos_ausentes_no_aparecen_en_el_json() {
        let j = Anillo::a_json(&[reg(0)]);
        assert!(!j.contains("\"paso\":"), "sin F_NAV no se cuelan campos de navegación: {j}");
        assert!(!j.contains("\"mapa_zoom\":"), "sin F_MAPA no se cuelca mapa");
        assert!(!j.contains("\"evento\":"), "sin F_EVENTO no se cuelan eventos");
    }

    /// Con las banderas puestas, cada grupo sale completo con sus claves.
    #[test]
    fn los_grupos_presentes_salen_completos() {
        let mut r = reg(1);
        r.flags |= F_NAV | F_MAPA;
        r.paso = 3;
        r.eta_s = 120;
        r.kmh_mostrada = 31.5;
        r.mapa_zoom = 15.0;
        let j = Anillo::a_json(&[r]);
        for clave in ["\"paso\":3", "\"eta\":120", "\"kmh_mostrada\":31.5",
                      "\"mapa_zoom\":15", "\"dist_ruta\":", "\"dr_desde\":"] {
            assert!(j.contains(clave), "falta {clave} en {j}");
        }
        let mut e = reg(2);
        e.flags |= F_EVENTO;
        e.evento = evento::AVISO_RADAR;
        e.magnitud = 400.0;
        let je = Anillo::a_json(&[e]);
        assert!(je.contains("\"evento\":1"), "el aviso de radar sale: {je}");
        assert!(je.contains("\"magnitud\":400"));
    }

    /// El evento fuera de tick lleva `n = -1`: el registro referencia el
    /// instante, no un tick que no hubo (AC 4.2).
    #[test]
    fn el_evento_de_ui_no_espera_tick() {
        let mut e = neutro();
        e.t_ms = 1234;
        e.n = -1;
        e.sesion = 7;
        e.flags = F_GPS | F_EVENTO;
        e.evento = evento::INDICACION_CAMBIA;
        let a = Anillo::a_json(&[e]);
        assert!(a.contains("\"n\":-1"), "el evento sin tick lleva n=-1: {a}");
    }

    // La cáscara QML (`Telemetria::default()`) NO se prueba aquí: construir un
    // QObject fuera del motor Qt y llamar a sus métodos es terreno de UB (lo
    // intenté y terminó en stack smashing). La cáscara sólo delega en el
    // anillo, y el anillo se prueba entero arriba; la existencia de la puerta
    // AD-19 se verifica en pantalla (Loader activo ⇄ objeto creado).
}
