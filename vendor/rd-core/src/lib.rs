//! Núcleo Route Designer, recorte para Navius: el canal, las constantes del
//! contrato del Fichero y la detección de incidentes (ver LEEME.txt).

/// Constantes del Fichero de simulación (versión, tabla de `navius:`).
pub mod contrato;

/// Detección de incidentes sobre la Telemetría (4.6, FR-38).
pub mod incidentes;

pub mod enlace {
    pub mod canal;
}
