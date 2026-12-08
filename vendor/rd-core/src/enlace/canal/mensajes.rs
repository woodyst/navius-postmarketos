//! Mensajes del canal (CONTRATO-CANAL §4): los de `ctl` desde 2.3, los de
//! reloj desde 2.4 y —desde 2.5— el `Tick` (que viaja por `Canal::Tick`) y el
//! `ProgresoSesion` (por `ctl`). La carga del cuadro es JSON UTF-8 con claves
//! snake_case (D11 del spec: el contrato escribía algunos ejemplos en
//! camelCase; se congela snake_case y se anota en el contrato). Los números de
//! tipo van en la cabecera, no en el JSON.

use serde::{Deserialize, Serialize};

use super::clave::{b64, desde_b64};
use super::fichero::{DecisionPanel, EstadoTransferencia};
use super::quadro::{Canal, Cuadro, TipoCtl};
use super::streaming::{EmisionFin, ProgresoSesion, Reproduccion, Tick};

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
    /// 2.6 (D9): una orden de reproducción no era aplicable —orden desconocida,
    /// factor fuera de la lista, seek fuera de la traza, o una orden sin emisión
    /// en curso—. **No corta la sesión**: lo malformado de verdad sigue siendo
    /// `protocolo`. El `mensaje` lleva el token estable del motivo
    /// (`velocidad_no_soportada`, `seek_sin_tiempo`, `no_hay_emision`,
    /// `no_en_pausa`, `ya_en_pausa`, `fuera_de_rango`, `falta_desde_n`) y el
    /// detalle legible.
    control_rechazado,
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
    /// 2.4 (§5): id de la sesión que el teléfono le RESERVA a este diseñador
    /// porque se cayó hace menos de 30 s. Si viene, el diseñador reanuda esa
    /// misma sesión en vez de inventarse un id nuevo (el suyo sale del nonce,
    /// que es distinto en cada conexión, y los dos extremos tienen que hablar
    /// del mismo `sesion_id`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reanudar_sesion: Option<String>,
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

/// 2.4 (AD-6, contrato §4): `clock_probe {t1}`. `t1` es el reloj del que
/// pregunta, en ms. La respuesta devuelve el mismo `t1` y así cada intercambio
/// se reconoce por suyo: el que llega tarde a otro ya no encaja.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SondaReloj {
    pub t1: i64,
}

/// 2.4 (AD-6, contrato §4): `clock_reply {t1, t2, t3}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RespuestaReloj {
    /// Copia del `t1` de la sonda (es la clave de este intercambio).
    pub t1: i64,
    /// Cuándo llegó la sonda, en el reloj de quien responde.
    pub t2: i64,
    /// Cuándo sale esta respuesta, en el reloj de quien responde.
    pub t3: i64,
}

/// 2.4: cuadro del banco de carga. **No es contenido de sesión**: rellena una
/// cola para medir la prioridad y el ritmo. El campo `relleno` va marcado para
/// que nadie confunda este cuadro con datos de verdad.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Relleno {
    /// Contador del productor: los huecos delatan cuadros perdidos.
    pub n: u64,
    /// ms del emisor al encolarlo (de aquí sale el desfase declarado).
    pub ts_ms: i64,
    /// Relleno marcado: ni se interpreta ni se pinta.
    pub relleno: String,
}

/// 3.2 (D4): `file_push`, del diseñador al teléfono. Declara el Fichero antes
/// de mandar un byte: nombre, tamaño, sha256 y la versión que se ve en la
/// cabecera (informativa: la de verdad se decide al cerrar, D3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FilePush {
    pub nombre: String,
    pub tam: u64,
    pub sha256: String,
    #[serde(default)]
    pub version_fichero: String,
}

/// 3.2 (D4): `file_trozo`, el único mensaje que viaja por `file`. Los datos van
/// en base64 porque la carga del cuadro es JSON UTF-8 y un GPX no tiene por
/// qué serlo; el offset es el del byte 0 del fichero.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileTrozo {
    /// Nombre con el que aterriza en el teléfono (el acuse puede haberlo
    /// renombrado a `nombre (2).gpx`).
    pub nombre: String,
    pub offset: u64,
    pub datos: String,
}

impl FileTrozo {
    pub fn nuevo(nombre: impl Into<String>, offset: u64, datos: &[u8]) -> Self {
        FileTrozo {
            nombre: nombre.into(),
            offset,
            datos: b64(datos),
        }
    }

    /// Los bytes del trozo, ya decodificados. Un base64 roto es de quien
    /// llama (y se contesta `protocolo`), no un pánico.
    pub fn bytes(&self) -> Result<Vec<u8>, String> {
        desde_b64(&self.datos).ok_or_else(|| "los datos del trozo no son base64".to_string())
    }
}

/// 4.3: lote de Telemetría. `datos` es el JSON del drenaje del anillo tal
/// cual lo produce `Telemetria::drenar` (cabecera de esquema + registros);
/// el contrato no se reinventa: el esquema vive en el documento del
/// teléfono (`docs/TELEMETRIA-ESQUEMA.md`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TelLote {
    pub datos: String,
}

/// 4.3: orden de Telemetría. `suspend` corta el flujo sin detener la
/// grabación local; `resume` lo reanuda (FR-29/FR-33).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TelOrden {
    pub orden: String,
}

/// 4.3: instantánea del estado corriente (FR-32). `datos` es el JSON que
/// compone el dispositivo: estado del canal, navegación, mapa y los
/// elementos accionables de la interfaz.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Snapshot {
    pub datos: String,
}

/// 3.2 (D2): `file_ready`, del teléfono al diseñador. Dos acuses alrededor del
/// sha256: `aceptando` con el `desde` (0 o el offset del `.parcial`) y luego
/// `listo` o `rechazado` con el motivo. El nombre es el que quedó en el
/// dispositivo (puede ser `nombre (2).gpx`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileReady {
    pub nombre: String,
    pub estado: EstadoTransferencia,
    #[serde(default)]
    pub desde: u64,
    /// Presente con `listo` y versión mayor: «se lista con aviso».
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub aviso_version: Option<String>,
    /// Presente con `rechazado`: token estable (`sha256`, `version`, …).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub motivo: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub que_hacer: Option<String>,
    /// Queda listado en **Sim GPS real** (contrato §4).
    #[serde(default)]
    pub lista: bool,
}

impl FileReady {
    pub fn aceptando(nombre: impl Into<String>, desde: u64) -> Self {
        FileReady {
            nombre: nombre.into(),
            estado: EstadoTransferencia::Aceptando,
            desde,
            aviso_version: None,
            motivo: None,
            que_hacer: None,
            lista: false,
        }
    }

    pub fn listo(
        nombre: impl Into<String>,
        desde: u64,
        aviso_version: Option<String>,
    ) -> Self {
        FileReady {
            nombre: nombre.into(),
            estado: EstadoTransferencia::Listo,
            desde,
            aviso_version,
            motivo: None,
            que_hacer: None,
            lista: true,
        }
    }

    pub fn rechazado(
        nombre: impl Into<String>,
        motivo: impl Into<String>,
        que_hacer: impl Into<String>,
    ) -> Self {
        FileReady {
            nombre: nombre.into(),
            estado: EstadoTransferencia::Rechazado,
            desde: 0,
            aviso_version: None,
            motivo: Some(motivo.into()),
            que_hacer: Some(que_hacer.into()),
            // Un rechazo no deja fila que listar.
            lista: false,
        }
    }

    pub fn es_listo(&self) -> bool {
        self.estado == EstadoTransferencia::Listo
    }
}

/// 3.2 (D3): `panel_decision`, del teléfono al diseñador. El panel que lo
/// produce es la 3.2b; el tipo se declara aquí para no inventar números luego.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PanelDecision {
    pub nombre: String,
    pub decision: DecisionPanel,
}

/// 3.2 (D1): `session_start` con `modo:"local"`. Los campos del contrato que
/// todavía no gobiernan nada en la 3.2a se aceptan opcionales: el arranque
/// local sólo necesita saber qué Fichero y con qué hash.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionStart {
    pub sesion_id: String,
    pub modo: String,
    /// Nombre del Fichero en el dispositivo (el que dejó el acuse).
    #[serde(default)]
    pub fichero: String,
    /// sha256 del Fichero que se quiere arrancar: se coteja antes de tocar la
    /// cola (el nombre solo no basta: el directorio es la lista y puede haber
    /// un `nombre (2)`).
    #[serde(default)]
    pub fichero_hash: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub semilla: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cadencia_hz: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hora_inicio_utc: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modelo_resumen: Option<String>,
}

impl SessionStart {
    /// El único modo que esta historia estrena: reproduce un Fichero del
    /// dispositivo. `stream` era el de la 2.5 y aquí ⇒ `control_rechazado`.
    pub const MODO_LOCAL: &'static str = "local";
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
    SondaReloj(SondaReloj),
    RespuestaReloj(RespuestaReloj),
    /// Relleno del banco de carga (2.4): no es un mensaje de la sesión.
    Relleno(Relleno),
    /// 2.5: un tick de streaming. Es el ÚNICO tipo de datos del registro y va
    /// sólo por `Canal::Tick` (D1).
    Tick(Tick),
    /// 2.5 (contrato §4): `session_progress`, del teléfono al diseñador. Va por
    /// `ctl` porque es estado de la sesión, no contenido entregable.
    ProgresoSesion(ProgresoSesion),
    /// 2.5: el diseñador da por terminada (`motivo=terminada`) o corta
    /// (`motivo=cortada`) su emisión. Sin este aviso el teléfono no sabe que ya
    /// no llegan ticks y no vuelve a reposar.
    EmisionFin(EmisionFin),
    /// 2.6: orden de reproducción del diseñador (`pause`/`resume`/`speed`/
    /// `seek`/`stop`). Sólo por `ctl`.
    Reproduccion(Reproduccion),
    /// 3.2: metadatos del push de un Fichero (tipo 18, por `ctl`).
    FilePush(FilePush),
    /// 3.2: trozo de un Fichero (tipo 19, **sólo** por `file`).
    FileTrozo(FileTrozo),
    /// 3.2: acuse del teléfono (tipo 20, por `ctl`).
    FileReady(FileReady),
    /// 4.3: lote de Telemetría (tipo 23, **sólo** por `Canal::Tel`): el
    /// drenaje del anillo con su cadencia de ~250 ms.
    TelLote(TelLote),
    /// 4.3: orden de Telemetría del diseñador (tipo 24, por `ctl`):
    /// `suspend`/`resume`. Cortar el flujo no detiene la grabación local.
    TelOrden(TelOrden),
    /// 4.3: petición de instantánea (tipo 25, por `ctl`).
    SnapshotReq,
    /// 4.3: instantánea del estado corriente (tipo 26, por `ctl`).
    Snapshot(Snapshot),
    /// 3.2: decisión del panel (tipo 21, por `ctl`).
    PanelDecision(PanelDecision),
    /// 3.2: arranque de la sesión local (tipo 22, por `ctl`).
    SessionStart(SessionStart),
}

/// Un cuadro listo para emitir: tipo, canal y carga. La `secuencia` la pone el
/// emisor al encuadrar (es suya y monótona), así que no viaja aquí.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sobre {
    pub tipo: TipoCtl,
    pub canal: Canal,
    pub carga: Vec<u8>,
}

/// Un cuadro recibido, ya con lo que la cabecera decía y el mensaje dentro:
/// el receptor necesita el canal (de qué cola venía) y la secuencia (para
/// ordenar y para reconocer lo que llega tarde). En 2.3 esto se perdía en el
/// camino: `analizar` sólo devolvía el mensaje.
#[derive(Debug, Clone, PartialEq)]
pub struct Entrada {
    pub mensaje: Mensaje,
    pub canal: Canal,
    pub secuencia: u32,
}

impl From<Mensaje> for Entrada {
    /// Un mensaje suelto se supone del canal de control y sin secuencia: es la
    /// forma cómoda para las pruebas y para quien no tenga cuadro (nunca el
    /// transporte de verdad: allí siempre hay cabecera).
    fn from(mensaje: Mensaje) -> Self {
        Entrada {
            mensaje,
            canal: Canal::Ctl,
            secuencia: 0,
        }
    }
}

impl Mensaje {
    /// Canal **por defecto** de este mensaje. El registro está cerrado: todo lo
    /// que es protocolo va por `ctl` (contrato §3-§4), y los ticks de verdad
    /// llegan en 2.5. El banco de carga no usa esto: pasa su canal al encolar
    /// (`enviar_canal` del shim), porque lo que encharca es justo `mirror`,
    /// `tel` o `file`.
    ///
    /// Por eso `Relleno` responde `mirror` y no `ctl`: si alguien emitiera un
    /// relleno por este camino, lo suyo es caer en el canal de menor prioridad.
    /// Ir por `ctl` sería peor que tarde —rebosar `ctl` es error de protocolo y
    /// corta la sesión.
    ///
    /// 2.5: el `Tick` responde `tick` y sólo `tick` (D1). Mandarlo por `ctl`
    /// sería meter posición en la cola que no se puede descartar ni llenar.
    pub fn canal(&self) -> Canal {
        match self {
            Mensaje::Relleno(_) => Canal::Mirror,
            Mensaje::Tick(_) => Canal::Tick,
            // 3.2 (D4): el contenido del Fichero es lo único que va por `file`.
            Mensaje::FileTrozo(_) => Canal::File,
            // 4.3: el lote de Telemetría es contenido y viaja por su puerta.
            Mensaje::TelLote(_) => Canal::Tel,
            _ => Canal::Ctl,
        }
    }

    /// Tipo de cabecera + canal + carga JSON para emitir.
    pub fn sobre(&self) -> Sobre {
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
            SondaReloj(m) => (TipoCtl::SondaReloj, serde_json::to_string(m).unwrap()),
            RespuestaReloj(m) => (TipoCtl::RespuestaReloj, serde_json::to_string(m).unwrap()),
            Relleno(m) => (TipoCtl::Relleno, serde_json::to_string(m).unwrap()),
            Tick(m) => (TipoCtl::Tick, serde_json::to_string(m).unwrap()),
            ProgresoSesion(m) => (TipoCtl::ProgresoSesion, serde_json::to_string(m).unwrap()),
            EmisionFin(m) => (TipoCtl::EmitioFin, serde_json::to_string(m).unwrap()),
            Reproduccion(m) => (TipoCtl::Reproduccion, serde_json::to_string(m).unwrap()),
            FilePush(m) => (TipoCtl::FilePush, serde_json::to_string(m).unwrap()),
            FileTrozo(m) => (TipoCtl::FileTrozo, serde_json::to_string(m).unwrap()),
            FileReady(m) => (TipoCtl::FileReady, serde_json::to_string(m).unwrap()),
            PanelDecision(m) => (TipoCtl::PanelDecision, serde_json::to_string(m).unwrap()),
            SessionStart(m) => (TipoCtl::SessionStart, serde_json::to_string(m).unwrap()),
            TelLote(m) => (TipoCtl::TelLote, serde_json::to_string(m).unwrap()),
            TelOrden(m) => (TipoCtl::TelOrden, serde_json::to_string(m).unwrap()),
            SnapshotReq => (TipoCtl::SnapshotReq, "{}".into()),
            Snapshot(m) => (TipoCtl::Snapshot, serde_json::to_string(m).unwrap()),
        };
        Sobre {
            tipo: t,
            canal: self.canal(),
            carga: j.into_bytes(),
        }
    }

    /// Tipo de cabecera + carga JSON (compatibilidad con 2.3). Quien tenga que
    /// saber el canal usa [`Mensaje::sobre`].
    pub fn serializar(&self) -> (TipoCtl, Vec<u8>) {
        let s = self.sobre();
        (s.tipo, s.carga)
    }

    /// Analiza un cuadro entero: comprueba que tipo y canal encajan y devuelve
    /// el mensaje con su procedencia. Un tipo por un canal que no es el suyo es
    /// error de protocolo (contrato §3: el registro está cerrado **por canal**,
    /// no se interpreta a medias).
    ///
    /// La regla la dice el propio tipo (`TipoCtl::canal_exigido`, D1 de 2.5):
    /// el `tick` sólo por `tick`, el progreso y el control por `ctl`, y el
    /// relleno del banco por donde le manden. Antes estaba escrita al revés
    /// —«todo lo que no sea relleno va por `ctl`»— y por eso un tick por su
    /// canal era `protocolo`.
    pub fn analizar_cuadro(c: &Cuadro) -> Result<Entrada, String> {
        if let Some(exigido) = c.tipo.canal_exigido() {
            if c.canal != exigido {
                return Err(format!(
                    "{:?} por el canal {} (le toca {})",
                    c.tipo,
                    c.canal.nombre(),
                    exigido.nombre()
                ));
            }
        }
        Ok(Entrada {
            mensaje: Mensaje::analizar(c.tipo, &c.carga)?,
            canal: c.canal,
            secuencia: c.secuencia,
        })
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
            TipoCtl::SondaReloj => SondaReloj(serde_json::from_str(s).map_err(*decidir)?),
            TipoCtl::RespuestaReloj => RespuestaReloj(serde_json::from_str(s).map_err(*decidir)?),
            TipoCtl::Relleno => Relleno(serde_json::from_str(s).map_err(*decidir)?),
            TipoCtl::Tick => Tick(serde_json::from_str(s).map_err(*decidir)?),
            TipoCtl::ProgresoSesion => {
                ProgresoSesion(serde_json::from_str(s).map_err(*decidir)?)
            }
            TipoCtl::EmitioFin => EmisionFin(serde_json::from_str(s).map_err(*decidir)?),
            TipoCtl::Reproduccion => {
                Reproduccion(serde_json::from_str(s).map_err(*decidir)?)
            }
            TipoCtl::FilePush => FilePush(serde_json::from_str(s).map_err(*decidir)?),
            TipoCtl::FileTrozo => FileTrozo(serde_json::from_str(s).map_err(*decidir)?),
            TipoCtl::FileReady => FileReady(serde_json::from_str(s).map_err(*decidir)?),
            TipoCtl::PanelDecision => PanelDecision(serde_json::from_str(s).map_err(*decidir)?),
            TipoCtl::SessionStart => SessionStart(serde_json::from_str(s).map_err(*decidir)?),
            TipoCtl::TelLote => TelLote(serde_json::from_str(s).map_err(*decidir)?),
            TipoCtl::TelOrden => TelOrden(serde_json::from_str(s).map_err(*decidir)?),
            TipoCtl::SnapshotReq => SnapshotReq,
            TipoCtl::Snapshot => Snapshot(serde_json::from_str(s).map_err(*decidir)?),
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
                reanudar_sesion: Some("1234abcd".into()),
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
            Mensaje::SondaReloj(SondaReloj { t1: 1_795_000_000_123 }),
            Mensaje::RespuestaReloj(RespuestaReloj {
                t1: 1_795_000_000_123,
                t2: 1_795_000_000_140,
                t3: 1_795_000_000_141,
            }),
            Mensaje::Relleno(Relleno {
                n: 7,
                ts_ms: 1_795_000_000_500,
                relleno: "x".repeat(64),
            }),
            Mensaje::Tick(crate::enlace::canal::streaming::Tick {
                n: 3,
                t_modelo_ms: 1_795_000_000_000,
                lat: 40.5,
                lon: -3.7,
                spd_ms: 10.0,
                acc_m: 4.0,
                ok: true,
                t_emit_ms: 1_795_000_000_010,
            }),
            Mensaje::ProgresoSesion(ProgresoSesion {
                sesion_id: "deadbeef".into(),
                n_entregado: 12,
                entregados: 13,
                retardo_emision_ms: 41,
                reloj_offset_ms: 250,
                ticks_perdidos: vec![5, 6],
                perdidos_total: 2,
                en_pausa: false,
                factor_x100: 150,
            }),
            Mensaje::Reproduccion(Reproduccion::velocidad(150, 77)),
            // 3.2: los cinco tipos nuevos, con los datos que viajan de verdad
            // (incluido un trozo binario que no es UTF-8).
            Mensaje::FilePush(FilePush {
                nombre: "traza.gpx".into(),
                tam: 77_123,
                sha256: "a".repeat(64),
                version_fichero: "1.0".into(),
            }),
            Mensaje::FileTrozo(FileTrozo::nuevo("traza.gpx", 12_000, &[0xff, 0x00, 0x80])),
            Mensaje::FileReady(FileReady::aceptando("traza.gpx", 12_000)),
            Mensaje::FileReady(FileReady::listo("traza (2).gpx", 77_123, Some("v2".into()))),
            Mensaje::FileReady(FileReady::rechazado("traza.gpx", "sha256", "reenvía el Fichero")),
            Mensaje::PanelDecision(PanelDecision {
                nombre: "traza.gpx".into(),
                decision: DecisionPanel::CerrarSinDecidir,
            }),
            Mensaje::SessionStart(SessionStart {
                sesion_id: "20261126-120000-abcd".into(),
                modo: "local".into(),
                fichero: "traza.gpx".into(),
                fichero_hash: "b".repeat(64),
                semilla: Some(7),
                cadencia_hz: Some(1.0),
                hora_inicio_utc: Some("2026-11-26T12:00:00Z".into()),
                modelo_resumen: Some("77 trkpts".into()),
            }),
            // 4.3: los tres mensajes de Telemetría viajan y vuelven.
            Mensaje::TelLote(TelLote { datos: "{\"ver\":1,\"reg\":[]}".into() }),
            Mensaje::TelOrden(TelOrden { orden: "suspend".into() }),
            Mensaje::SnapshotReq,
            Mensaje::Snapshot(Snapshot { datos: "{\"nav\":null}".into() }),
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

    /// Las claves del cable son las del contrato §4 (`t1`, y `t2`/`t3` en la
    /// respuesta): el otro extremo es otro programa y no adivina nombres.
    #[test]
    fn la_sonda_de_reloj_usa_las_claves_del_contrato() {
        let (tipo, carga) = Mensaje::SondaReloj(SondaReloj { t1: 42 }).serializar();
        assert_eq!(tipo, TipoCtl::SondaReloj);
        assert_eq!(String::from_utf8(carga).unwrap(), r#"{"t1":42}"#);
        let (tipo, carga) = Mensaje::RespuestaReloj(RespuestaReloj { t1: 1, t2: 2, t3: 3 }).serializar();
        assert_eq!(tipo, TipoCtl::RespuestaReloj);
        assert_eq!(String::from_utf8(carga).unwrap(), r#"{"t1":1,"t2":2,"t3":3}"#);
    }

    /// El canal y la secuencia viajan de punta a punta (spec 2.4): sin ellos el
    /// receptor no sabe de qué cola venía el cuadro ni cuál llegó tarde.
    #[test]
    fn canal_y_secuencia_llegan_al_receptor() {
        use super::super::quadro::encuadrar;
        let bytes = encuadrar(TipoCtl::Relleno, Canal::Mirror, 77, br#"{"n":1,"ts_ms":2,"relleno":"x"}"#);
        let c = match super::super::quadro::descuadrar(&mut bytes.clone()) {
            super::super::quadro::Absorcion::Cuadro(c) => c,
            otro => panic!("se esperaba cuadro, llego {otro:?}"),
        };
        let e = Mensaje::analizar_cuadro(&c).expect("el relleno es del registro");
        assert_eq!(e.canal, Canal::Mirror);
        assert_eq!(e.secuencia, 77);
        assert!(matches!(e.mensaje, Mensaje::Relleno(_)));
    }

    /// Registro cerrado (matriz 2.4): un tipo de control por un canal de datos
    /// es `error{protocolo}` y cierre, no un mensaje a medias.
    #[test]
    fn un_tipo_de_control_por_otro_canal_es_protocolo() {
        use super::super::quadro::Cuadro;
        let c = Cuadro {
            version: 1,
            tipo: TipoCtl::Hello,
            canal: Canal::Tick,
            secuencia: 1,
            carga: br#"{"canal_version":"1.0"}"#.to_vec(),
        };
        let e = Mensaje::analizar_cuadro(&c).unwrap_err();
        assert!(e.contains("tick"), "{e}");
    }

    /// 2.5 (D1): cada tipo tiene su puerta. El tick va por `tick` y el progreso
    /// por `ctl`; el cruzado es protocolo y no se «interpreta a medias».
    #[test]
    fn el_tick_solo_viaja_por_su_canal() {
        use super::super::quadro::Cuadro;
        let carga = br#"{"n":0,"t_modelo_ms":1,"lat":40.0,"lon":-3.7,"spd_ms":10.0,"acc_m":4.0,"ok":true}"#;
        let cuadro = |canal| Cuadro {
            version: 1,
            tipo: TipoCtl::Tick,
            canal,
            secuencia: 9,
            carga: carga.to_vec(),
        };
        let e = Mensaje::analizar_cuadro(&cuadro(Canal::Tick)).expect("el tick por su canal");
        assert_eq!(e.canal, Canal::Tick);
        assert_eq!(e.secuencia, 9);
        assert!(matches!(e.mensaje, Mensaje::Tick(_)));
        // Y por `ctl` es protocolo: la cola de control no lleva posición.
        let e = Mensaje::analizar_cuadro(&cuadro(Canal::Ctl)).unwrap_err();
        assert!(e.contains("le toca tick"), "{e}");

        let prog = br#"{"sesion_id":"s","n_entregado":-1,"retardo_emision_ms":0,"reloj_offset_ms":0,"ticks_perdidos":[]}"#;
        let cuadro = |canal| Cuadro {
            version: 1,
            tipo: TipoCtl::ProgresoSesion,
            canal,
            secuencia: 1,
            carga: prog.to_vec(),
        };
        let e = Mensaje::analizar_cuadro(&cuadro(Canal::Ctl)).expect("el progreso por ctl");
        assert!(matches!(e.mensaje, Mensaje::ProgresoSesion(_)));
        assert!(Mensaje::analizar_cuadro(&cuadro(Canal::Tick)).is_err());
    }

    /// 3.2 (D4): el trozo es el único que viaja por `file`; los metadatos, los
    /// acuses, el panel y el arranque van por `ctl`. Un trozo por `ctl` (o un
    /// `file_push` por `file`) no se interpreta a medias.
    #[test]
    fn el_fichero_declara_su_canal() {
        use super::super::quadro::Cuadro;
        let cuadro = |tipo, canal| Cuadro {
            version: 1,
            tipo,
            canal,
            secuencia: 4,
            carga: br#"{"nombre":"traza.gpx","offset":0,"datos":"AAE="}"#.to_vec(),
        };
        let e = Mensaje::analizar_cuadro(&cuadro(TipoCtl::FileTrozo, Canal::File))
            .expect("el trozo por file");
        assert_eq!(e.canal, Canal::File);
        assert!(matches!(e.mensaje, Mensaje::FileTrozo(_)));
        let e = Mensaje::analizar_cuadro(&cuadro(TipoCtl::FileTrozo, Canal::Ctl)).unwrap_err();
        assert!(e.contains("le toca file"), "{e}");

        let push = Mensaje::FilePush(FilePush {
            nombre: "traza.gpx".into(),
            tam: 10,
            sha256: "a".repeat(64),
            version_fichero: String::new(),
        });
        let (tipo, carga) = push.serializar();
        assert_eq!(tipo, TipoCtl::FilePush);
        assert_eq!(push.canal(), Canal::Ctl);
        let c = |canal| Cuadro {
            version: 1,
            tipo,
            canal,
            secuencia: 5,
            carga: carga.clone(),
        };
        assert!(Mensaje::analizar_cuadro(&c(Canal::Ctl)).is_ok());
        assert!(Mensaje::analizar_cuadro(&c(Canal::File)).is_err());

        // Y el canal por defecto de los cinco: sólo el trozo sale por `file`.
        let trozo = Mensaje::FileTrozo(FileTrozo::nuevo("traza.gpx", 0, b"x"));
        assert_eq!(trozo.canal(), Canal::File);
        assert_eq!(trozo.sobre().canal, Canal::File);
        for m in [
            Mensaje::FileReady(FileReady::aceptando("traza.gpx", 0)),
            Mensaje::PanelDecision(PanelDecision {
                nombre: "traza.gpx".into(),
                decision: DecisionPanel::Iniciar,
            }),
            Mensaje::SessionStart(SessionStart {
                sesion_id: "s".into(),
                modo: "local".into(),
                fichero: "traza.gpx".into(),
                fichero_hash: "a".repeat(64),
                semilla: None,
                cadencia_hz: None,
                hora_inicio_utc: None,
                modelo_resumen: None,
            }),
        ] {
            assert_eq!(m.canal(), Canal::Ctl, "{m:?}");
        }
    }

    /// Los literales que viajan son los del contrato; el `estado` del acuse,
    /// en minúsculas. Si esto cambia, el otro extremo (otro programa) no lo
    /// adivina.
    #[test]
    fn los_literales_del_fichero_son_los_del_contrato() {
        let (_, carga) = Mensaje::FileReady(FileReady::aceptando("traza.gpx", 42)).serializar();
        let s = String::from_utf8(carga).unwrap();
        assert!(s.contains("\"estado\":\"aceptando\""), "{s}");
        assert!(s.contains("\"desde\":42"), "{s}");
        let (_, carga) = Mensaje::PanelDecision(PanelDecision {
            nombre: "traza.gpx".into(),
            decision: DecisionPanel::CerrarSinDecidir,
        })
        .serializar();
        assert!(String::from_utf8(carga)
            .unwrap()
            .contains("\"decision\":\"cerrar_sin_decidir\""));
        // El trozo va y vuelve con bytes que no son UTF-8.
        let t = FileTrozo::nuevo("traza.gpx", 7, &[0x00, 0xff, 0xfe]);
        let (tipo, carga) = Mensaje::FileTrozo(t).serializar();
        match Mensaje::analizar(tipo, &carga).unwrap() {
            Mensaje::FileTrozo(v) => assert_eq!(v.bytes().unwrap(), vec![0x00, 0xff, 0xfe]),
            otro => panic!("se esperaba un trozo, llegó {otro:?}"),
        }
    }

    /// El canal por defecto de cada mensaje nuevo es el del contrato: el tick
    /// sale por `tick` (prioridad 1, no se descarta) y el progreso por `ctl`.
    #[test]
    fn el_canal_por_defecto_del_tick_es_el_suyo() {
        use super::super::streaming::Tick;
        let t = Mensaje::Tick(Tick::nuevo(0, 1, 40.0, -3.7, 36.0, 4.0, true));
        assert_eq!(t.canal(), Canal::Tick);
        assert_eq!(t.sobre().canal, Canal::Tick, "sobre() no lo manda por ctl");
        let p = Mensaje::ProgresoSesion(ProgresoSesion {
            sesion_id: "s".into(),
            n_entregado: -1,
            entregados: 0,
            retardo_emision_ms: 0,
            reloj_offset_ms: 0,
            ticks_perdidos: Vec::new(),
            perdidos_total: 0,
            en_pausa: true,
            factor_x100: 100,
        });
        let o = Mensaje::Reproduccion(Reproduccion::pausar(4));
        assert_eq!(o.canal(), Canal::Ctl, "una orden de ritmo va por ctl");
        assert_eq!(o.sobre().tipo, TipoCtl::Reproduccion);
        assert_eq!(p.canal(), Canal::Ctl);
    }
}
