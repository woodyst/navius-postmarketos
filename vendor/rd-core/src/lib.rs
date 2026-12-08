//! Núcleo Route Designer, recorte para Navius: el canal, las constantes del
//! contrato del Fichero y la detección de incidentes (ver LEEME.txt).

/// Constantes del Fichero de simulación (versión, tabla de `navius:`).
pub mod contrato;

/// Detección de incidentes sobre la Telemetría (4.6, FR-38).
pub mod incidentes;

/// Informe de comparación FR-45 (4.5).
pub mod informe;

pub mod enlace {
    pub mod canal;
}
