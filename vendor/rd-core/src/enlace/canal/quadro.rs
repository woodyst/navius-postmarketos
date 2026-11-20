//! Cuadro del canal (CONTRATO-CANAL §3, congelado): campos
//! `magic "NV"(2) | version_canal u8 | tipo u8 | canal u16 | secuencia u32 |
//! longitud u32`, todo big-endian. Nota (spec 2.3 D11): la suma de los campos
//! del contrato son **14 bytes**, no los 12 que dice su prosa; se respetan los
//! campos y el orden congelados, y se anota la corrección en el contrato.
//! `longitud ≤ 65536`. En 2.3 solo circula `ctl`; los demás canales llegan
//! con 2.4 usando el mismo cuadro.

use serde::{Deserialize, Serialize};

/// Tope de payload del contrato (§3). Un cuadro más largo es error de
/// protocolo y corta la conexión: quien anuncia 4 GB no habla este idioma.
pub const MAX_CARGA: u32 = 65_536;
pub const MAGIC: [u8; 2] = [b'N', b'V'];
/// Versión del cuadro (el byte `version_canal`); coincide con la cadena
/// `"1.0"` que declara `hello`.
pub const VERSION_CUADRO: u8 = 1;
/// Tamaño de la cabecera: 2+1+1+2+4+4.
pub const CABECERA_LEN: usize = 14;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[repr(u16)]
pub enum Canal {
    Tick = 0,
    Ctl = 1,
    Tel = 2,
    File = 3,
    Mirror = 4,
}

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
}

/// Tipos del canal `ctl` congelados en 2.3 (D11 del spec). 2.4 ampliará el
/// registro con números nuevos; ningún número existente cambia de significado.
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
            _ => return None,
        })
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

/// Consume el primer cuadro de `buf` si está completo. En caso de cuadro
/// válido, `buf` se recompone con lo restante (copia, a este tamaño es
/// irrelevante). Con `Magic`/`Version` no se puede re-sincronizar: error.
pub fn descuadrar(buf: &mut Vec<u8>) -> Absorcion {
    if buf.len() < CABECERA_LEN {
        return Absorcion::Incompleto;
    }
    if buf[0..2] != MAGIC {
        return Absorcion::Error(ErrorCuadro::Magic);
    }
    if buf[2] != VERSION_CUADRO {
        return Absorcion::Error(ErrorCuadro::Version(buf[2]));
    }
    let tipo = match TipoCtl::desde_u8(buf[3]) {
        Some(t) => t,
        None => return Absorcion::Error(ErrorCuadro::Protocolo),
    };
    let canal = match Canal::desde_u16(u16::from_be_bytes([buf[4], buf[5]])) {
        Some(c) => c,
        None => return Absorcion::Error(ErrorCuadro::Protocolo),
    };
    let secuencia = u32::from_be_bytes([buf[6], buf[7], buf[8], buf[9]]);
    let longitud = u32::from_be_bytes([buf[10], buf[11], buf[12], buf[13]]);
    if longitud > MAX_CARGA {
        return Absorcion::Error(ErrorCuadro::Protocolo);
    }
    let total = CABECERA_LEN + longitud as usize;
    if buf.len() < total {
        return Absorcion::Incompleto;
    }
    let carga = buf[CABECERA_LEN..total].to_vec();
    let restante = buf[total..].to_vec();
    *buf = restante;
    Absorcion::Cuadro(Box::new(Cuadro {
        version: VERSION_CUADRO,
        tipo,
        canal,
        secuencia,
        carga,
    }))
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
}
