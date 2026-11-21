//! Registro de intentos rechazados (AC2 del contrato §2.5): una línea por
//! intento `ts_iso ip motivo [datos]`, acotado con rotación propia.

use std::fs::{self, File, OpenOptions};
use std::os::unix::fs::OpenOptionsExt;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;

/// Motivos cerrados (D8). Todo lo que se rechaza tiene uno de estos; si algo
/// no cabe, es un hueco de diseño, no un string libre.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Motivo {
    PinMalo,
    PinNoVigente,
    PinCaducado,
    SpkiDesconocido,
    NotPaired,
    Busy,
    Protocolo,
    OrigenNoLocal,
    VersionNoSoportada,
    FirmaInvalida,
    /// D14.2: la `clave_pub` no cuadra con la huella declarada.
    HuellaNoCoincide,
    /// D14.2: par guardado por una versión sin clave pública; hay que volver a
    /// emparejar (no se puede verificar lo que no se tiene).
    ParAnticuado,
}

impl Motivo {
    pub fn clave(self) -> &'static str {
        match self {
            Motivo::PinMalo => "pin_malo",
            Motivo::PinNoVigente => "pin_no_vigente",
            Motivo::PinCaducado => "pin_caducado",
            Motivo::SpkiDesconocido => "spki_desconocido",
            Motivo::NotPaired => "not_paired",
            Motivo::Busy => "busy",
            Motivo::Protocolo => "protocolo",
            Motivo::OrigenNoLocal => "origen_no_local",
            Motivo::VersionNoSoportada => "version_no_soportada",
            Motivo::FirmaInvalida => "firma_invalida",
            Motivo::HuellaNoCoincide => "huella_no_coincide",
            Motivo::ParAnticuado => "par_anticuado",
        }
    }
}

pub const LIMITE_BYTES: u64 = 1_048_576; // 1 MB (contrato §2.5)
pub const LINEAS_AL_CONSERVAR: usize = 200;

/// Añade una línea. `datos` es opcional y no puede contener saltos de línea
/// (se sustituyen por espacios: el formato es una línea por intento).
pub fn registrar(
    ruta: &Path,
    ts_iso: &str,
    ip: &str,
    motivo: Motivo,
    datos: Option<&str>,
) -> std::io::Result<()> {
    if let Some(dir) = ruta.parent() {
        fs::create_dir_all(dir)?;
    }
    let datos = datos.map(|d| d.replace(['\n', '\r'], " "));
    let mut linea = format!("{ts_iso} {ip} {}", motivo.clave());
    if let Some(d) = datos {
        linea.push(' ');
        linea.push_str(&d);
    }
    linea.push('\n');
    // El archivo se reabre en cada intento (es un evento raro: rechazos, no
    // telemetry): sin O_APPEND para poder reescribirlo en la rotacion.
    // 0600 desde el nacimiento: el log dice qué IPs lo intentaron y por qué.
    let mut f = OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(ruta)?;
    f.write_all(linea.as_bytes())?;
    f.flush()?;
    drop(f);
    if fs::metadata(ruta)?.len() > LIMITE_BYTES {
        rotar(ruta)?;
    }
    Ok(())
}

/// Deja solo las últimas `LINEAS_AL_CONSERVAR` líneas. Se recorre el archivo
/// desde el final (el archivo puede tener líneas larguísimas de un agresor;
/// el tope de lectura es la propia dimensión del archivo, no un número
/// mágico).
fn rotar(ruta: &Path) -> std::io::Result<()> {
    let bytes = fs::read(ruta)?;
    let texto = String::from_utf8_lossy(&bytes);
    let lineas: Vec<&str> = texto.lines().collect();
    let inicio = lineas.len().saturating_sub(LINEAS_AL_CONSERVAR);
    let mut nuevo = lineas[inicio..].join("\n");
    nuevo.push('\n');
    let tmp = ruta.with_extension("log.tmp");
    fs::write(&tmp, nuevo.as_bytes())?;
    // Rename atomico: un corte de corriente no puede dejar el log a medias
    // (peor caso conservaria el viejo, nunca medio).
    fs::rename(&tmp, ruta)?;
    Ok(())
}

/// Últimas `n` líneas para la pantalla de Debug (sin leer el archivo entero
/// si es grande: se lee la cola, con margen por líneas largas).
pub fn ultimas(ruta: &Path, n: usize) -> Vec<String> {
    let Ok(mut f) = File::open(ruta) else {
        return Vec::new();
    };
    let Ok(len) = f.metadata().map(|m| m.len()) else {
        return Vec::new();
    };
    if len == 0 {
        return Vec::new();
    }
    // Ventaja pragmatica: 4 KB por linea pedida, como maximo el archivo.
    let want = (n as u64 * 4096).min(len);
    let inicio = len - want;
    let mut v = vec![0u8; want as usize];
    if f.seek(SeekFrom::Start(inicio)).is_err() || f.read_exact(&mut v).is_err() {
        return Vec::new();
    }
    let mut texto = String::from_utf8_lossy(&v).into_owned();
    if inicio > 0 {
        // Podeimos empezar por el medio de una linea: la descartamos.
        if let Some(pos) = texto.find('\n') {
            texto.drain(..pos + 1);
        }
    }
    let lineas: Vec<&str> = texto.lines().collect();
    let desde = lineas.len().saturating_sub(n);
    lineas[desde..].iter().map(|s| s.to_string()).collect()
}

#[cfg(test)]
mod pruebas {
    use super::*;

    fn ruta_tmp(nombre: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "rd-rechazos-{nombre}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
        ));
        fs::create_dir_all(&dir).unwrap();
        dir.join("debug_rechazos.log")
    }

    #[test]
    fn una_linea_por_intento_con_campos() {
        let r = ruta_tmp("linea");
        registrar(&r, "2026-11-20T17:40:00Z", "192.168.1.5", Motivo::PinMalo, Some("intento 1"))
            .unwrap();
        registrar(&r, "2026-11-20T17:40:30Z", "10.0.0.9", Motivo::Busy, None).unwrap();
        let contenido = fs::read_to_string(&r).unwrap();
        let lineas: Vec<&str> = contenido.lines().collect();
        assert_eq!(lineas.len(), 2);
        assert_eq!(lineas[0], "2026-11-20T17:40:00Z 192.168.1.5 pin_malo intento 1");
        assert_eq!(lineas[1], "2026-11-20T17:40:30Z 10.0.0.9 busy");
        fs::remove_dir_all(r.parent().unwrap()).ok();
    }

    #[test]
    fn rotar_deja_exactamente_las_ultimas_doscientas() {
        // La rotación en sí, determinista: se escribe >1 MB a pelo y se llama
        // al recorte. (En el bucle de `registrar` el disparo está probado en
        // `registrar_acota_el_log`; el ciclo completo de dos rotaciones
        // depende de la longitud exacta de línea y no es estable como test.)
        let r = ruta_tmp("rotar");
        let mut f = fs::File::create(&r).unwrap();
        for i in 0..30_000 {
            writeln!(f, "T 127.0.0.1 protocolo relleno{i:05}").unwrap();
        }
        drop(f);
        assert!(fs::metadata(&r).unwrap().len() > LIMITE_BYTES);
        rotar(&r).unwrap();
        let lineas: Vec<String> = ultimas(&r, LINEAS_AL_CONSERVAR + 10);
        assert_eq!(lineas.len(), LINEAS_AL_CONSERVAR);
        assert!(lineas.last().unwrap().contains("relleno29999"));
        assert!(lineas.first().unwrap().contains("relleno29800"), "{:?}", lineas.first());
        fs::remove_dir_all(r.parent().unwrap()).ok();
    }

    #[test]
    fn registrar_acota_el_log() {
        // Con datos realistas (ISO + IP de 15 chars + motivo), linea ~54 B:
        // el MB se cruza en ~19.420. Se piden 21.000: una rotacion segura, y
        // despues de ella el log vuelve a estar acotado.
        let r = ruta_tmp("acotar");
        let iso = "2026-11-20T19:11:00.000Z";
        for i in 0..21_000 {
            registrar(&r, iso, "192.168.1.123", Motivo::Busy, Some(&format!("e{i:05}"))).unwrap();
        }
        let contenido = fs::read_to_string(&r).unwrap();
        // Cota honesta: el disparo es "al pasar el MB", y el rebrote tras la
        // rotacion es parte del diseño (1 MB + una ventanada de colas de 200
        // nunca supera esto en la practica; no prometemos "exactamente 200"
        // porque eso solo lo garantiza `rotar`, y hay un test para ello).
        assert!(contenido.len() < LIMITE_BYTES as usize, "{} bytes", contenido.len());
        assert!(
            contenido.lines().count() <= LINEAS_AL_CONSERVAR * 4,
            "{} lineas: desborda la cota promisoria",
            contenido.lines().count()
        );
        assert!(contenido.lines().last().unwrap().contains("e20999"));
        fs::remove_dir_all(r.parent().unwrap()).ok();
    }

    #[test]
    fn ultimas_no_corta_lineas_ni_inventa() {
        let r = ruta_tmp("ultimas");
        for i in 0..500 {
            registrar(&r, "T", "ip", Motivo::Busy, Some(&format!("e{i}"))).unwrap();
        }
        let u = ultimas(&r, 3);
        assert_eq!(u.len(), 3);
        assert!(u[2].contains("e499"));
        assert!(u[0].contains("e497"));
        assert_eq!(ultimas(std::path::Path::new("/nonexistent/x.log"), 5), Vec::<String>::new());
        fs::remove_dir_all(r.parent().unwrap()).ok();
    }
}
