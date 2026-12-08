//! Canal diseñador ↔ Navius (CONTRATO-CANAL v1.0): framing, mensajes `ctl`,
//! claves, emparejamiento y almacenes. Crate `core`: **cero QML, cero hilos,
//! cero sockets** — el transporte (QSslSocket) vive en el shim C++ de cada
//! extremo (AD-10); aquí solo hay lógica determinista y testeable, byte a
//! byte idéntica en los dos lados.

pub mod banco;
pub mod quadro;
pub mod mensajes;
pub mod emision;
pub mod fichero;
pub mod pares;
pub mod rechazo;
pub mod clave;
pub mod rol;
pub mod red_local;
pub mod streaming;

pub use banco::{
    banco_fijo, tanda_congelada, tanda_degradada, tanda_hueco_puro, tanda_sin_fix,
    tanda_valida, CuentaMuerta, Espera, Estado, Tanda, ACC_BUENA_M, ACC_MALA_M, PASO_MS,
    BORDE_MS, TRAMO_CONGELADO_MS, TRAMO_DEGRADADO_MS, TRAMO_HUECO_MS, TRAMO_SIN_FIX_MS,
    TRAMO_VALIDO_MS, VELOCIDAD_KMH,
};
pub use clave::{
    b64, canon_autenticacion, desde_b64, huella_de_clave, huella_para_cotejo, verificar,
    ParClaves,
};
pub use emision::{
    ColaEmision, Entregado, ErrorEmision, EstadoCanal, EstadoCola, MuestraReloj, Pendiente,
    RelojSesion, Ritmo, Sonda, Veredicto, SONDAS, TOPE_CTL, TOPE_FILE, TOPE_MIRROR, TOPE_TEL,
    TOPE_TICK, TROZO_MAX,
};
pub use mensajes::{
    CodigoError, Entrada, FilePush, FileReady, FileTrozo, Mensaje, PanelDecision, Relleno,
    RespuestaReloj, SessionStart, Snapshot, Sobre, SondaReloj, TelLote, TelOrden,
};
pub use fichero::{
    ficha_de_ruta, DecisionPanel, EstadoTransferencia, Ficha, PlanEnvio, Recepcion, RechazoFichero,
    TROZO_DATOS,
};
pub use streaming::{
    EfectoControl, EmisionFin, EmisorTicks, Entrega, Orden, ProgresoSesion, Rechazo,
    ReceptorTicks, Reproduccion, Tick as TickCanal, INFORMES_QUIETO, MAX_PERDIDOS_LISTA,
    MAX_PLAN_ENTREGAS, PRE_BUFFER_CONTROL_MS, PRE_BUFFER_MS, PROGRESO_CADA_MS, RETARDO_SIN_MEDIR,
    VELOCIDADES_X100, VENCER_MAX_POR_LATIDO,
};
pub use pares::{AlmacenPares, CargaAlmacen, Par};
pub use quadro::{
    absorber, descuadrar, encuadrar, Absorcion, Canal, Cuadro, ErrorCuadro, TipoCtl,
    CUADROS_POR_EVENTO, MAX_BUFER, MAX_CARGA,
};
pub use red_local::origen_permitido;
pub use rechazo::Motivo;
pub use rol::{
    caducar_espera, orden_del_socket, CtxDisenador, CtxDispositivo, Enlace, OrdenSocket,
    RolDisenador, RolDispositivo, Salida, SesionGlobal, Suceso, CADENCIA_REINTENTO_S,
    ESPERA_RECONEXION_S, VERSION_CANAL,
};

/// sha256 hex minúsculas (huellas, id de sesión): una sola implementación para
/// ambos extremos, que calculen idéntico no es negociable.
pub fn sha256_hex(d: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(d);
    let r = h.finalize();
    let mut s = String::with_capacity(64);
    for b in r {
        s.push_str(&format!("{b:02x}"));
    }
    s
}
