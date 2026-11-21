//! Canal diseñador ↔ Navius (CONTRATO-CANAL v1.0): framing, mensajes `ctl`,
//! claves, emparejamiento y almacenes. Crate `core`: **cero QML, cero hilos,
//! cero sockets** — el transporte (QSslSocket) vive en el shim C++ de cada
//! extremo (AD-10); aquí solo hay lógica determinista y testeable, byte a
//! byte idéntica en los dos lados.

pub mod quadro;
pub mod mensajes;
pub mod pares;
pub mod rechazo;
pub mod clave;
pub mod rol;
pub mod red_local;

pub use clave::{
    b64, canon_autenticacion, desde_b64, huella_de_clave, huella_para_cotejo, verificar,
    ParClaves,
};
pub use mensajes::{CodigoError, Mensaje};
pub use pares::{AlmacenPares, CargaAlmacen, Par};
pub use quadro::{
    absorber, descuadrar, encuadrar, Absorcion, Canal, Cuadro, ErrorCuadro, TipoCtl,
    CUADROS_POR_EVENTO, MAX_BUFER, MAX_CARGA,
};
pub use red_local::origen_permitido;
pub use rechazo::Motivo;
pub use rol::{CtxDisenador, CtxDispositivo, RolDisenador, RolDispositivo, Suceso, Salida, VERSION_CANAL};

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
