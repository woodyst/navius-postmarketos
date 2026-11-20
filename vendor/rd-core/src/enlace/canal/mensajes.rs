//! Mensajes del canal `ctl` (CONTRATO-CANAL §4, subconjunto de 2.3). La
//! carga del cuadro es JSON UTF-8 con claves snake_case (D11 del spec: el
//! contrato escribía algunos ejemplos en camelCase; se congela snake_case y
//! se anota en el contrato). Los números de tipo van en la cabecera, no en el
//! JSON.

use serde::{Deserialize, Serialize};

use super::quadro::TipoCtl;

/// Códigos de error cerrados del contrato (§4). `version_no_soportada` se
/// emite y avisa, nunca se negocia (FR-17).
// Los nombres son los literales del cable (CONTRATO-CANAL §4) y se serializan
// tal cual: renombrarlos a PascalCase cambiaría el protocolo.
#[allow(non_camel_case_types)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CodigoError {
    busy,
    not_paired,
    depuracion_desactivada,
    version_no_soportada,
    protocolo,
    capacidad_no_observable,
    /// 2.3: no hay ventana de emparejamiento abierta o el PIN caducó.
    pin_no_vigente,
    /// 2.3: el PIN introducido no coincide (la ventana muere, D9).
    pin_malo,
    /// 2.3: la firma del reto no verifica contra ninguna SPKI fijada.
    firma_invalida,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hello {
    pub canal_version: String,
    pub producto: String,
    pub version: String,
    pub dispositivo_id: String,
    /// Epoch ms del emisor; informativo (el offset formal llega en 2.4).
    pub ts: i64,
    /// D14.4: huella ed25519 del diseñador. En claro no autentifica nada; sirve
    /// para que el dispositivo sepa a quién retar sin abrir PIN (§2.4). Vacío
    /// en el primer contacto, antes de emparejar.
    #[serde(default)]
    pub huella_disenador: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairBegin {
    pub nombre: String,
    /// sha256(clave pública ed25519) en hex minúsculas (D3).
    pub huella_pub: String,
    /// PIN de 6 dígitos introducido en el diseñador (D4.3).
    pub pin: String,
    /// Clave pública ed25519 del diseñador (32 bytes, base64). Con ella el
    /// dispositivo puede verificar el reto en conexiones futuras; `huella_pub`
    /// tiene que ser `sha256` de esta clave (D14.2).
    pub clave_pub: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairOk {
    pub huella_dispositivo: String,
    pub nombre_dispositivo: String,
    /// Clave pública ed25519 del dispositivo (32 bytes, base64), para que el
    /// diseñador verifique su firma en cada reto (D14.3).
    pub clave_pub: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairRechazado {
    pub codigo: CodigoError,
    pub mensaje: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthChallenge {
    /// 32 bytes aleatorios del dispositivo, base64 estándar (D4.4).
    pub nonce: String,
    /// Huella del dispositivo que reta (entra en el canónico firmado).
    pub huella_dispositivo: String,
    /// Firma ed25519 del dispositivo sobre `canon_autenticacion(huella_dispositivo,
    /// huella_del_diseñador_esperada, nonce)`: autentica al dispositivo ANTES de
    /// que el diseñador firme nada (D14.3).
    pub firma_dispositivo: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthResponde {
    pub huella: String,
    /// firma ed25519 sobre `canon_autenticacion(...)` (D4.4), base64.
    pub firma: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionEnd {
    pub sesion_id: String,
    /// `disenador` | `revocado` | `desactivada` (el dispositivo es el dueño).
    pub motivo: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorCtl {
    pub code: CodigoError,
    pub mensaje: String,
    pub que_hacer: String,
    /// Presente solo con `busy`: id de la sesión en curso (AC3).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sesion_en_curso: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EstadoDispositivo {
    pub escuchando: bool,
    /// Segundos restantes de ventana de PIN; 0 si no hay ventana.
    pub pin_vigente_s: u32,
    pub emparejados: usize,
    pub sesion_id: Option<String>,
    pub version_navius: String,
    /// Huella del dispositivo, para que el humano la coteje al emparejar.
    pub huella_dispositivo: String,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Mensaje {
    Hello(Hello),
    PairBegin(PairBegin),
    PairOk(PairOk),
    PairRechazado(PairRechazado),
    AuthChallenge(AuthChallenge),
    AuthResponde(AuthResponde),
    SessionEnd(SessionEnd),
    Error(ErrorCtl),
    EstadoReq,
    Estado(EstadoDispositivo),
}

impl Mensaje {
    /// Tipo de cabecera + carga JSON para emitir.
    pub fn serializar(&self) -> (TipoCtl, Vec<u8>) {
        use Mensaje::*;
        let (t, j): (TipoCtl, String) = match self {
            Hello(m) => (TipoCtl::Hello, serde_json::to_string(m).unwrap()),
            PairBegin(m) => (TipoCtl::PairBegin, serde_json::to_string(m).unwrap()),
            PairOk(m) => (TipoCtl::PairOk, serde_json::to_string(m).unwrap()),
            PairRechazado(m) => (TipoCtl::PairRechazado, serde_json::to_string(m).unwrap()),
            AuthChallenge(m) => (TipoCtl::AuthChallenge, serde_json::to_string(m).unwrap()),
            AuthResponde(m) => (TipoCtl::AuthResponde, serde_json::to_string(m).unwrap()),
            SessionEnd(m) => (TipoCtl::SessionEnd, serde_json::to_string(m).unwrap()),
            Error(m) => (TipoCtl::Error, serde_json::to_string(m).unwrap()),
            EstadoReq => (TipoCtl::EstadoReq, "{}".into()),
            Estado(m) => (TipoCtl::Estado, serde_json::to_string(m).unwrap()),
        };
        (t, j.into_bytes())
    }

    /// Analiza la carga de un cuadro cuyo tipo ya validó el codec. Un JSON
    /// inválido o fuera de tipo es error de protocolo (quien llama decide).
    pub fn analizar(tipo: TipoCtl, carga: &[u8]) -> Result<Self, String> {
        use Mensaje::*;
        let s = std::str::from_utf8(carga).map_err(|e| format!("utf8: {e}"))?;
        let decidir = &|e: serde_json::Error| format!("json({tipo:?}): {e}");
        Ok(match tipo {
            TipoCtl::Hello => Hello(serde_json::from_str(s).map_err(*decidir)?),
            TipoCtl::PairBegin => PairBegin(serde_json::from_str(s).map_err(*decidir)?),
            TipoCtl::PairOk => PairOk(serde_json::from_str(s).map_err(*decidir)?),
            TipoCtl::PairRechazado => PairRechazado(serde_json::from_str(s).map_err(*decidir)?),
            TipoCtl::AuthChallenge => AuthChallenge(serde_json::from_str(s).map_err(*decidir)?),
            TipoCtl::AuthResponde => AuthResponde(serde_json::from_str(s).map_err(*decidir)?),
            TipoCtl::SessionEnd => SessionEnd(serde_json::from_str(s).map_err(*decidir)?),
            TipoCtl::Error => Error(serde_json::from_str(s).map_err(*decidir)?),
            TipoCtl::EstadoReq => EstadoReq,
            TipoCtl::Estado => Estado(serde_json::from_str(s).map_err(*decidir)?),
        })
    }
}

#[cfg(test)]
mod pruebas {
    use super::*;

    #[test]
    fn ida_y_vuelta_de_cada_tipo() {
        let casos = vec![
            Mensaje::Hello(Hello {
                canal_version: "1.0".into(),
                producto: "navius".into(),
                version: "1.0.17".into(),
                dispositivo_id: "epo2".into(),
                ts: 1_795_000_000_000,
                huella_disenador: "b".repeat(64),
            }),
            Mensaje::PairBegin(PairBegin {
                nombre: "despacho".into(),
                huella_pub: "a".repeat(64),
                clave_pub: "A".repeat(44),
                pin: "004213".into(),
            }),
            Mensaje::PairOk(PairOk {
                huella_dispositivo: "b".repeat(64),
                nombre_dispositivo: "epo2".into(),
                clave_pub: "D".repeat(44),
            }),
            Mensaje::PairRechazado(PairRechazado {
                codigo: CodigoError::pin_malo,
                mensaje: "el PIN no coincide".into(),
            }),
            Mensaje::AuthChallenge(AuthChallenge {
                nonce: "AABb/+0=".into(),
                huella_dispositivo: "b".repeat(64),
                firma_dispositivo: "E".repeat(88),
            }),
            Mensaje::AuthResponde(AuthResponde {
                huella: "c".repeat(64),
                firma: "ZmlybWE=".into(),
            }),
            Mensaje::SessionEnd(SessionEnd {
                sesion_id: "deadbeef".into(),
                motivo: "revocado".into(),
            }),
            Mensaje::Error(ErrorCtl {
                code: CodigoError::busy,
                mensaje: "hay una sesion".into(),
                que_hacer: "espera o revoca".into(),
                sesion_en_curso: Some("1234abcd".into()),
            }),
            Mensaje::EstadoReq,
            Mensaje::Estado(EstadoDispositivo {
                escuchando: true,
                pin_vigente_s: 42,
                emparejados: 1,
                sesion_id: None,
                version_navius: "1.0.17".into(),
                huella_dispositivo: "d".repeat(64),
            }),
        ];
        for m in casos {
            let (t, carga) = m.serializar();
            let m2 = Mensaje::analizar(t, &carga).expect("roundtrip");
            assert_eq!(m, m2, "roundtrip de {t:?}");
        }
    }

    #[test]
    fn error_sin_sesion_se_omite() {
        let (t, carga) = Mensaje::Error(ErrorCtl {
            code: CodigoError::not_paired,
            mensaje: "x".into(),
            que_hacer: "empareja".into(),
            sesion_en_curso: None,
        })
        .serializar();
        let s = String::from_utf8(carga).unwrap();
        assert_eq!(t, TipoCtl::Error);
        assert!(!s.contains("sesion_en_curso"), "{s}");
    }

    #[test]
    fn json_roto_devuelve_protocolo_legible() {
        let e = Mensaje::analizar(TipoCtl::Hello, b"{no json").unwrap_err();
        assert!(e.contains("json"), "{e}");
    }
}
