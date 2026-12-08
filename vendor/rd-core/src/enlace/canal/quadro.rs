//! Cuadro del canal (CONTRATO-CANAL §3, congelado): campos
//! `magic "NV"(2) | version_canal u8 | tipo u8 | canal u16 | secuencia u32 |
//! longitud u32`, todo big-endian. Nota (spec 2.3 D11): la suma de los campos
//! del contrato son **14 bytes**, no los 12 que dice su prosa; se respetan los
//! campos y el orden congelados, y se anota la corrección en el contrato.
//! `longitud ≤ 65536`. En 2.3 solo circuló `ctl`; 2.4 estrenó los canales de
//! datos con el mismo cuadro y 2.5 el primer tipo que viaja por uno de ellos
//! (`Tick`, tipo 14, sólo por `Canal::Tick`): el registro está cerrado **por
//! canal** y cada tipo sabe por dónde le toca (`TipoCtl::canal_exigido`).

use serde::{Deserialize, Serialize};

/// Tope de payload del contrato (§3). Un cuadro más largo es error de
/// protocolo y corta la conexión: quien anuncia 4 GB no habla este idioma.
pub const MAX_CARGA: u32 = 65_536;
pub const MAGIC: [u8; 2] = *b"NV";
/// Versión del cuadro (el byte `version_canal`); coincide con la cadena
/// `"1.0"` que declara `hello`.
pub const VERSION_CUADRO: u8 = 1;
/// Tamaño de la cabecera: 2+1+1+2+4+4.
pub const CABECERA_LEN: usize = 14;

/// Máximo de bytes sin absorber por conexión. Sin esto, un extremo que manda
/// cuadros *incompletos* a propósito (anuncia 65536 y no manda el resto) hace
/// crecer el búfer sin límite. Un cuadro entero cabe de sobra en 1 MiB.
pub const MAX_BUFER: usize = 1 << 20;

/// Cuadros que se absorben de una sola vez. Es un tope de trabajo por evento
/// de datos, no del protocolo: lo que queda en el búfer se procesa con lo que
/// llegue después. Sirve para que un chorro de cuadros diminutos no ocupe el
/// hilo de la interfaz ni amplifique la salida sin cota.
pub const CUADROS_POR_EVENTO: usize = 128;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[repr(u16)]
pub enum Canal {
    Tick = 0,
    Ctl = 1,
    Tel = 2,
    File = 3,
    Mirror = 4,
}

/// Cuántos canales hay en el registro (§3). Las colas de emisión se indexan
/// por canal, así que este número y los índices de abajo son contrato interno.
pub const N_CANALES: usize = 5;

impl Canal {
    fn desde_u16(v: u16) -> Option<Self> {
        Some(match v {
            0 => Canal::Tick,
            1 => Canal::Ctl,
            2 => Canal::Tel,
            3 => Canal::File,
            4 => Canal::Mirror,
            _ => return None,
        })
    }

    /// Índice denso 0..N_CANALES para tablas (colas, métricas). No es el
    /// número del cable, que es `self as u16`.
    pub fn indice(self) -> usize {
        match self {
            Canal::Tick => 0,
            Canal::Ctl => 1,
            Canal::Tel => 2,
            Canal::File => 3,
            Canal::Mirror => 4,
        }
    }

    pub fn de_indice(i: usize) -> Canal {
        debug_assert!(i < N_CANALES, "índice de canal fuera del registro");
        match i {
            0 => Canal::Tick,
            1 => Canal::Ctl,
            2 => Canal::Tel,
            3 => Canal::File,
            _ => Canal::Mirror,
        }
    }

    /// Nombre del canal para la pantalla y los JSON de estado.
    pub fn nombre(self) -> &'static str {
        match self {
            Canal::Tick => "tick",
            Canal::Ctl => "ctl",
            Canal::Tel => "tel",
            Canal::File => "file",
            Canal::Mirror => "mirror",
        }
    }

    /// Orden de emisión del contrato §3 (mayor→menor prioridad): `tick > ctl >
    /// tel > file > mirror`. Es LA regla de hierro: `tick` y `ctl` no esperan
    /// nunca detrás de payload.
    pub const ORDEN_EMISION: [Canal; N_CANALES] = [
        Canal::Tick,
        Canal::Ctl,
        Canal::Tel,
        Canal::File,
        Canal::Mirror,
    ];
}

/// Tipos del registro del canal, congelado: 1..10 vienen de 2.3 y su
/// significado no cambia nunca (spec 2.4: el registro es acumulativo).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[repr(u8)]
pub enum TipoCtl {
    Hello = 1,
    PairBegin = 2,
    PairOk = 3,
    PairRechazado = 4,
    AuthChallenge = 5,
    AuthResponde = 6,
    SessionEnd = 7,
    Error = 8,
    EstadoReq = 9,
    Estado = 10,
    /// 2.4 (AD-6): `clock_probe {t1}`. Lo manda quien quiere medir.
    SondaReloj = 11,
    /// 2.4 (AD-6): `clock_reply {t1,t2,t3}`.
    RespuestaReloj = 12,
    /// 2.4: cuadro de relleno del banco de carga. **No es contenido de
    /// sesión**: existe solo con la puerta de Debug abierta y lo reconoce el
    /// receptor para no tomarlo por un mensaje del protocolo.
    Relleno = 13,
    /// 2.5 (D1): tick de streaming. **Sólo por `Canal::Tick`** — es el único
    /// tipo de datos del registro, y el canal de control no lo lleva nunca.
    Tick = 14,
    /// 2.5 (D1): `session_progress`, del teléfono al diseñador. **Sólo por
    /// `ctl`**: es estado de la sesión, no contenido que se entregue.
    ProgresoSesion = 15,
    /// 2.5: `emision_fin`, del diseñador al teléfono. El registro no tiene forma
    /// de que el receptor sepa que ya no quedan ticks, y sin aviso se queda
    /// contando, informando cada segundo y con el temporizador de 10 ms despierto
    /// sobre un enlace mudo. **Sólo por `ctl`**.
    EmitioFin = 16,
    /// 2.6: orden de reproducción (`pause`/`resume`/`speed`/`seek`/`stop`).
    /// Sólo por `ctl` (es una orden sobre la sesión, no contenido entregable): su
    /// prioridad por encima de `tick` es lo que permite aplicarla antes del
    /// siguiente tick, adelantándose a lo que ya iba en vuelo.
    Reproduccion = 17,
    /// 3.2 (D4): metadatos del push de un Fichero (nombre, tamaño, sha256 y
    /// versión declarada). Por `ctl`: no es contenido, es una declaración.
    FilePush = 18,
    /// 3.2 (D4): trozo de un Fichero por offset. **El único tipo por `file`**:
    /// es el contenido que reanuda por offset y que por eso va por la cola
    /// descartable, sin bloquear `tick` ni `ctl`.
    FileTrozo = 19,
    /// 3.2 (D2): acuse del teléfono con `estado` y `desde` — dos acuses
    /// alrededor del sha256 (`aceptando` antes de los bytes, `listo` o
    /// `rechazado` después). Por `ctl`: es estado de la transferencia.
    FileReady = 20,
    /// 3.2 (D3): decisión del panel del teléfono. Por `ctl`; el panel que la
    /// produce es la 3.2b.
    PanelDecision = 21,
    /// 3.2 (D1): arranque de una sesión local. Por `ctl`; estrena
    /// `modo:"local"` (`"stream"` ⇒ `control_rechazado`).
    SessionStart = 22,
    /// 4.3: lote de Telemetría (drenaje del anillo, ~250 ms). **El único
    /// tipo por `Canal::Tel`**: contenido entregable, va por la cola
    /// descartable de 4 MB con su señal `tel_dropped`.
    TelLote = 23,
    /// 4.3: orden de Telemetría del diseñador (`suspend`/`resume`). Por `ctl`:
    /// es una orden sobre la sesión; cortar el flujo NO detiene la grabación
    /// local (FR-29/FR-33).
    TelOrden = 24,
    /// 4.3: petición de instantánea del diseñador. Por `ctl`.
    SnapshotReq = 25,
    /// 4.3: instantánea del estado corriente (no el último del flujo) con los
    /// elementos accionables (FR-32). Por `ctl`.
    Snapshot = 26,
}

impl TipoCtl {
    fn desde_u8(v: u8) -> Option<Self> {
        Some(match v {
            1 => TipoCtl::Hello,
            2 => TipoCtl::PairBegin,
            3 => TipoCtl::PairOk,
            4 => TipoCtl::PairRechazado,
            5 => TipoCtl::AuthChallenge,
            6 => TipoCtl::AuthResponde,
            7 => TipoCtl::SessionEnd,
            8 => TipoCtl::Error,
            9 => TipoCtl::EstadoReq,
            10 => TipoCtl::Estado,
            11 => TipoCtl::SondaReloj,
            12 => TipoCtl::RespuestaReloj,
            13 => TipoCtl::Relleno,
            14 => TipoCtl::Tick,
            15 => TipoCtl::ProgresoSesion,
            16 => TipoCtl::EmitioFin,
            17 => TipoCtl::Reproduccion,
            18 => TipoCtl::FilePush,
            19 => TipoCtl::FileTrozo,
            20 => TipoCtl::FileReady,
            21 => TipoCtl::PanelDecision,
            22 => TipoCtl::SessionStart,
            23 => TipoCtl::TelLote,
            24 => TipoCtl::TelOrden,
            25 => TipoCtl::SnapshotReq,
            26 => TipoCtl::Snapshot,
            _ => return None,
        })
    }

    /// Canal por el que este tipo tiene que viajar (contrato §3: el registro
    /// está cerrado **por canal**, no se interpreta a medias). `None` = el que
    /// diga el cuadro: sólo el relleno del banco, que no es contenido de sesión
    /// y existe para encharcar cualquier cola.
    ///
    /// Hasta 2.4 la regla estaba escrita al revés —«todo lo que no sea relleno
    /// va por `ctl`»— y por eso un `tick` por su canal era `protocolo`. Con
    /// 2.5 el tick es contenido de verdad y necesita su puerta (D1).
    pub fn canal_exigido(self) -> Option<Canal> {
        match self {
            TipoCtl::Tick => Some(Canal::Tick),
            // 3.2 (D4): el contenido del Fichero es lo único que viaja por
            // `file`. `file_push`, sus acuses y el arranque son estado de la
            // sesión y van por `ctl`.
            TipoCtl::FileTrozo => Some(Canal::File),
            TipoCtl::FilePush => Some(Canal::Ctl),
            TipoCtl::FileReady => Some(Canal::Ctl),
            TipoCtl::PanelDecision => Some(Canal::Ctl),
            TipoCtl::SessionStart => Some(Canal::Ctl),
            // 4.3: el lote de Telemetría es contenido y viaja por su puerta;
            // la orden, la petición y la respuesta son estado de sesión.
            TipoCtl::TelLote => Some(Canal::Tel),
            TipoCtl::TelOrden => Some(Canal::Ctl),
            TipoCtl::SnapshotReq => Some(Canal::Ctl),
            TipoCtl::Snapshot => Some(Canal::Ctl),
            TipoCtl::Relleno => None,
            _ => Some(Canal::Ctl),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cuadro {
    pub version: u8,
    pub tipo: TipoCtl,
    pub canal: Canal,
    pub secuencia: u32,
    pub carga: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ErrorCuadro {
    /// Magic distinto de "NV": cierre sin respuesta (D11).
    Magic,
    /// Versión de cuadro no soportada: cierre sin respuesta (D11).
    Version(u8),
    /// Tipo o canal fuera del registro, o longitud > MAX_CARGA:
    /// `error{code:"protocolo"}` por el canal sano y cierre.
    Protocolo,
}

/// Serie un cuadro completo (cabecera + carga).
pub fn encuadrar(tipo: TipoCtl, canal: Canal, secuencia: u32, carga: &[u8]) -> Vec<u8> {
    debug_assert!(carga.len() <= MAX_CARGA as usize);
    let mut v = Vec::with_capacity(CABECERA_LEN + carga.len());
    v.extend_from_slice(&MAGIC);
    v.push(VERSION_CUADRO);
    v.push(tipo as u8);
    v.extend_from_slice(&(canal as u16).to_be_bytes());
    v.extend_from_slice(&secuencia.to_be_bytes());
    v.extend_from_slice(&(carga.len() as u32).to_be_bytes());
    v.extend_from_slice(carga);
    v
}

/// Resultado de absorber bytes de un flujo.
#[derive(Debug, PartialEq, Eq)]
pub enum Absorcion {
    /// Falta cuadro completo; el llamador conserva `buf` tal cual y añade más.
    Incompleto,
    /// Cuadro extraído; `buf` queda ya sin consumir (el llamador lo vacía
    /// hasta `consumido` — ver `descuadrar`).
    Cuadro(Box<Cuadro>),
    /// Cuadro inválido: el extremo actúa según el error y cierra.
    Error(ErrorCuadro),
}

/// Los cuadros completos que hay en `buf`, hasta `tope`, en orden.
///
/// Existe porque llamar a [`descuadrar`] en bucle sale caro: cada llamada
/// recomponía el búfer con una copia de lo restante, y un extremo que manda
/// 256 KiB de cuadros de 14 bytes provoca ~18 000 copias del resto (gigabytes
/// de `memcpy` en el hilo de la interfaz). Aquí se avanza un índice y se suelta
/// de una sola vez lo consumido.
///
/// Se para en el primer cuadro inválido, que va incluido en el resultado: el
/// extremo que lo recibe cierra la conexión, así que lo de detrás da igual.
pub fn absorber(buf: &mut Vec<u8>, tope: usize) -> Vec<Absorcion> {
    let mut fuera = Vec::new();
    let mut pos = 0usize;
    while fuera.len() < tope {
        let (a, consumido) = cuadro_en(buf, pos);
        pos += consumido;
        let parar = matches!(a, Absorcion::Error(_) | Absorcion::Incompleto);
        fuera.push(a);
        if parar {
            break;
        }
    }
    if pos > 0 {
        buf.drain(..pos);
    }
    fuera
}

/// Intenta leer un cuadro que empieza en `desde`; dice cuántos bytes consume.
pub(crate) fn cuadro_en(buf: &[u8], desde: usize) -> (Absorcion, usize) {
    let buf = &buf[desde..];
    if buf.len() < CABECERA_LEN {
        return (Absorcion::Incompleto, 0);
    }
    if buf[0..2] != MAGIC {
        return (Absorcion::Error(ErrorCuadro::Magic), 0);
    }
    if buf[2] != VERSION_CUADRO {
        return (Absorcion::Error(ErrorCuadro::Version(buf[2])), 0);
    }
    let tipo = match TipoCtl::desde_u8(buf[3]) {
        Some(t) => t,
        None => return (Absorcion::Error(ErrorCuadro::Protocolo), 0),
    };
    let canal = match Canal::desde_u16(u16::from_be_bytes([buf[4], buf[5]])) {
        Some(c) => c,
        None => return (Absorcion::Error(ErrorCuadro::Protocolo), 0),
    };
    let secuencia = u32::from_be_bytes([buf[6], buf[7], buf[8], buf[9]]);
    let longitud = u32::from_be_bytes([buf[10], buf[11], buf[12], buf[13]]);
    if longitud > MAX_CARGA {
        return (Absorcion::Error(ErrorCuadro::Protocolo), 0);
    }
    let total = CABECERA_LEN + longitud as usize;
    if buf.len() < total {
        return (Absorcion::Incompleto, 0);
    }
    let carga = buf[CABECERA_LEN..total].to_vec();
    (
        Absorcion::Cuadro(Box::new(Cuadro {
            version: VERSION_CUADRO,
            tipo,
            canal,
            secuencia,
            carga,
        })),
        total,
    )
}

/// Consume el primer cuadro de `buf` si está completo. En caso de cuadro
/// válido, `buf` se recompone con lo restante. Con `Magic`/`Version` no se
/// puede re-sincronizar: error.
///
/// Para procesar un chorro de cuadros de un mismo evento de lectura usa
/// [`absorber`], que no copia el búfer en cada cuadro.
pub fn descuadrar(buf: &mut Vec<u8>) -> Absorcion {
    let (a, consumido) = cuadro_en(buf, 0);
    if consumido > 0 {
        buf.drain(..consumido);
    }
    a
}


#[cfg(test)]
mod pruebas {
    use super::*;

    fn json_min() -> Vec<u8> {
        b"{\"hola\":1}".to_vec()
    }

    #[test]
    fn golden_bytes_de_cabecera() {
        let carga = json_min();
        let v = encuadrar(TipoCtl::Hello, Canal::Ctl, 7, &carga);
        assert_eq!(&v[0..2], b"NV");
        assert_eq!(v[2], 1u8, "version de cuadro");
        assert_eq!(v[3], 1u8, "tipo hello");
        assert_eq!(&v[4..6], &[0u8, 1u8], "canal ctl big-endian");
        assert_eq!(&v[6..10], &[0u8, 0u8, 0u8, 7u8], "secuencia big-endian");
        assert_eq!(&v[10..14], &[0u8, 0u8, 0u8, 10u8], "longitud big-endian");
        assert_eq!(&v[14..], &carga[..]);
        assert_eq!(CABECERA_LEN, 14, "magic(2)+version(1)+tipo(1)+canal(2)+secuencia(4)+longitud(4)");
        assert_eq!(v.len(), CABECERA_LEN + 10);
    }

    #[test]
    fn ida_y_vuelta() {
        let mut buf = encuadrar(TipoCtl::EstadoReq, Canal::Ctl, 42, &json_min());
        match descuadrar(&mut buf) {
            Absorcion::Cuadro(c) => {
                assert_eq!(c.tipo, TipoCtl::EstadoReq);
                assert_eq!(c.canal, Canal::Ctl);
                assert_eq!(c.secuencia, 42);
                assert_eq!(c.carga, json_min());
            }
            otro => panic!("se esperaba cuadro, llego {otro:?}"),
        }
        assert!(buf.is_empty());
    }

    #[test]
    fn cuadro_incompleto_espera() {
        let v = encuadrar(TipoCtl::Hello, Canal::Ctl, 1, &json_min());
        let mut buf = v[..10].to_vec();
        assert_eq!(descuadrar(&mut buf), Absorcion::Incompleto);
        buf.extend_from_slice(&v[10..]);
        assert!(matches!(descuadrar(&mut buf), Absorcion::Cuadro(_)));
    }

    #[test]
    fn dos_cuadros_se_consumen_de_un_bufeton() {
        let mut buf = encuadrar(TipoCtl::Hello, Canal::Ctl, 1, b"a");
        buf.extend(encuadrar(TipoCtl::Error, Canal::Ctl, 2, b"bb"));
        let c1 = matches!(descuadrar(&mut buf), Absorcion::Cuadro(c) if c.secuencia == 1);
        let c2 = matches!(descuadrar(&mut buf), Absorcion::Cuadro(c) if c.secuencia == 2 && c.carga == b"bb");
        assert!(c1 && c2, "ambos cuadros debian salir del mismo buffer");
        assert_eq!(descuadrar(&mut buf), Absorcion::Incompleto);
    }

    #[test]
    fn magic_malo_es_error_sin_reincorporacion() {
        let mut buf = b"XX\x01\x01\x00\x01\x00\x00\x00\x01\x00\x00\x00\x00".to_vec();
        assert_eq!(descuadrar(&mut buf), Absorcion::Error(ErrorCuadro::Magic));
    }

    #[test]
    fn version_distinta_es_error() {
        let mut v = encuadrar(TipoCtl::Hello, Canal::Ctl, 1, b"");
        v[2] = 2;
        assert_eq!(descuadrar(&mut v), Absorcion::Error(ErrorCuadro::Version(2)));
    }

    #[test]
    fn tipo_canal_y_longitud_fuera_de_registro() {
        let mut v = encuadrar(TipoCtl::Hello, Canal::Ctl, 1, b"");
        v[3] = 99; // tipo inexistente
        assert_eq!(descuadrar(&mut v), Absorcion::Error(ErrorCuadro::Protocolo));
        let mut v = encuadrar(TipoCtl::Hello, Canal::Ctl, 1, b"");
        v[5] = 9; // canal inexistente
        assert_eq!(descuadrar(&mut v), Absorcion::Error(ErrorCuadro::Protocolo));
        // Longitud anunciada fuera de tope: la cabecera basta para detectarlo
        // (no puede esperar a que lleguen los 255 bytes del payload).
        let mut v = encuadrar(TipoCtl::Hello, Canal::Ctl, 1, b"");
        v.truncate(CABECERA_LEN);
        v[10] = 1; // 2^24 bytes anunciados: muy por encima del tope
        assert_eq!(descuadrar(&mut v), Absorcion::Error(ErrorCuadro::Protocolo));
    }

    /// `absorber` deja el búfer justo donde empieza lo que no alcanzó a procesar
    /// y para en el tope, sin perder ni un byte del resto.
    #[test]
    fn absorber_respeta_el_tope_y_deja_el_resto() {
        let mut buf = Vec::new();
        for i in 0..5u32 {
            buf.extend_from_slice(&encuadrar(TipoCtl::EstadoReq, Canal::Ctl, i, b""));
        }
        let fuera = absorber(&mut buf, 2);
        assert_eq!(fuera.len(), 2, "el tope es el tope: dos y se acabó");
        assert!(matches!(fuera[0], Absorcion::Cuadro(_)));
        assert!(matches!(fuera[1], Absorcion::Cuadro(_)));
        // Quedan tres cuadros por absorber, íntegros.
        let fuera2 = absorber(&mut buf, 128);
        assert_eq!(fuera2.iter().filter(|a| matches!(a, Absorcion::Cuadro(_))).count(), 3);
        let sec: Vec<u32> = fuera2
            .iter()
            .filter_map(|a| match a {
                Absorcion::Cuadro(c) => Some(c.secuencia),
                _ => None,
            })
            .collect();
        assert_eq!(sec, vec![2, 3, 4], "el orden no se rompe");
    }

    /// El registro es acumulativo (spec 2.4): los números 1..10 de 2.3 no
    /// cambian de significado y los nuevos van por encima, sin reutilizar
    /// huecos. Si alguien renumerase, dos versiones distintas del canal
    /// hablarían lenguajes distintos creyendo hablar el mismo.
    #[test]
    fn el_registro_crece_sin_tocar_lo_congelado() {
        let congelados: [(u8, TipoCtl); 10] = [
            (1, TipoCtl::Hello),
            (2, TipoCtl::PairBegin),
            (3, TipoCtl::PairOk),
            (4, TipoCtl::PairRechazado),
            (5, TipoCtl::AuthChallenge),
            (6, TipoCtl::AuthResponde),
            (7, TipoCtl::SessionEnd),
            (8, TipoCtl::Error),
            (9, TipoCtl::EstadoReq),
            (10, TipoCtl::Estado),
        ];
        for (n, t) in congelados {
            assert_eq!(t as u8, n, "{t:?} dejo de ser el tipo {n}");
            assert_eq!(TipoCtl::desde_u8(n), Some(t));
        }
        assert_eq!(TipoCtl::SondaReloj as u8, 11);
        assert_eq!(TipoCtl::RespuestaReloj as u8, 12);
        assert_eq!(TipoCtl::Relleno as u8, 13);
        // 2.5 suma dos más, por encima: el registro es acumulativo.
        assert_eq!(TipoCtl::Tick as u8, 14);
        assert_eq!(TipoCtl::ProgresoSesion as u8, 15);
        assert_eq!(TipoCtl::desde_u8(14), Some(TipoCtl::Tick));
        assert_eq!(TipoCtl::desde_u8(15), Some(TipoCtl::ProgresoSesion));
        // 2.5 necesita decir también cuándo la emisión se acabó: sin ese aviso
        // el receptor no vuelve a reposar.
        assert_eq!(TipoCtl::EmitioFin as u8, 16);
        assert_eq!(TipoCtl::desde_u8(16), Some(TipoCtl::EmitioFin));
        // 2.6: la orden de reproducción del ritmo. Por encima de lo de 2.5, que
        // no cambia de número.
        assert_eq!(TipoCtl::Reproduccion as u8, 17);
        assert_eq!(TipoCtl::desde_u8(17), Some(TipoCtl::Reproduccion));
        // 3.2 (D4): el hueco real tras el 17, en el orden del contrato. Se
        // añaden al final y no se reutiliza ningún número: un canal viejo que
        // viera el 18 como «desconocido» tiene que seguir cortando, no
        // interpretarlo como otra cosa.
        assert_eq!(TipoCtl::FilePush as u8, 18);
        assert_eq!(TipoCtl::FileTrozo as u8, 19);
        assert_eq!(TipoCtl::FileReady as u8, 20);
        assert_eq!(TipoCtl::PanelDecision as u8, 21);
        assert_eq!(TipoCtl::SessionStart as u8, 22);
        // 4.3: el registro es acumulativo — los nuevos tipos van detrás.
        assert_eq!(TipoCtl::TelLote as u8, 23);
        assert_eq!(TipoCtl::TelOrden as u8, 24);
        assert_eq!(TipoCtl::SnapshotReq as u8, 25);
        assert_eq!(TipoCtl::Snapshot as u8, 26);
        for (n, t) in [
            (18, TipoCtl::FilePush),
            (19, TipoCtl::FileTrozo),
            (20, TipoCtl::FileReady),
            (21, TipoCtl::PanelDecision),
            (22, TipoCtl::SessionStart),
            (23, TipoCtl::TelLote),
            (24, TipoCtl::TelOrden),
            (25, TipoCtl::SnapshotReq),
            (26, TipoCtl::Snapshot),
        ] {
            assert_eq!(TipoCtl::desde_u8(n), Some(t));
        }
        // Y lo que no está en el registro sigue siendo error de protocolo.
        assert_eq!(TipoCtl::desde_u8(27), None);
        assert_eq!(TipoCtl::desde_u8(0), None);
    }

    /// Registro cerrado por canal (contrato §3): cada tipo tiene el suyo y el
    /// relleno es el único que puede ir por donde le manden. Si esto se
    /// aflojara, un `tick` por `ctl` se colaría como estado de sesión y un
    /// `hello` por `tick` se entregaría como posición.
    #[test]
    fn cada_tipo_tiene_su_canal() {
        assert_eq!(TipoCtl::Tick.canal_exigido(), Some(Canal::Tick));
        assert_eq!(TipoCtl::ProgresoSesion.canal_exigido(), Some(Canal::Ctl));
        assert_eq!(TipoCtl::EmitioFin.canal_exigido(), Some(Canal::Ctl));
        assert_eq!(
            TipoCtl::Reproduccion.canal_exigido(),
            Some(Canal::Ctl),
            "una orden de ritmo por `tick` no es posición: es protocolo roto"
        );
        // 3.2 (D4): sólo el contenido del Fichero va por `file`; los metadatos,
        // los acuses, el panel y el arranque son estado de sesión (`ctl`).
        assert_eq!(TipoCtl::FileTrozo.canal_exigido(), Some(Canal::File));
        // 4.3: el lote de Telemetría viaja por su puerta; el resto es estado.
        assert_eq!(TipoCtl::TelLote.canal_exigido(), Some(Canal::Tel));
        for t in [TipoCtl::TelOrden, TipoCtl::SnapshotReq, TipoCtl::Snapshot] {
            assert_eq!(t.canal_exigido(), Some(Canal::Ctl), "{t:?}");
        }
        for t in [
            TipoCtl::FilePush,
            TipoCtl::FileReady,
            TipoCtl::PanelDecision,
            TipoCtl::SessionStart,
        ] {
            assert_eq!(t.canal_exigido(), Some(Canal::Ctl), "{t:?}");
        }
        assert_eq!(TipoCtl::Hello.canal_exigido(), Some(Canal::Ctl));
        assert_eq!(TipoCtl::Relleno.canal_exigido(), None, "el banco encharca cualquiera");
    }

    /// Los índices densos de las colas y el orden de emisión son la regla de
    /// hierro del contrato §3: `tick` primero, `mirror` último.
    #[test]
    fn indices_y_orden_de_emision() {
        for i in 0..N_CANALES {
            let c = Canal::de_indice(i);
            assert_eq!(c.indice(), i, "{c:?}");
        }
        assert_eq!(
            Canal::ORDEN_EMISION.map(|c| c.nombre()),
            ["tick", "ctl", "tel", "file", "mirror"]
        );
        // El número del cable no se mueve por tener índice denso.
        assert_eq!(Canal::Tick as u16, 0);
        assert_eq!(Canal::Ctl as u16, 1);
        assert_eq!(Canal::Mirror as u16, 4);
    }

    /// Con un cuadro inválido en medio se para e incluye el error: el extremo cierra,
    /// así que lo de detrás no se procesa.
    #[test]
    fn absorber_para_en_el_error() {
        let mut buf = encuadrar(TipoCtl::Hello, Canal::Ctl, 1, b"a");
        buf.extend_from_slice(&[b'X', b'Y', 1, 1]); // magic falso
        buf.extend_from_slice(&encuadrar(TipoCtl::Hello, Canal::Ctl, 2, b"b"));
        let fuera = absorber(&mut buf, 128);
        assert_eq!(fuera.len(), 2);
        assert!(matches!(fuera[0], Absorcion::Cuadro(_)));
        assert_eq!(fuera[1], Absorcion::Error(ErrorCuadro::Magic));
    }

}

