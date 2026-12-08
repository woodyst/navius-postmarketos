//! Telemetría pasiva (historia 4.1, AD-17).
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
//! El anillo es una estructura de datos pura (`Anillo`), testeable sin Qt;
//! `Telemetria` es sólo su cáscara publicada a QML.

use qmetaobject::*;
use std::collections::VecDeque;

/// Capacidad del anillo en registros. A ~120 B por registro (ver `TAM_MAX_B`)
/// son ~500 kB por sesión: cabe de sobra en la RAM del epo2 y, aun así, es
/// acotado — un productor desbocado sólo puede descartar registros viejos.
pub const CAPACIDAD: usize = 4096;

/// Techo declarado del tamaño del registro. La prueba lo verifica con
/// `size_of`: si alguien añade un campo que lo haga crecer, el test falla y
/// obliga a decidir (el AC pide structs fijos SIN crecimiento silencioso).
pub const TAM_MAX_B: usize = 128;

/// Origen del registro. Bandera, no cadena: el anillo no almacena texto.
pub const FUENTE_FEED: u8 = 0;      // SimGpsFeed (fichero reproduciendo)
pub const FUENTE_CANAL: u8 = 1;     // ticks que vienen del diseñador
pub const FUENTE_HARDWARE: u8 = 2;  // GPS físico

/// Un registro por tick. Campos fijos: enteros y flotantes de tamaño conocido,
/// sin punteros ni heap. `sesion` lleva los 4 hex de `session_id` como u32
/// (AD-18), no la cadena: el anillo no guarda texto.
#[derive(Clone, Copy, Debug, PartialEq)]
#[repr(C)]
pub struct Registro {
    /// Monótono en ms desde el arranque del proceso (reloj de `reloj_ms`).
    pub t_ms: i64,
    /// Número de tick que lo generó (`entregados` del feed).
    pub n: i32,
    pub lat: f64,
    pub lon: f64,
    pub kmh: f32,
    pub acc: f32,
    pub has_fix: bool,
    pub fuente: u8,
    /// u32 con los 4 hex del `session_id` (AD-18).
    pub sesion: u32,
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

    /// Serialización del drenaje: SOLO aquí (AD-17). Formato plano, sin
    /// dependencias: un array JSON de objetos con los campos del registro.
    pub fn a_json(lote: &[Registro]) -> String {
        let mut s = String::with_capacity(lote.len() * 160);
        s.push('[');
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
            s.push_str("\"}");
        }
        s.push(']');
        s
    }
}

/// Reloj monótono del proceso, el mismo que usa el feed (`sim_gps_feed.rs`).
fn reloj_ms() -> i64 {
    static BASE: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    BASE.get_or_init(std::time::Instant::now).elapsed().as_millis() as i64
}

// ---------------------------------------------------------------------------
// Cáscara publicada a QML. Tres métodos y nada más: el anillo no tiene
// propiedades notificadoras porque NADIE lo lee por tick — se consulta al
// drenar o en `estado`, y eso lo hace el consumidor, no el camino del tick.
// ---------------------------------------------------------------------------
#[derive(QObject, Default)]
pub struct Telemetria {
    base: qt_base_class!(trait QObject),
    anillo: Anillo,

    /// Un registro por tick. Lo llama Main.qml desde el handler de
    /// `position_changed` del feed (una llamada, cero lógica). `t_ms` se sella
    /// aquí con el reloj monótono del proceso: QML no aporta relojes.
    pub anotar_pos: qt_method!(fn anotar_pos(
        &mut self,
        lat: f64,
        lon: f64,
        kmh: f32,
        acc: f32,
        has_fix: bool,
        n: i32,
        fuente: u8,
    ) {
        self.anillo.anotar(Registro {
            t_ms: reloj_ms(),
            n,
            lat,
            lon,
            kmh,
            acc,
            has_fix,
            fuente,
            sesion: self.anillo.sesion(),
        });
    }),

    /// Anota la sesión en curso (AD-18) y vacía el anillo: las sesiones no se
    /// mezclan. `sesion` es el u32 con los 4 hex del `session_id`.
    pub iniciar_sesion: qt_method!(fn iniciar_sesion(&mut self, sesion: u32) {
        self.anillo.iniciar_sesion(sesion);
    }),

    /// Drena hasta `max` registros como JSON. Único punto de serialización;
    /// lotes o demanda, nunca al recoger (AD-17). La 4.3 lo llamará el flujo
    /// en vivo; en la 4.1 lo prueba el guion.
    pub drenar: qt_method!(fn drenar(&mut self, max: i32) -> String {
        let lote = self.anillo.drenar(max.max(0) as usize);
        Anillo::a_json(&lote)
    }),

    /// Estado corriente para el plano de control: `{activa, registros,
    /// descartados, capacidad, sesion}`. `activa` es siempre true dentro del
    /// objeto — la puerta AD-19 se verifica por la EXISTENCIA del objeto, no
    /// por una bandera suya.
    pub estado: qt_method!(fn estado(&self) -> String {
        format!(
            "{{\"activa\":true,\"registros\":{},\"descartados\":{},\"capacidad\":{},\"sesion\":\"{:08x}\"}}",
            self.anillo.len(),
            self.anillo.descartados(),
            CAPACIDAD,
            self.anillo.sesion()
        )
    }),
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reg(n: i32) -> Registro {
        Registro {
            t_ms: n as i64,
            n,
            lat: 40.0 + n as f64 / 1e5,
            lon: -3.0,
            kmh: 30.0,
            acc: 5.0,
            has_fix: true,
            fuente: FUENTE_FEED,
            sesion: 0x0badc0de,
        }
    }

    /// El struct de registro cabe en su tamaño declarado: campos fijos sin
    /// crecimiento silencioso (AC: «structs fijos»).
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
    fn un_registro_nuevo_entra_aunque_el_anillo_esté_lleno() {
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

    /// El JSON del drenaje es plano y válido: se puede contar sus objetos y
    /// cada campo declarado está (sin parser externo: conteo de llaves y
    /// presencia de claves).
    #[test]
    fn el_drenaje_serializa_solo_ahi() {
        let mut a = Anillo::nueva(0xdeadbeef);
        for i in 0..3 {
            a.anotar(reg(i));
        }
        let lote = a.drenar(2);
        let j = Anillo::a_json(&lote);
        assert_eq!(j.matches("{\"t\":").count(), 2);
        for clave in ["\"t\":", "\"n\":", "\"lat\":", "\"lon\":", "\"kmh\":",
                      "\"acc\":", "\"fix\":", "\"fuente\":", "\"sesion\":"] {
            assert!(j.contains(clave), "falta la clave {clave} en {j}");
        }
        // Lo drenado sale del anillo: lo que queda no se serializa dos veces.
        assert_eq!(a.len(), 1);
        let json_vacio = Anillo::a_json(&[]);
        assert_eq!(json_vacio, "[]");
    }

    // La cáscara QML (`Telemetria::default()`) NO se prueba aquí: construir un
    // QObject fuera del motor Qt y llamar a sus métodos es terreno de UB (lo
    // intenté y terminó en stack smashing). La cáscara sólo delega en el
    // anillo, y el anillo se prueba entero arriba; la existencia de la puerta
    // AD-19 se verifica en pantalla (Loader activo ⇄ objeto creado).
}
